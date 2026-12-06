use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use ed25519_dalek::SigningKey;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tower::ServiceExt;
use zeroize::Zeroizing;
use zip::write::SimpleFileOptions;

use kagidrop_api::adapters::fnn_rpc::FnnRpcClient;
use kagidrop_api::adapters::http::{
    RouterDeps, build_router_with_coordinator, build_router_with_deps,
    build_router_with_drop_service, build_router_with_services, build_router_with_storage,
};
use kagidrop_api::adapters::local_store::LocalBlobStore;
use kagidrop_api::adapters::r2_store::{R2BlobStore, R2Config};
use kagidrop_api::adapters::ram_vault::RamPreimageVault;
use kagidrop_api::adapters::sqlite::SqliteDropRepository;
use kagidrop_api::application::config::{AppConfig, EXAMPLE_WORKER_PRIVKEY_HEX};
use kagidrop_api::application::drop_service::DropService;
use kagidrop_api::application::state_coordinator::{
    DEFAULT_SSE_HEARTBEAT_INTERVAL, DropStateCoordinator, DropStatusEvent, StateTransitionRequest,
};
use kagidrop_api::domain::attest::{AttestInput, attest_and_encrypt};
use kagidrop_api::domain::error::DomainError;
use kagidrop_api::domain::models::{DropId, DropRecord, DropStatus, TelemetryCounters};
use kagidrop_api::domain::ports::{BlobStore, CounterDelta, DropRepository, FiberGateway, PreimageVault};

fn current_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn test_signing_key() -> SigningKey {
    SigningKey::from_bytes(&[0x11u8; 32])
}

fn make_sample_png_bytes() -> Vec<u8> {
    use image::{ExtendedColorType, ImageEncoder, RgbaImage, codecs::png::PngEncoder};
    let mut img = RgbaImage::new(16, 16);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = image::Rgba([(x * 16) as u8, (y * 16) as u8, 200, 255]);
    }
    let mut buf = Vec::new();
    PngEncoder::new(&mut buf)
        .write_image(&img, 16, 16, ExtendedColorType::Rgba8)
        .unwrap();
    buf
}

fn make_pending_drop_record(created_at: i64, expiry_unix: i64) -> (DropRecord, Zeroizing<[u8; 32]>) {
    let drop_id = DropId::new();
    let png = make_sample_png_bytes();
    let attest = attest_and_encrypt(
        AttestInput {
            drop_id: drop_id.clone(),
            filename: "sample.png".to_string(),
            plaintext_buf: Zeroizing::new(png),
            net_udt_base: 10_000_000,
            expiry_unix,
        },
        &test_signing_key(),
    )
    .expect("attest_and_encrypt should succeed");

    let record = DropRecord {
        drop_id: drop_id.clone(),
        is_demo: false,
        status: DropStatus::Pending,
        payment_hash: attest.manifest.payment_hash.clone(),
        hold_invoice: format!("fib1hold_{}", drop_id.as_str()),
        seller_token_hash: attest.seller_token_hash_hex,
        net_udt_base: attest.pricing.net_udt_base.to_string(),
        fee_base: attest.pricing.fee_base.to_string(),
        buyer_total_base: attest.pricing.buyer_total_base.to_string(),
        manifest_json: attest.manifest_json,
        preview_object_key: format!("drops/{}/preview.webp", drop_id.as_str()),
        preview_content_type: "image/webp".to_string(),
        ciphertext_object_key: format!("drops/{}/ciphertext.bin", drop_id.as_str()),
        settled_preimage_hex: None,
        expiry_unix,
        created_at,
        updated_at: created_at,
    };

    (record, attest.preimage_k)
}

#[tokio::test]
async fn coordinator_cas_locks_vault_cleanup_and_broadcast() {
    let repo = Arc::new(
        SqliteDropRepository::connect("sqlite::memory:")
            .await
            .expect("sqlite memory db"),
    );
    let vault = Arc::new(RamPreimageVault::new());
    let coordinator = DropStateCoordinator::new(repo.clone(), vault.clone(), false);
    assert_eq!(
        coordinator.sse_heartbeat_interval(),
        DEFAULT_SSE_HEARTBEAT_INTERVAL
    );

    let custom = DropStateCoordinator::new(repo.clone(), vault.clone(), true)
        .with_heartbeat_interval(Duration::from_millis(50));
    assert_eq!(custom.sse_heartbeat_interval(), Duration::from_millis(50));

    let clamped = DropStateCoordinator::new(repo.clone(), vault.clone(), false)
        .with_heartbeat_interval(Duration::ZERO);
    assert_eq!(clamped.sse_heartbeat_interval(), Duration::from_millis(1));

    // Secret-safe Debug + explicit null preimage_hex serialization.
    let preimage_bytes = Zeroizing::new([0xabu8; 32]);
    let preimage_hex = hex::encode(*preimage_bytes);
    let ev_pending = DropStatusEvent {
        status: DropStatus::Pending,
        preimage_hex: None,
    };
    let pending_json: Value = serde_json::to_value(&ev_pending).unwrap();
    assert_eq!(pending_json, json!({"status": "Pending", "preimage_hex": null}));

    let ev_settled = DropStatusEvent {
        status: DropStatus::Settled,
        preimage_hex: Some(preimage_hex.clone()),
    };
    let settled_dbg = format!("{ev_settled:?}");
    assert!(!settled_dbg.contains(&preimage_hex));
    assert!(settled_dbg.contains("[REDACTED]"));

    let now = current_unix_secs();
    let (record_a, k_a) = make_pending_drop_record(now, now + 86_400);
    repo.insert_drop(&record_a).await.unwrap();
    vault.insert(&record_a.drop_id, k_a).await;

    // Lifecycle lock try_acquire returns Conflict while held, then prunes after drop.
    {
        let guard = coordinator.acquire_lifecycle_lock(&record_a.drop_id).await;
        assert_eq!(coordinator.active_lock_count().await, 1);
        let conflict = coordinator
            .try_acquire_lifecycle_lock(&record_a.drop_id)
            .await
            .expect_err("second try_acquire must return Conflict");
        assert!(matches!(conflict, DomainError::Conflict(_)));
        drop(guard);
    }
    assert_eq!(coordinator.active_lock_count().await, 0);

    // Concurrent CAS race: Pending -> Cancelled vs Pending -> Held under lifecycle_lock.
    let mut rx_a = coordinator.subscribe(&record_a.drop_id).await;
    assert_eq!(coordinator.active_channel_count().await, 1);

    let (res1, res2) = tokio::join!(
        coordinator.commit_transition(StateTransitionRequest {
            drop_id: record_a.drop_id.clone(),
            expected_from: vec![DropStatus::Pending],
            new_status: DropStatus::Held,
            settled_preimage_hex: None,
            counter_delta: CounterDelta::None,
            updated_at: now + 1,
        }),
        coordinator.commit_transition(StateTransitionRequest {
            drop_id: record_a.drop_id.clone(),
            expected_from: vec![DropStatus::Pending],
            new_status: DropStatus::Cancelled,
            settled_preimage_hex: None,
            counter_delta: CounterDelta::None,
            updated_at: now + 2,
        }),
    );

    let b1 = res1.unwrap();
    let b2 = res2.unwrap();
    assert_ne!(b1, b2, "strictly one CAS transition must succeed");

    // Exactly one broadcast event emitted (for the winner only).
    let first_ev = rx_a.try_recv().expect("winner must broadcast once");
    assert!(rx_a.try_recv().is_err(), "loser must NOT broadcast");
    if b1 {
        assert_eq!(first_ev.status, DropStatus::Held);
        assert!(first_ev.preimage_hex.is_none());
        // Held preserves PreimageVault K.
        assert!(vault.get(&record_a.drop_id).await.is_some());
    } else {
        assert_eq!(first_ev.status, DropStatus::Cancelled);
        assert!(first_ev.preimage_hex.is_none());
        // Cancelled purges PreimageVault K.
        assert!(vault.get(&record_a.drop_id).await.is_none());
    }

    // No-op CAS (rows_affected == 0) must not purge vault or broadcast.
    let (record_b, k_b) = make_pending_drop_record(now, now + 86_400);
    repo.insert_drop(&record_b).await.unwrap();
    vault.insert(&record_b.drop_id, k_b.clone()).await;
    let mut rx_b = coordinator.subscribe(&record_b.drop_id).await;

    let noop = coordinator
        .commit_transition(StateTransitionRequest {
            drop_id: record_b.drop_id.clone(),
            expected_from: vec![DropStatus::Held], // currently Pending -> mismatch!
            new_status: DropStatus::Cancelled,
            settled_preimage_hex: None,
            counter_delta: CounterDelta::None,
            updated_at: now + 3,
        })
        .await
        .unwrap();
    assert!(!noop);
    assert!(vault.get(&record_b.drop_id).await.is_some());
    assert!(rx_b.try_recv().is_err());

    // Settled transition with locked guard persists preimage, purges vault + withhold_settle, and broadcasts preimage_hex.
    vault.set_withhold_settle(&record_b.drop_id, true).await;
    let k_b_hex = hex::encode(*k_b);
    let lock_b = coordinator.acquire_lifecycle_lock(&record_b.drop_id).await;
    let settled = coordinator
        .commit_transition_locked(
            &lock_b,
            StateTransitionRequest {
                drop_id: record_b.drop_id.clone(),
                expected_from: vec![DropStatus::Pending, DropStatus::Held],
                new_status: DropStatus::Settled,
                settled_preimage_hex: Some(k_b_hex.clone()),
                counter_delta: CounterDelta::None,
                updated_at: now + 4,
            },
        )
        .await
        .unwrap();
    drop(lock_b);
    assert!(settled);
    assert!(vault.get(&record_b.drop_id).await.is_none());
    assert!(!vault.is_withhold_settle(&record_b.drop_id).await);
    let settled_ev = rx_b.try_recv().expect("Settled must broadcast");
    assert_eq!(settled_ev.status, DropStatus::Settled);
    assert_eq!(settled_ev.preimage_hex.as_deref(), Some(k_b_hex.as_str()));

    // Expired preserves K iff can_reissue_enabled == true.
    let (record_c, k_c) = make_pending_drop_record(now, now + 86_400);
    repo.insert_drop(&record_c).await.unwrap();
    vault.insert(&record_c.drop_id, k_c).await;
    let expired_reissue = custom
        .commit_transition(StateTransitionRequest {
            drop_id: record_c.drop_id.clone(),
            expected_from: vec![DropStatus::Pending],
            new_status: DropStatus::Expired,
            settled_preimage_hex: None,
            counter_delta: CounterDelta::None,
            updated_at: now + 5,
        })
        .await
        .unwrap();
    assert!(expired_reissue);
    assert!(
        vault.get(&record_c.drop_id).await.is_some(),
        "Expired must retain K when can_reissue_enabled=true"
    );

    let (record_d, k_d) = make_pending_drop_record(now, now + 86_400);
    repo.insert_drop(&record_d).await.unwrap();
    vault.insert(&record_d.drop_id, k_d).await;
    let expired_no_reissue = coordinator
        .commit_transition(StateTransitionRequest {
            drop_id: record_d.drop_id.clone(),
            expected_from: vec![DropStatus::Pending],
            new_status: DropStatus::Expired,
            settled_preimage_hex: None,
            counter_delta: CounterDelta::None,
            updated_at: now + 6,
        })
        .await
        .unwrap();
    assert!(expired_no_reissue);
    assert!(
        vault.get(&record_d.drop_id).await.is_none(),
        "Expired must purge K when can_reissue_enabled=false"
    );

    // Channel pruning when receivers drop.
    drop(rx_a);
    drop(rx_b);
    assert_eq!(coordinator.active_channel_count().await, 0);

    // Deterministic Pending -> Cancelled transition purges PreimageVault (K and withhold_settle) and broadcasts null preimage_hex.
    let (record_cancel, k_cancel) = make_pending_drop_record(now, now + 86_400);
    repo.insert_drop(&record_cancel).await.unwrap();
    vault.insert(&record_cancel.drop_id, k_cancel).await;
    vault.set_withhold_settle(&record_cancel.drop_id, true).await;
    let mut rx_cancel = coordinator.subscribe(&record_cancel.drop_id).await;
    assert!(
        coordinator
            .commit_transition(StateTransitionRequest {
                drop_id: record_cancel.drop_id.clone(),
                expected_from: vec![DropStatus::Pending],
                new_status: DropStatus::Cancelled,
                settled_preimage_hex: None,
                counter_delta: CounterDelta::None,
                updated_at: now + 7,
            })
            .await
            .unwrap()
    );
    assert!(vault.get(&record_cancel.drop_id).await.is_none());
    assert!(!vault.is_withhold_settle(&record_cancel.drop_id).await);
    let cancel_ev = rx_cancel.try_recv().expect("Cancelled must broadcast");
    assert_eq!(cancel_ev.status, DropStatus::Cancelled);
    assert!(cancel_ev.preimage_hex.is_none());
    drop(rx_cancel);

    // Uppercase 64-char Settled preimage hex is normalized to lowercase in SQLite and SSE broadcast.
    let (record_upper, k_upper) = make_pending_drop_record(now, now + 86_400);
    repo.insert_drop(&record_upper).await.unwrap();
    let k_upper_hex = hex::encode(*k_upper).to_ascii_uppercase();
    let k_lower_hex = k_upper_hex.to_ascii_lowercase();
    let mut rx_upper = coordinator.subscribe(&record_upper.drop_id).await;
    assert!(
        coordinator
            .commit_transition(StateTransitionRequest {
                drop_id: record_upper.drop_id.clone(),
                expected_from: vec![DropStatus::Pending],
                new_status: DropStatus::Settled,
                settled_preimage_hex: Some(k_upper_hex),
                counter_delta: CounterDelta::None,
                updated_at: now + 8,
            })
            .await
            .unwrap()
    );
    let upper_ev = rx_upper.try_recv().unwrap();
    assert_eq!(upper_ev.preimage_hex.as_deref(), Some(k_lower_hex.as_str()));
    assert_eq!(
        repo.get_drop(&record_upper.drop_id)
            .await
            .unwrap()
            .unwrap()
            .settled_preimage_hex
            .as_deref(),
        Some(k_lower_hex.as_str())
    );
    drop(rx_upper);

    // State-machine and preimage invariant error paths in commit_transition_locked.
    for invalid_req in [
        StateTransitionRequest {
            drop_id: record_cancel.drop_id.clone(),
            expected_from: vec![],
            new_status: DropStatus::Cancelled,
            settled_preimage_hex: None,
            counter_delta: CounterDelta::None,
            updated_at: now + 9,
        },
        StateTransitionRequest {
            drop_id: record_cancel.drop_id.clone(),
            expected_from: vec![DropStatus::Cancelled],
            new_status: DropStatus::Pending,
            settled_preimage_hex: None,
            counter_delta: CounterDelta::None,
            updated_at: now + 9,
        },
        StateTransitionRequest {
            drop_id: record_upper.drop_id.clone(),
            expected_from: vec![DropStatus::Settled],
            new_status: DropStatus::Cancelled,
            settled_preimage_hex: None,
            counter_delta: CounterDelta::None,
            updated_at: now + 9,
        },
        StateTransitionRequest {
            drop_id: record_a.drop_id.clone(),
            expected_from: vec![DropStatus::Pending],
            new_status: DropStatus::Held,
            settled_preimage_hex: None,
            counter_delta: CounterDelta::Settled { fee_base_delta: 1 },
            updated_at: now + 9,
        },
        StateTransitionRequest {
            drop_id: record_a.drop_id.clone(),
            expected_from: vec![DropStatus::Pending],
            new_status: DropStatus::Held,
            settled_preimage_hex: None,
            counter_delta: CounterDelta::AutoRefund,
            updated_at: now + 9,
        },
        StateTransitionRequest {
            drop_id: record_a.drop_id.clone(),
            expected_from: vec![DropStatus::Pending],
            new_status: DropStatus::Settled,
            settled_preimage_hex: None,
            counter_delta: CounterDelta::None,
            updated_at: now + 9,
        },
        StateTransitionRequest {
            drop_id: record_a.drop_id.clone(),
            expected_from: vec![DropStatus::Pending],
            new_status: DropStatus::Settled,
            settled_preimage_hex: Some("not-64-hex".to_string()),
            counter_delta: CounterDelta::None,
            updated_at: now + 9,
        },
        StateTransitionRequest {
            drop_id: record_a.drop_id.clone(),
            expected_from: vec![DropStatus::Pending],
            new_status: DropStatus::Held,
            settled_preimage_hex: Some(k_lower_hex),
            counter_delta: CounterDelta::None,
            updated_at: now + 9,
        },
    ] {
        let err = coordinator.commit_transition(invalid_req).await.unwrap_err();
        assert!(matches!(err, DomainError::Internal(_)));
    }
    assert_eq!(coordinator.active_channel_count().await, 0);
}

fn build_test_config(
    dir: &std::path::Path,
    can_reissue: bool,
    blob_ttl_secs: u64,
) -> Arc<AppConfig> {
    let signing = SigningKey::from_bytes(&hex::decode(EXAMPLE_WORKER_PRIVKEY_HEX).unwrap().try_into().unwrap());
    let pubkey_hex = hex::encode(signing.verifying_key().to_bytes());
    let mut vars = HashMap::new();
    vars.insert("KAGIDROP_ENV".to_string(), "test".to_string());
    vars.insert("FIBER_NETWORK_CURRENCY".to_string(), "Fibt".to_string());
    vars.insert(
        "WORKER_ED25519_PRIVKEY".to_string(),
        EXAMPLE_WORKER_PRIVKEY_HEX.to_string(),
    );
    vars.insert("EXPECTED_WORKER_PUBKEY_ED25519".to_string(), pubkey_hex);
    vars.insert("STORAGE_BACKEND".to_string(), "local".to_string());
    vars.insert(
        "LOCAL_STORAGE_DIR".to_string(),
        dir.join("blobs").to_string_lossy().to_string(),
    );
    vars.insert("DATABASE_URL".to_string(), "sqlite::memory:".to_string());
    vars.insert(
        "ENABLE_HOLD_INVOICE_REISSUE".to_string(),
        if can_reissue { "true" } else { "false" }.to_string(),
    );
    vars.insert("BLOB_TTL_SECS".to_string(), blob_ttl_secs.to_string());
    Arc::new(AppConfig::from_map(&vars).expect("valid test config"))
}

#[tokio::test]
async fn drop_service_get_public_drop_ttl_can_reissue_and_secret_gating() {
    let temp = TempDirGuard::new("s31_t2");
    let cfg = build_test_config(temp.path(), true, 60);
    let repo = Arc::new(SqliteDropRepository::connect("sqlite::memory:").await.unwrap());
    let store = Arc::new(LocalBlobStore::new(&cfg.local_storage_dir));
    store.ensure_root_dir().await.unwrap();
    let gw: Arc<dyn FiberGateway> = Arc::new(FnnRpcClient::from_app_config(&cfg).unwrap());
    let vault = Arc::new(RamPreimageVault::new());
    let coord = Arc::new(DropStateCoordinator::new(repo.clone(), vault.clone(), true));
    let svc = DropService::new_with_coordinator(cfg, store, repo.clone(), gw, vault.clone(), coord.clone());
    assert!(Arc::ptr_eq(svc.state_coordinator(), &coord));

    let now = current_unix_secs();
    let (rec, k) = make_pending_drop_record(now, now + 3600);
    repo.insert_drop(&rec).await.unwrap();
    vault.insert(&rec.drop_id, k.clone()).await;

    // 1s before TTL expiry -> 200 equivalent.
    let meta = svc.get_public_drop_at(rec.drop_id.as_str(), now + 59).await.unwrap();
    assert_eq!(meta.drop_id, rec.drop_id);
    assert!(meta.can_reissue);
    assert!(meta.settled_preimage_hex.is_none());

    // Exact TTL boundary -> NotFound.
    let expired = svc.get_public_drop_at(rec.drop_id.as_str(), now + 60).await.unwrap_err();
    assert!(matches!(expired, DomainError::NotFound(_)));

    // Expired status with K still in vault -> can_reissue remains true when enabled.
    repo.cas_transition(
        &rec.drop_id,
        &[DropStatus::Pending],
        DropStatus::Expired,
        None,
        CounterDelta::None,
        now + 1,
    )
    .await
    .unwrap();
    let expired_meta = svc.get_public_drop_at(rec.drop_id.as_str(), now + 59).await.unwrap();
    assert_eq!(expired_meta.status, DropStatus::Expired);
    assert!(expired_meta.can_reissue);
    assert!(expired_meta.settled_preimage_hex.is_none());

    // Cancelled status even with K in vault -> can_reissue is false and settled_preimage_hex is null.
    repo.cas_transition(
        &rec.drop_id,
        &[DropStatus::Expired],
        DropStatus::Cancelled,
        None,
        CounterDelta::None,
        now + 2,
    )
    .await
    .unwrap();
    let cancelled_meta = svc.get_public_drop_at(rec.drop_id.as_str(), now + 59).await.unwrap();
    assert_eq!(cancelled_meta.status, DropStatus::Cancelled);
    assert!(!cancelled_meta.can_reissue);
    assert!(cancelled_meta.settled_preimage_hex.is_none());

    // Non-Settled row carrying a preimage string in DB must still mask settled_preimage_hex to None.
    let (mut leaky_rec, leaky_k) = make_pending_drop_record(now, now + 3600);
    leaky_rec.status = DropStatus::Held;
    leaky_rec.settled_preimage_hex = Some(hex::encode(*leaky_k));
    repo.insert_drop(&leaky_rec).await.unwrap();
    let leaky_meta = svc.get_public_drop_at(leaky_rec.drop_id.as_str(), now + 10).await.unwrap();
    assert_eq!(leaky_meta.status, DropStatus::Held);
    assert!(leaky_meta.settled_preimage_hex.is_none());

    // Corrupt Settled row missing settled_preimage_hex must fail loudly with Internal error.
    let (mut corrupt_settled, _) = make_pending_drop_record(now, now + 3600);
    corrupt_settled.status = DropStatus::Settled;
    corrupt_settled.settled_preimage_hex = None;
    repo.insert_drop(&corrupt_settled).await.unwrap();
    let corrupt_err = svc
        .get_public_drop_at(corrupt_settled.drop_id.as_str(), now + 10)
        .await
        .unwrap_err();
    assert!(matches!(corrupt_err, DomainError::Internal(_)));
}

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "kagidrop_{prefix}_{}_{}",
            std::process::id(),
            nanos
        ));
        std::fs::create_dir_all(&dir).expect("failed to create temp dir");
        Self(dir)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct ChildKillGuard(Option<Child>);

impl ChildKillGuard {
    fn new(child: Child) -> Self {
        Self(Some(child))
    }
}

impl Drop for ChildKillGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn make_sample_zip_bytes() -> Vec<u8> {
    let mut buf = Vec::new();
    {
        let cursor = std::io::Cursor::new(&mut buf);
        let mut writer = zip::ZipWriter::new(cursor);
        let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        writer.start_file("logos/mark.svg", opts).unwrap();
        writer.write_all(b"<svg xmlns='http://www.w3.org/2000/svg'/>").unwrap();
        writer.start_file("docs/readme.txt", opts).unwrap();
        writer.write_all(b"KagiDrop ZIP payload").unwrap();
        writer.finish().unwrap();
    }
    buf
}

fn make_zip_drop_record(
    created_at: i64,
    expiry_unix: i64,
) -> (DropRecord, Zeroizing<[u8; 32]>, Zeroizing<String>) {
    let drop_id = DropId::new();
    let zip_bytes = make_sample_zip_bytes();
    let attest = attest_and_encrypt(
        AttestInput {
            drop_id: drop_id.clone(),
            filename: "bundle.zip".to_string(),
            plaintext_buf: Zeroizing::new(zip_bytes),
            net_udt_base: 25_000_000,
            expiry_unix,
        },
        &test_signing_key(),
    )
    .expect("zip attest_and_encrypt should succeed");

    let record = DropRecord {
        drop_id: drop_id.clone(),
        is_demo: true,
        status: DropStatus::Pending,
        payment_hash: attest.manifest.payment_hash.clone(),
        hold_invoice: format!("fib1hold_{}", drop_id.as_str()),
        seller_token_hash: attest.seller_token_hash_hex,
        net_udt_base: attest.pricing.net_udt_base.to_string(),
        fee_base: attest.pricing.fee_base.to_string(),
        buyer_total_base: attest.pricing.buyer_total_base.to_string(),
        manifest_json: attest.manifest_json,
        preview_object_key: format!("drops/{}/preview.json", drop_id.as_str()),
        preview_content_type: "application/json".to_string(),
        ciphertext_object_key: format!("drops/{}/ciphertext.bin", drop_id.as_str()),
        settled_preimage_hex: None,
        expiry_unix,
        created_at,
        updated_at: created_at,
    };

    (record, attest.preimage_k, attest.salt_b64url)
}

async fn read_http_json(resp: axum::response::Response) -> (StatusCode, axum::http::HeaderMap, Value) {
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let json: Value = serde_json::from_slice(&bytes).expect("valid JSON response");
    (status, headers, json)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedSseFrame {
    event: String,
    data: String,
}

async fn next_sse_frame(
    resp: &mut reqwest::Response,
    buf: &mut String,
    timeout_dur: Duration,
) -> Option<ParsedSseFrame> {
    let deadline = tokio::time::Instant::now() + timeout_dur;
    loop {
        if let Some(sep_idx) = buf.find("\n\n") {
            let raw_frame = buf[..sep_idx].to_string();
            buf.drain(..sep_idx + 2);
            let mut event_name = String::from("message");
            let mut data_lines = Vec::new();
            for line in raw_frame.lines() {
                let line = line.trim_end_matches('\r');
                if let Some(rest) = line.strip_prefix("event:") {
                    event_name = rest.trim().to_string();
                } else if let Some(rest) = line.strip_prefix("data:") {
                    data_lines.push(rest.trim_start().to_string());
                }
            }
            if !data_lines.is_empty() {
                return Some(ParsedSseFrame {
                    event: event_name,
                    data: data_lines.join("\n"),
                });
            }
            continue;
        }

        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return None;
        }
        match tokio::time::timeout(remaining, resp.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                let text = String::from_utf8_lossy(&chunk).replace("\r\n", "\n");
                buf.push_str(&text);
            }
            Ok(Ok(None)) | Ok(Err(_)) | Err(_) => return None,
        }
    }
}

struct ConnectRaceRepo {
    inner: Arc<SqliteDropRepository>,
    target_drop_id: DropId,
    entered_get_drop: Arc<Notify>,
    proceed_get_drop: Arc<Notify>,
    armed: std::sync::atomic::AtomicBool,
    read_after_pause: bool,
}

#[async_trait]
impl DropRepository for ConnectRaceRepo {
    async fn insert_drop(&self, record: &DropRecord) -> Result<(), DomainError> {
        self.inner.insert_drop(record).await
    }

    async fn get_drop(&self, drop_id: &DropId) -> Result<Option<DropRecord>, DomainError> {
        let should_pause = drop_id == &self.target_drop_id
            && self
                .armed
                .swap(false, std::sync::atomic::Ordering::SeqCst);
        if self.read_after_pause {
            if should_pause {
                self.entered_get_drop.notify_one();
                self.proceed_get_drop.notified().await;
            }
            return self.inner.get_drop(drop_id).await;
        }
        let res = self.inner.get_drop(drop_id).await?;
        // Read stale pre-transition snapshot BEFORE signaling the transition, then wait
        // until the transition commits to SQLite & broadcasts before returning the snapshot!
        if should_pause {
            self.entered_get_drop.notify_one();
            self.proceed_get_drop.notified().await;
        }
        Ok(res)
    }

    async fn list_active_drops(&self) -> Result<Vec<DropRecord>, DomainError> {
        self.inner.list_active_drops().await
    }

    async fn list_recent_drops(&self, limit: usize) -> Result<Vec<DropRecord>, DomainError> {
        self.inner.list_recent_drops(limit).await
    }

    async fn cas_transition(
        &self,
        drop_id: &DropId,
        expected_from: &[DropStatus],
        new_status: DropStatus,
        settled_preimage_hex: Option<&str>,
        counter_delta: CounterDelta,
        updated_at: i64,
    ) -> Result<bool, DomainError> {
        self.inner
            .cas_transition(
                drop_id,
                expected_from,
                new_status,
                settled_preimage_hex,
                counter_delta,
                updated_at,
            )
            .await
    }

    async fn update_reissued_invoice(
        &self,
        drop_id: &DropId,
        hold_invoice: &str,
        manifest_json: &str,
        expiry_unix: i64,
        updated_at: i64,
    ) -> Result<bool, DomainError> {
        self.inner
            .update_reissued_invoice(drop_id, hold_invoice, manifest_json, expiry_unix, updated_at)
            .await
    }

    async fn update_rebalance_status(
        &self,
        status: &str,
        last_rebalance_unix: Option<i64>,
        updated_at: i64,
    ) -> Result<(), DomainError> {
        self.inner
            .update_rebalance_status(status, last_rebalance_unix, updated_at)
            .await
    }

    async fn get_telemetry_counters(&self) -> Result<TelemetryCounters, DomainError> {
        self.inner.get_telemetry_counters().await
    }

    async fn purge_expired_drops(&self, cutoff_created_at: i64) -> Result<Vec<DropId>, DomainError> {
        self.inner.purge_expired_drops(cutoff_created_at).await
    }
}

#[tokio::test]
async fn get_api_drops_id_happy_paths_r2_local_can_reissue_ttl_and_zero_leaks() {
    let temp = TempDirGuard::new("story31_get_meta");
    let cfg_reissue_off = build_test_config(temp.path(), false, 60);
    let cfg_reissue_on = build_test_config(temp.path(), true, 60);

    let repo = Arc::new(SqliteDropRepository::connect("sqlite::memory:").await.unwrap());
    let local_store = Arc::new(LocalBlobStore::new(&cfg_reissue_on.local_storage_dir));
    local_store.ensure_root_dir().await.unwrap();
    let gw: Arc<dyn FiberGateway> = Arc::new(FnnRpcClient::from_app_config(&cfg_reissue_on).unwrap());
    let vault = Arc::new(RamPreimageVault::new());

    // Unwired storage-only router returns 503 SERVICE_UNAVAILABLE for both GET metadata and SSE events.
    let unwired_app = build_router_with_storage(
        Arc::clone(&cfg_reissue_on),
        local_store.clone(),
        repo.clone(),
    );
    let unwired_resp = unwired_app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/drops/kd_01J00000000000000000000000")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (status, _, json) = read_http_json(unwired_resp).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(json["error"]["code"], "SERVICE_UNAVAILABLE");

    let unwired_events_resp = unwired_app
        .oneshot(
            Request::builder()
                .uri("/api/drops/kd_01J00000000000000000000000/events")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (status, _, json) = read_http_json(unwired_events_resp).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(json["error"]["code"], "SERVICE_UNAVAILABLE");

    let now = current_unix_secs();

    // 1) PNG drop in Local mode with ENABLE_HOLD_INVOICE_REISSUE=false.
    let (png_rec, png_k) = make_pending_drop_record(now, now + 3600);
    repo.insert_drop(&png_rec).await.unwrap();
    vault.insert(&png_rec.drop_id, png_k.clone()).await;

    let app_off = build_router_with_services(
        Arc::clone(&cfg_reissue_off),
        local_store.clone(),
        repo.clone(),
        gw.clone(),
        vault.clone(),
    );
    let resp = app_off
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/drops/{}", png_rec.drop_id.as_str()))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (status, headers, body) = read_http_json(resp).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers.get(header::CACHE_CONTROL).unwrap(), "no-store");
    assert_eq!(headers.get(header::X_CONTENT_TYPE_OPTIONS).unwrap(), "nosniff");

    let obj = body.as_object().unwrap();
    assert_eq!(obj.len(), 13);
    assert_eq!(body["drop_id"], png_rec.drop_id.as_str());
    assert_eq!(body["status"], "Pending");
    assert_eq!(body["is_demo"], false);
    assert_eq!(body["hold_invoice"], png_rec.hold_invoice);
    assert_eq!(
        body["preview_url"],
        format!("/api/drops/{}/preview", png_rec.drop_id.as_str())
    );
    assert_eq!(
        body["ciphertext_url"],
        format!("/api/drops/{}/ciphertext", png_rec.drop_id.as_str())
    );
    assert_eq!(body["net_udt_base"], png_rec.net_udt_base);
    assert_eq!(body["fee_base"], png_rec.fee_base);
    assert_eq!(body["buyer_total_base"], png_rec.buyer_total_base);
    assert_eq!(body["expires_at"], png_rec.expiry_unix);
    assert_eq!(body["can_reissue"], false);
    assert!(body["settled_preimage_hex"].is_null());
    assert!(body["manifest"].is_object());
    assert_eq!(body["manifest"]["zip_entries"], json!([]));

    let raw_text = serde_json::to_string(&body).unwrap();
    let png_k_hex = hex::encode(*png_k);
    assert!(!raw_text.contains("salt_b64url"));
    assert!(!raw_text.contains("seller_token"));
    assert!(!raw_text.contains("seller_token_hash"));
    assert!(!raw_text.contains(&png_rec.seller_token_hash));
    assert!(!raw_text.contains(&png_rec.preview_object_key));
    assert!(!raw_text.contains(&png_rec.ciphertext_object_key));
    assert!(!raw_text.contains(&png_k_hex));

    // 2) ZIP drop in R2 mode with ENABLE_HOLD_INVOICE_REISSUE=true + K in vault -> can_reissue = true.
    let r2_store: Arc<dyn BlobStore> = Arc::new(
        R2BlobStore::new(R2Config {
            bucket: "kagidrop-test".to_string(),
            endpoint: "https://example.r2.cloudflarestorage.com".to_string(),
            public_origin: "https://cdn.kagidrop.test".to_string(),
            access_key_id: Zeroizing::new("test-key".to_string()),
            secret_access_key: Zeroizing::new("test-secret".to_string()),
            region: "auto".to_string(),
        })
        .unwrap(),
    );
    let (zip_rec, zip_k, zip_salt) = make_zip_drop_record(now, now + 7200);
    repo.insert_drop(&zip_rec).await.unwrap();
    vault.insert(&zip_rec.drop_id, zip_k.clone()).await;

    let app_on_r2 = build_router_with_services(
        Arc::clone(&cfg_reissue_on),
        r2_store.clone(),
        repo.clone(),
        gw.clone(),
        vault.clone(),
    );
    let resp = app_on_r2
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/drops/{}", zip_rec.drop_id.as_str()))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (status, _, body) = read_http_json(resp).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["is_demo"], true);
    assert_eq!(body["can_reissue"], true);
    assert_eq!(
        body["preview_url"],
        format!("https://cdn.kagidrop.test/{}", zip_rec.preview_object_key)
    );
    assert_eq!(
        body["ciphertext_url"],
        format!("https://cdn.kagidrop.test/{}", zip_rec.ciphertext_object_key)
    );
    assert_eq!(body["manifest"]["zip_entries_count"], 2);
    assert_eq!(body["manifest"]["zip_entries"].as_array().unwrap().len(), 2);
    assert!(!serde_json::to_string(&body).unwrap().contains(zip_salt.as_str()));

    // Without K in vault (simulated restart) -> can_reissue = false even when flag is true.
    vault.remove(&zip_rec.drop_id).await;
    let resp = app_on_r2
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/drops/{}", zip_rec.drop_id.as_str()))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (status, _, body) = read_http_json(resp).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["can_reissue"], false);

    // Settled transition -> settled_preimage_hex populated and can_reissue = false.
    let zip_k_hex = hex::encode(*zip_k);
    assert!(
        repo.cas_transition(
            &zip_rec.drop_id,
            &[DropStatus::Pending],
            DropStatus::Settled,
            Some(&zip_k_hex),
            CounterDelta::None,
            now + 5,
        )
        .await
        .unwrap()
    );
    let resp = app_on_r2
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/drops/{}", zip_rec.drop_id.as_str()))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (status, _, body) = read_http_json(resp).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "Settled");
    assert_eq!(body["can_reissue"], false);
    assert_eq!(body["settled_preimage_hex"], zip_k_hex);

    // Held, Expired, and Cancelled HTTP responses mask settled_preimage_hex and enforce can_reissue.
    let (state_rec, state_k) = make_pending_drop_record(now, now + 3600);
    repo.insert_drop(&state_rec).await.unwrap();
    vault.insert(&state_rec.drop_id, state_k).await;
    for (from, to, expected_reissue) in [
        (DropStatus::Pending, DropStatus::Held, true),
        (DropStatus::Held, DropStatus::Expired, true),
        (DropStatus::Expired, DropStatus::Cancelled, false),
    ] {
        assert!(
            repo.cas_transition(
                &state_rec.drop_id,
                &[from],
                to,
                None,
                CounterDelta::None,
                now + 6,
            )
            .await
            .unwrap()
        );
        let resp = app_on_r2
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/drops/{}", state_rec.drop_id.as_str()))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let (status, _, body) = read_http_json(resp).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["status"], format!("{to:?}"));
        assert_eq!(body["can_reissue"], expected_reissue);
        assert!(body["settled_preimage_hex"].is_null());
    }

    // 3) Malformed ID, missing ID, and TTL-expired drop -> 404 NOT_FOUND.
    for bad_uri in [
        "/api/drops/not-a-ulid",
        "/api/drops/kd_01J00000000000000000000000",
    ] {
        let resp = app_on_r2
            .clone()
            .oneshot(Request::builder().uri(bad_uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let (status, _, err_json) = read_http_json(resp).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "uri={bad_uri}");
        assert_eq!(err_json["error"]["code"], "NOT_FOUND");
    }

    let (expired_rec, _) = make_pending_drop_record(now - 60, now + 3600);
    repo.insert_drop(&expired_rec).await.unwrap();
    let resp = app_on_r2
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/drops/{}", expired_rec.drop_id.as_str()))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let (status, _, err_json) = read_http_json(resp).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(err_json["error"]["code"], "NOT_FOUND");
}

#[tokio::test]
async fn get_api_drops_id_events_sse_snapshot_live_deltas_heartbeat_lag_race_and_404() {
    let temp = TempDirGuard::new("story31_sse");
    let cfg = build_test_config(temp.path(), false, 60);
    let repo = Arc::new(SqliteDropRepository::connect("sqlite::memory:").await.unwrap());
    let local_store = Arc::new(LocalBlobStore::new(&cfg.local_storage_dir));
    local_store.ensure_root_dir().await.unwrap();
    let vault = Arc::new(RamPreimageVault::new());
    let coordinator = Arc::new(
        DropStateCoordinator::new(repo.clone(), vault.clone(), false)
            .with_heartbeat_interval(Duration::from_millis(60)),
    );
    let gw: Arc<dyn FiberGateway> = Arc::new(FnnRpcClient::from_app_config(&cfg).unwrap());
    let drop_service = Arc::new(DropService::new_with_coordinator(
        Arc::clone(&cfg),
        local_store.clone(),
        repo.clone(),
        gw,
        vault.clone(),
        Arc::clone(&coordinator),
    ));

    let app = build_router_with_drop_service(
        Arc::clone(&cfg),
        local_store.clone(),
        repo.clone(),
        drop_service,
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base_url = format!("http://{addr}");

    // 404 before SSE stream on malformed, missing, and TTL-expired drops.
    let resp_bad = client
        .get(format!("{base_url}/api/drops/not-a-valid-drop-id/events"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp_bad.status(), StatusCode::NOT_FOUND);

    let resp_missing = client
        .get(format!("{base_url}/api/drops/kd_01J00000000000000000000000/events"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp_missing.status(), StatusCode::NOT_FOUND);
    let err_json: Value = resp_missing.json().await.unwrap();
    assert_eq!(err_json["error"]["code"], "NOT_FOUND");

    let now = current_unix_secs();
    let (expired_rec, _) = make_pending_drop_record(now - 60, now + 3600);
    repo.insert_drop(&expired_rec).await.unwrap();
    let resp_expired = client
        .get(format!(
            "{base_url}/api/drops/{}/events",
            expired_rec.drop_id.as_str()
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp_expired.status(), StatusCode::NOT_FOUND);

    // Active drop SSE stream: headers, initial snapshot, live Pending -> Held -> Settled <= 1s, heartbeat.
    let (rec, k) = make_pending_drop_record(now, now + 3600);
    let k_hex = hex::encode(*k);
    repo.insert_drop(&rec).await.unwrap();
    vault.insert(&rec.drop_id, k).await;

    let mut sse_resp = client
        .get(format!("{base_url}/api/drops/{}/events", rec.drop_id.as_str()))
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let ct = sse_resp
        .headers()
        .get(header::CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(ct.starts_with("text/event-stream"), "ct={ct}");
    assert_eq!(
        sse_resp.headers().get(header::CACHE_CONTROL).unwrap(),
        "no-cache, no-store"
    );
    assert_eq!(sse_resp.headers().get("x-accel-buffering").unwrap(), "no");
    assert_eq!(
        sse_resp.headers().get(header::X_CONTENT_TYPE_OPTIONS).unwrap(),
        "nosniff"
    );

    let mut buf = String::new();
    let initial = next_sse_frame(&mut sse_resp, &mut buf, Duration::from_secs(2))
        .await
        .expect("initial status snapshot must arrive immediately");
    assert_eq!(initial.event, "status");
    let initial_json: Value = serde_json::from_str(&initial.data).unwrap();
    assert_eq!(initial_json, json!({"status": "Pending", "preimage_hex": null}));

    // Wait for at least one explicit `event: heartbeat`.
    let hb = next_sse_frame(&mut sse_resp, &mut buf, Duration::from_secs(2))
        .await
        .expect("heartbeat frame must arrive");
    assert_eq!(hb.event, "heartbeat");
    assert_eq!(hb.data, "{}");

    // Live Pending -> Held within <= 1s.
    let t0 = Instant::now();
    assert!(
        coordinator
            .commit_transition(StateTransitionRequest {
                drop_id: rec.drop_id.clone(),
                expected_from: vec![DropStatus::Pending],
                new_status: DropStatus::Held,
                settled_preimage_hex: None,
                counter_delta: CounterDelta::None,
                updated_at: now + 1,
            })
            .await
            .unwrap()
    );
    let held_frame = loop {
        let frame = next_sse_frame(&mut sse_resp, &mut buf, Duration::from_secs(1))
            .await
            .expect("Held SSE frame must arrive <= 1s");
        if frame.event == "status" {
            break frame;
        }
    };
    assert!(t0.elapsed() <= Duration::from_secs(1));
    let held_json: Value = serde_json::from_str(&held_frame.data).unwrap();
    assert_eq!(held_json, json!({"status": "Held", "preimage_hex": null}));

    // Live Held -> Settled with preimage_hex within <= 1s.
    let t1 = Instant::now();
    assert!(
        coordinator
            .commit_transition(StateTransitionRequest {
                drop_id: rec.drop_id.clone(),
                expected_from: vec![DropStatus::Held],
                new_status: DropStatus::Settled,
                settled_preimage_hex: Some(k_hex.clone()),
                counter_delta: CounterDelta::None,
                updated_at: now + 2,
            })
            .await
            .unwrap()
    );
    let settled_frame = loop {
        let frame = next_sse_frame(&mut sse_resp, &mut buf, Duration::from_secs(1))
            .await
            .expect("Settled SSE frame must arrive <= 1s");
        if frame.event == "status" {
            break frame;
        }
    };
    assert!(t1.elapsed() <= Duration::from_secs(1));
    let settled_json: Value = serde_json::from_str(&settled_frame.data).unwrap();
    assert_eq!(
        settled_json,
        json!({"status": "Settled", "preimage_hex": k_hex})
    );

    // Client disconnect cleans up active_channel_count.
    drop(sse_resp);
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert_eq!(coordinator.active_channel_count().await, 0);

    // Reconnecting to SSE on an already-Settled drop immediately delivers Settled + preimage_hex in initial snapshot.
    let mut settled_reconn = client
        .get(format!("{base_url}/api/drops/{}/events", rec.drop_id.as_str()))
        .send()
        .await
        .unwrap();
    assert_eq!(settled_reconn.status(), StatusCode::OK);
    let mut reconn_buf = String::new();
    let reconn_init = next_sse_frame(&mut settled_reconn, &mut reconn_buf, Duration::from_secs(2))
        .await
        .expect("already-Settled initial SSE snapshot must arrive");
    assert_eq!(reconn_init.event, "status");
    assert_eq!(
        serde_json::from_str::<Value>(&reconn_init.data).unwrap(),
        json!({"status": "Settled", "preimage_hex": k_hex})
    );
    drop(settled_reconn);
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert_eq!(coordinator.active_channel_count().await, 0);

    // Live Cancelled and Expired transitions emit preimage_hex: null over SSE.
    for target_status in [DropStatus::Expired, DropStatus::Cancelled] {
        let (term_rec, term_k) = make_pending_drop_record(now, now + 3600);
        repo.insert_drop(&term_rec).await.unwrap();
        vault.insert(&term_rec.drop_id, term_k).await;
        let mut term_resp = client
            .get(format!(
                "{base_url}/api/drops/{}/events",
                term_rec.drop_id.as_str()
            ))
            .send()
            .await
            .unwrap();
        let mut term_buf = String::new();
        let init_f = next_sse_frame(&mut term_resp, &mut term_buf, Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&init_f.data).unwrap()["status"],
            "Pending"
        );
        assert!(
            coordinator
                .commit_transition(StateTransitionRequest {
                    drop_id: term_rec.drop_id.clone(),
                    expected_from: vec![DropStatus::Pending],
                    new_status: target_status,
                    settled_preimage_hex: None,
                    counter_delta: CounterDelta::None,
                    updated_at: now + 3,
                })
                .await
                .unwrap()
        );
        let next_f = loop {
            let f = next_sse_frame(&mut term_resp, &mut term_buf, Duration::from_secs(1))
                .await
                .unwrap();
            if f.event == "status" {
                break f;
            }
        };
        assert_eq!(
            serde_json::from_str::<Value>(&next_f.data).unwrap(),
            json!({"status": format!("{target_status:?}"), "preimage_hex": null})
        );
        drop(term_resp);
    }

    // Connect-window race test (1): transition fires AFTER subscribe() and AFTER SQLite read starts
    // (returning stale Pending) so only subscribe-before-snapshot preserves the Held transition!
    let (race_rec, race_k) = make_pending_drop_record(now, now + 3600);
    repo.insert_drop(&race_rec).await.unwrap();
    vault.insert(&race_rec.drop_id, race_k).await;
    let entered = Arc::new(Notify::new());
    let proceed = Arc::new(Notify::new());
    let race_repo = Arc::new(ConnectRaceRepo {
        inner: repo.clone(),
        target_drop_id: race_rec.drop_id.clone(),
        entered_get_drop: entered.clone(),
        proceed_get_drop: proceed.clone(),
        armed: std::sync::atomic::AtomicBool::new(true),
        read_after_pause: false,
    });
    let race_coord = Arc::new(
        DropStateCoordinator::new(race_repo.clone(), vault.clone(), false)
            .with_heartbeat_interval(Duration::from_secs(30)),
    );
    let race_app = build_router_with_coordinator(
        Arc::clone(&cfg),
        local_store.clone(),
        race_repo,
        Arc::clone(&race_coord),
    );
    let race_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let race_addr = race_listener.local_addr().unwrap();
    let race_server = tokio::spawn(async move {
        axum::serve(race_listener, race_app).await.unwrap();
    });

    let sse_fut = tokio::spawn({
        let client = client.clone();
        let url = format!("http://{race_addr}/api/drops/{}/events", race_rec.drop_id.as_str());
        async move { client.get(url).send().await.unwrap() }
    });
    entered.notified().await;
    assert!(
        race_coord
            .commit_transition(StateTransitionRequest {
                drop_id: race_rec.drop_id.clone(),
                expected_from: vec![DropStatus::Pending],
                new_status: DropStatus::Held,
                settled_preimage_hex: None,
                counter_delta: CounterDelta::None,
                updated_at: now + 3,
            })
            .await
            .unwrap()
    );
    proceed.notify_one();

    let mut race_resp = sse_fut.await.unwrap();
    let mut race_buf = String::new();
    let race_f1 = next_sse_frame(&mut race_resp, &mut race_buf, Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&race_f1.data).unwrap()["status"],
        "Pending"
    );
    let race_f2 = next_sse_frame(&mut race_resp, &mut race_buf, Duration::from_secs(2))
        .await
        .expect("Held transition fired during connect window MUST NOT be lost");
    assert_eq!(
        serde_json::from_str::<Value>(&race_f2.data).unwrap()["status"],
        "Held"
    );
    drop(race_resp);
    race_server.abort();

    // Connect-window race test (2): Pending -> Held -> Settled commits AFTER subscribe() and
    // BEFORE get_drop() returns Settled. Must NOT emit stale Held after initial Settled snapshot!
    let (multi_rec, multi_k) = make_pending_drop_record(now, now + 3600);
    let multi_k_hex = hex::encode(*multi_k);
    repo.insert_drop(&multi_rec).await.unwrap();
    vault.insert(&multi_rec.drop_id, multi_k).await;
    let entered_m = Arc::new(Notify::new());
    let proceed_m = Arc::new(Notify::new());
    let multi_repo = Arc::new(ConnectRaceRepo {
        inner: repo.clone(),
        target_drop_id: multi_rec.drop_id.clone(),
        entered_get_drop: entered_m.clone(),
        proceed_get_drop: proceed_m.clone(),
        armed: std::sync::atomic::AtomicBool::new(true),
        read_after_pause: true,
    });
    let multi_coord = Arc::new(
        DropStateCoordinator::new(multi_repo.clone(), vault.clone(), false)
            .with_heartbeat_interval(Duration::from_secs(30)),
    );
    let multi_app = build_router_with_coordinator(
        Arc::clone(&cfg),
        local_store.clone(),
        multi_repo,
        Arc::clone(&multi_coord),
    );
    let multi_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let multi_addr = multi_listener.local_addr().unwrap();
    let multi_server = tokio::spawn(async move {
        axum::serve(multi_listener, multi_app).await.unwrap();
    });

    let multi_sse_fut = tokio::spawn({
        let client = client.clone();
        let url = format!(
            "http://{multi_addr}/api/drops/{}/events",
            multi_rec.drop_id.as_str()
        );
        async move { client.get(url).send().await.unwrap() }
    });
    entered_m.notified().await;
    assert!(
        multi_coord
            .commit_transition(StateTransitionRequest {
                drop_id: multi_rec.drop_id.clone(),
                expected_from: vec![DropStatus::Pending],
                new_status: DropStatus::Held,
                settled_preimage_hex: None,
                counter_delta: CounterDelta::None,
                updated_at: now + 4,
            })
            .await
            .unwrap()
    );
    assert!(
        multi_coord
            .commit_transition(StateTransitionRequest {
                drop_id: multi_rec.drop_id.clone(),
                expected_from: vec![DropStatus::Held],
                new_status: DropStatus::Settled,
                settled_preimage_hex: Some(multi_k_hex.clone()),
                counter_delta: CounterDelta::None,
                updated_at: now + 5,
            })
            .await
            .unwrap()
    );
    proceed_m.notify_one();

    let mut multi_resp = multi_sse_fut.await.unwrap();
    let mut multi_buf = String::new();
    let multi_f1 = next_sse_frame(&mut multi_resp, &mut multi_buf, Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&multi_f1.data).unwrap(),
        json!({"status": "Settled", "preimage_hex": multi_k_hex})
    );
    let stale_after_settled =
        next_sse_frame(&mut multi_resp, &mut multi_buf, Duration::from_millis(120)).await;
    assert!(
        stale_after_settled.is_none(),
        "must not emit stale Held or duplicate Settled after initial Settled snapshot: {stale_after_settled:?}"
    );
    drop(multi_resp);
    multi_server.abort();

    // Deterministic RecvError::Lagged resync test over real TCP SSE:
    // Pause inside get_drop AFTER reading Pending (so broadcast_rx is subscribed but SSE task has not
    // started polling yet), fire 36 transitions (>32 capacity) to force genuine RecvError::Lagged,
    // unblock, and verify initial Pending -> resynced Settled (< 36 frames, zero stale replay).
    let (lag_rec, lag_k) = make_pending_drop_record(now, now + 3600);
    let lag_k_hex = hex::encode(*lag_k);
    repo.insert_drop(&lag_rec).await.unwrap();
    vault.insert(&lag_rec.drop_id, lag_k).await;
    let entered_lag = Arc::new(Notify::new());
    let proceed_lag = Arc::new(Notify::new());
    let lag_repo = Arc::new(ConnectRaceRepo {
        inner: repo.clone(),
        target_drop_id: lag_rec.drop_id.clone(),
        entered_get_drop: entered_lag.clone(),
        proceed_get_drop: proceed_lag.clone(),
        armed: std::sync::atomic::AtomicBool::new(true),
        read_after_pause: false,
    });
    let coordinator2 = Arc::new(
        DropStateCoordinator::new(lag_repo.clone(), vault.clone(), false)
            .with_heartbeat_interval(Duration::from_secs(30)),
    );
    let app2 = build_router_with_coordinator(
        Arc::clone(&cfg),
        local_store.clone(),
        lag_repo,
        Arc::clone(&coordinator2),
    );
    let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr2 = listener2.local_addr().unwrap();
    let server2_handle = tokio::spawn(async move {
        axum::serve(listener2, app2).await.unwrap();
    });

    let lag_sse_fut = tokio::spawn({
        let client = client.clone();
        let url = format!(
            "http://{addr2}/api/drops/{}/events",
            lag_rec.drop_id.as_str()
        );
        async move { client.get(url).send().await.unwrap() }
    });
    entered_lag.notified().await;

    for i in 0..35 {
        let (from, to) = if i % 2 == 0 {
            (DropStatus::Pending, DropStatus::Held)
        } else {
            (DropStatus::Held, DropStatus::Pending)
        };
        assert!(
            coordinator2
                .commit_transition(StateTransitionRequest {
                    drop_id: lag_rec.drop_id.clone(),
                    expected_from: vec![from],
                    new_status: to,
                    settled_preimage_hex: None,
                    counter_delta: CounterDelta::None,
                    updated_at: now + 10 + i,
                })
                .await
                .unwrap()
        );
    }
    assert!(
        coordinator2
            .commit_transition(StateTransitionRequest {
                drop_id: lag_rec.drop_id.clone(),
                expected_from: vec![DropStatus::Pending, DropStatus::Held],
                new_status: DropStatus::Settled,
                settled_preimage_hex: Some(lag_k_hex.clone()),
                counter_delta: CounterDelta::None,
                updated_at: now + 50,
            })
            .await
            .unwrap()
    );
    proceed_lag.notify_one();

    let mut lag_resp = lag_sse_fut.await.unwrap();
    let mut lag_buf = String::new();
    let mut status_frames = Vec::new();
    for _ in 0..40 {
        let Some(frame) =
            next_sse_frame(&mut lag_resp, &mut lag_buf, Duration::from_millis(200)).await
        else {
            break;
        };
        if frame.event == "status" {
            let val: Value = serde_json::from_str(&frame.data).unwrap();
            status_frames.push(val);
        }
    }
    assert_eq!(status_frames.len(), 2, "frames={status_frames:?}");
    assert_eq!(status_frames[0]["status"], "Pending");
    assert_eq!(
        status_frames[1],
        json!({"status": "Settled", "preimage_hex": lag_k_hex})
    );
    drop(lag_resp);

    // Active SSE stream closes automatically once the drop reaches BLOB_TTL_SECS expiry.
    let ttl_cfg = build_test_config(temp.path(), false, 2);
    let ttl_coord = Arc::new(
        DropStateCoordinator::new(repo.clone(), vault.clone(), false)
            .with_heartbeat_interval(Duration::from_millis(60)),
    );
    let ttl_app = build_router_with_coordinator(
        ttl_cfg,
        local_store,
        repo.clone(),
        Arc::clone(&ttl_coord),
    );
    let ttl_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ttl_addr = ttl_listener.local_addr().unwrap();
    let ttl_server = tokio::spawn(async move {
        axum::serve(ttl_listener, ttl_app).await.unwrap();
    });
    let (ttl_rec, ttl_k) = make_pending_drop_record(current_unix_secs(), current_unix_secs() + 3600);
    repo.insert_drop(&ttl_rec).await.unwrap();
    vault.insert(&ttl_rec.drop_id, ttl_k).await;
    let mut ttl_resp = client
        .get(format!(
            "http://{ttl_addr}/api/drops/{}/events",
            ttl_rec.drop_id.as_str()
        ))
        .send()
        .await
        .unwrap();
    let mut ttl_buf = String::new();
    let ttl_init = next_sse_frame(&mut ttl_resp, &mut ttl_buf, Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&ttl_init.data).unwrap()["status"],
        "Pending"
    );
    let mut closed_on_ttl = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        match next_sse_frame(&mut ttl_resp, &mut ttl_buf, Duration::from_millis(250)).await {
            Some(frame) if frame.event == "heartbeat" => continue,
            Some(other) => panic!("unexpected frame after TTL loop: {other:?}"),
            None => {
                closed_on_ttl = true;
                break;
            }
        }
    }
    assert!(closed_on_ttl, "SSE stream must terminate when drop reaches BLOB_TTL_SECS");
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert_eq!(ttl_coord.active_channel_count().await, 0);

    ttl_server.abort();
    server_handle.abort();
    server2_handle.abort();
}

#[tokio::test]
async fn live_binary_smoke_serves_public_drop_metadata_and_sse_404() {
    let temp = TempDirGuard::new("story31_bin");
    let signing = SigningKey::from_bytes(
        &hex::decode(EXAMPLE_WORKER_PRIVKEY_HEX)
            .unwrap()
            .try_into()
            .unwrap(),
    );
    let pubkey_hex = hex::encode(signing.verifying_key().to_bytes());

    // Local mock fnn-seller JSON-RPC server so POST /api/drops creates a live Pending drop in RAM + SQLite.
    let mock_seller_app = axum::Router::new().route(
        "/",
        axum::routing::post(|axum::Json(req): axum::Json<Value>| async move {
            let id = req.get("id").cloned().unwrap_or(json!(1));
            let method = req.get("method").and_then(Value::as_str).unwrap_or("");
            let result = match method {
                "new_invoice" => json!({
                    "invoice_address": "fib1story31livependingholdinvoice",
                    "invoice": { "currency": "Fibt" }
                }),
                "get_invoice" => json!({ "status": "Open" }),
                "cancel_invoice" => json!({}),
                _ => json!({}),
            };
            axum::Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": result
            }))
        }),
    );
    let mock_seller_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_seller_addr = mock_seller_listener.local_addr().unwrap();
    let mock_seller_handle = tokio::spawn(async move {
        axum::serve(mock_seller_listener, mock_seller_app)
            .await
            .unwrap();
    });
    let mock_seller_url = format!("http://{mock_seller_addr}");

    let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let bind_addr = format!("127.0.0.1:{port}");
    let db_path = temp.path().join("bin.db");
    let db_url = format!("sqlite://{}", db_path.to_string_lossy().replace('\\', "/"));
    let blobs_dir = temp.path().join("blobs");

    let bin_path = env!("CARGO_BIN_EXE_kagidrop-api");
    let child = Command::new(bin_path)
        .env("KAGIDROP_ENV", "test")
        .env("FIBER_NETWORK_CURRENCY", "Fibt")
        .env("WORKER_ED25519_PRIVKEY", EXAMPLE_WORKER_PRIVKEY_HEX)
        .env("EXPECTED_WORKER_PUBKEY_ED25519", &pubkey_hex)
        .env("STORAGE_BACKEND", "local")
        .env("LOCAL_STORAGE_DIR", blobs_dir.to_string_lossy().as_ref())
        .env("DATABASE_URL", &db_url)
        .env("BIND_ADDR", &bind_addr)
        .env("FNN_BUYER_RPC_URL", &mock_seller_url)
        .env("FNN_LSP_RPC_URL", &mock_seller_url)
        .env("FNN_SELLER_RPC_URL", &mock_seller_url)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("failed to spawn kagidrop-api binary");
    let _guard = ChildKillGuard::new(child);

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base_url = format!("http://{bind_addr}");

    let mut ready = false;
    for _ in 0..40 {
        if let Ok(resp) = client.get(format!("{base_url}/api/config")).send().await
            && resp.status() == StatusCode::OK
        {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(ready, "kagidrop-api binary failed to listen on {bind_addr}");

    let meta_404 = client
        .get(format!("{base_url}/api/drops/kd_01J00000000000000000000000"))
        .send()
        .await
        .unwrap();
    assert_eq!(meta_404.status(), StatusCode::NOT_FOUND);

    let events_404 = client
        .get(format!(
            "{base_url}/api/drops/kd_01J00000000000000000000000/events"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(events_404.status(), StatusCode::NOT_FOUND);

    // Create a live Pending drop via POST /api/drops so volatile K resides in PreimageVault.
    let png = make_sample_png_bytes();
    let boundary = "----KagiDropStory31LiveSmoke";
    let mut multipart_body = Vec::new();
    multipart_body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"net_udt_base\"\r\n\r\n10000000\r\n"
        )
        .as_bytes(),
    );
    multipart_body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"sample.png\"\r\nContent-Type: image/png\r\n\r\n"
        )
        .as_bytes(),
    );
    multipart_body.extend_from_slice(&png);
    multipart_body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let create_resp = client
        .post(format!("{base_url}/api/drops"))
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(multipart_body)
        .send()
        .await
        .unwrap();
    assert_eq!(create_resp.status(), StatusCode::CREATED);
    let created_json: Value = create_resp.json().await.unwrap();
    let created_drop_id = created_json["drop_id"].as_str().unwrap().to_string();

    let meta_200 = client
        .get(format!("{base_url}/api/drops/{created_drop_id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(meta_200.status(), StatusCode::OK);
    assert_eq!(meta_200.headers().get(header::CACHE_CONTROL).unwrap(), "no-store");
    let meta_json: Value = meta_200.json().await.unwrap();
    assert_eq!(meta_json["drop_id"], created_drop_id);
    assert_eq!(meta_json["status"], "Pending");

    let mut events_200 = client
        .get(format!("{base_url}/api/drops/{created_drop_id}/events"))
        .send()
        .await
        .unwrap();
    assert_eq!(events_200.status(), StatusCode::OK);
    assert_eq!(
        events_200.headers().get("x-accel-buffering").unwrap(),
        "no"
    );
    let mut bin_buf = String::new();
    let init_frame = next_sse_frame(&mut events_200, &mut bin_buf, Duration::from_secs(2))
        .await
        .expect("live binary SSE must emit initial status snapshot");
    assert_eq!(init_frame.event, "status");
    assert_eq!(
        serde_json::from_str::<Value>(&init_frame.data).unwrap(),
        json!({"status": "Pending", "preimage_hex": null})
    );

    mock_seller_handle.abort();
}

#[tokio::test]
async fn sse_hardening_terminal_autoclose_shutdown_drain_stale_suppression_and_429_cap() {
    let temp = TempDirGuard::new("story31_sse_harden");
    let cfg = build_test_config(temp.path(), false, 120);
    let repo = Arc::new(SqliteDropRepository::connect("sqlite::memory:").await.unwrap());
    let local_store = Arc::new(LocalBlobStore::new(&cfg.local_storage_dir));
    local_store.ensure_root_dir().await.unwrap();
    let vault = Arc::new(RamPreimageVault::new());
    let coordinator = Arc::new(
        DropStateCoordinator::new(repo.clone(), vault.clone(), false)
            .with_heartbeat_interval(Duration::from_secs(30)),
    );
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);

    let app = build_router_with_deps(
        RouterDeps::new(Arc::clone(&cfg))
            .with_storage(local_store.clone(), repo.clone())
            .with_coordinator(Arc::clone(&coordinator))
            .with_shutdown_rx(shutdown_rx)
            .with_max_sse_connections(1),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base_url = format!("http://{addr}");
    let now = current_unix_secs();

    // 1. Initial terminal status (Settled / Cancelled) sends 1 snapshot frame and closes immediately
    //    without pinning an SSE connection slot or broadcast channel.
    let (settled_rec, settled_k) = make_pending_drop_record(now, now + 3600);
    let settled_k_hex = hex::encode(*settled_k);
    repo.insert_drop(&settled_rec).await.unwrap();
    assert!(
        coordinator
            .commit_transition(StateTransitionRequest {
                drop_id: settled_rec.drop_id.clone(),
                expected_from: vec![DropStatus::Pending],
                new_status: DropStatus::Settled,
                settled_preimage_hex: Some(settled_k_hex.clone()),
                counter_delta: CounterDelta::None,
                updated_at: now + 1,
            })
            .await
            .unwrap()
    );
    let mut term_resp = client
        .get(format!("{base_url}/api/drops/{}/events", settled_rec.drop_id))
        .send()
        .await
        .unwrap();
    assert_eq!(term_resp.status(), StatusCode::OK);
    let mut term_buf = String::new();
    let term_f = next_sse_frame(&mut term_resp, &mut term_buf, Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&term_f.data).unwrap(),
        json!({"status": "Settled", "preimage_hex": settled_k_hex})
    );
    assert!(
        next_sse_frame(&mut term_resp, &mut term_buf, Duration::from_secs(1))
            .await
            .is_none(),
        "initial terminal Settled SSE stream must close immediately (EOF)"
    );
    drop(term_resp);
    assert_eq!(coordinator.active_channel_count().await, 0);

    // 2. Live terminal transition closes stream cleanly after delivering Settled, freeing permit;
    //    meanwhile a concurrent second SSE stream beyond max_sse_connections=1 returns 429.
    let (live_rec, live_k) = make_pending_drop_record(now, now + 3600);
    let live_k_hex = hex::encode(*live_k);
    repo.insert_drop(&live_rec).await.unwrap();
    vault.insert(&live_rec.drop_id, live_k).await;
    let mut live_resp = client
        .get(format!("{base_url}/api/drops/{}/events", live_rec.drop_id))
        .send()
        .await
        .unwrap();
    assert_eq!(live_resp.status(), StatusCode::OK);
    let mut live_buf = String::new();
    let _ = next_sse_frame(&mut live_resp, &mut live_buf, Duration::from_secs(2))
        .await
        .unwrap();

    let cap_429 = client
        .get(format!("{base_url}/api/drops/{}/events", live_rec.drop_id))
        .send()
        .await
        .unwrap();
    assert_eq!(cap_429.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(cap_429.headers().get(header::RETRY_AFTER).unwrap(), "5");
    let cap_json: Value = cap_429.json().await.unwrap();
    assert_eq!(cap_json["error"]["code"], "RATE_LIMITED");

    assert!(
        coordinator
            .commit_transition(StateTransitionRequest {
                drop_id: live_rec.drop_id.clone(),
                expected_from: vec![DropStatus::Pending],
                new_status: DropStatus::Cancelled,
                settled_preimage_hex: None,
                counter_delta: CounterDelta::None,
                updated_at: now + 2,
            })
            .await
            .unwrap()
    );
    let cancel_f = next_sse_frame(&mut live_resp, &mut live_buf, Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&cancel_f.data).unwrap(),
        json!({"status": "Cancelled", "preimage_hex": null})
    );
    assert!(
        next_sse_frame(&mut live_resp, &mut live_buf, Duration::from_secs(1))
            .await
            .is_none(),
        "live terminal Cancelled SSE stream must auto-close after sending frame"
    );
    drop(live_resp);
    let _ = live_k_hex;

    // 3. Stale Expired -> Held regression suppression during lag resync:
    //    After delivering Expired, a lagged resync returning Held must NOT emit Held.
    struct StaleHeldAfterExpiredRepo {
        inner: Arc<SqliteDropRepository>,
        target_drop_id: DropId,
        entered_second_get: Arc<Notify>,
        proceed_second_get: Arc<Notify>,
        calls: std::sync::atomic::AtomicUsize,
    }
    #[async_trait]
    impl DropRepository for StaleHeldAfterExpiredRepo {
        async fn insert_drop(&self, record: &DropRecord) -> Result<(), DomainError> {
            self.inner.insert_drop(record).await
        }
        async fn get_drop(&self, drop_id: &DropId) -> Result<Option<DropRecord>, DomainError> {
            let mut rec = self.inner.get_drop(drop_id).await?;
            if drop_id == &self.target_drop_id {
                let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if n == 1 {
                    self.entered_second_get.notify_one();
                    self.proceed_second_get.notified().await;
                    if let Some(ref mut r) = rec {
                        r.status = DropStatus::Held;
                        r.settled_preimage_hex = None;
                    }
                }
            }
            Ok(rec)
        }
        async fn list_active_drops(&self) -> Result<Vec<DropRecord>, DomainError> {
            self.inner.list_active_drops().await
        }
        async fn list_recent_drops(&self, limit: usize) -> Result<Vec<DropRecord>, DomainError> {
            self.inner.list_recent_drops(limit).await
        }
        async fn cas_transition(
            &self,
            drop_id: &DropId,
            expected_from: &[DropStatus],
            new_status: DropStatus,
            settled_preimage_hex: Option<&str>,
            counter_delta: CounterDelta,
            updated_at: i64,
        ) -> Result<bool, DomainError> {
            self.inner
                .cas_transition(
                    drop_id,
                    expected_from,
                    new_status,
                    settled_preimage_hex,
                    counter_delta,
                    updated_at,
                )
                .await
        }
        async fn update_reissued_invoice(
            &self,
            drop_id: &DropId,
            hold_invoice: &str,
            manifest_json: &str,
            expiry_unix: i64,
            updated_at: i64,
        ) -> Result<bool, DomainError> {
            self.inner
                .update_reissued_invoice(drop_id, hold_invoice, manifest_json, expiry_unix, updated_at)
                .await
        }
        async fn update_rebalance_status(
            &self,
            status: &str,
            last_rebalance_unix: Option<i64>,
            updated_at: i64,
        ) -> Result<(), DomainError> {
            self.inner
                .update_rebalance_status(status, last_rebalance_unix, updated_at)
                .await
        }
        async fn get_telemetry_counters(&self) -> Result<TelemetryCounters, DomainError> {
            self.inner.get_telemetry_counters().await
        }
        async fn purge_expired_drops(&self, cutoff: i64) -> Result<Vec<DropId>, DomainError> {
            self.inner.purge_expired_drops(cutoff).await
        }
    }

    let (stale_rec, _) = make_pending_drop_record(now, now + 3600);
    repo.insert_drop(&stale_rec).await.unwrap();
    assert!(
        coordinator
            .commit_transition(StateTransitionRequest {
                drop_id: stale_rec.drop_id.clone(),
                expected_from: vec![DropStatus::Pending],
                new_status: DropStatus::Expired,
                settled_preimage_hex: None,
                counter_delta: CounterDelta::None,
                updated_at: now + 3,
            })
            .await
            .unwrap()
    );
    let entered_stale = Arc::new(Notify::new());
    let proceed_stale = Arc::new(Notify::new());
    let stale_repo = Arc::new(StaleHeldAfterExpiredRepo {
        inner: repo.clone(),
        target_drop_id: stale_rec.drop_id.clone(),
        entered_second_get: entered_stale.clone(),
        proceed_second_get: proceed_stale.clone(),
        calls: std::sync::atomic::AtomicUsize::new(0),
    });
    let stale_coord = Arc::new(
        DropStateCoordinator::new(stale_repo.clone(), vault.clone(), true)
            .with_heartbeat_interval(Duration::from_secs(30)),
    );
    let stale_app = build_router_with_coordinator(
        Arc::clone(&cfg),
        local_store.clone(),
        stale_repo,
        Arc::clone(&stale_coord),
    );
    let stale_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let stale_addr = stale_listener.local_addr().unwrap();
    let stale_server = tokio::spawn(async move {
        axum::serve(stale_listener, stale_app).await.unwrap();
    });

    let mut stale_resp = client
        .get(format!("http://{stale_addr}/api/drops/{}/events", stale_rec.drop_id))
        .send()
        .await
        .unwrap();
    let mut stale_buf = String::new();
    let stale_init = next_sse_frame(&mut stale_resp, &mut stale_buf, Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&stale_init.data).unwrap()["status"],
        "Expired"
    );
    // Simulate a late out-of-order Held broadcast event arriving after Expired was emitted;
    // the SSE loop must suppress Expired -> Held regression completely.
    assert!(
        stale_coord
            .commit_transition(StateTransitionRequest {
                drop_id: stale_rec.drop_id.clone(),
                expected_from: vec![DropStatus::Expired],
                new_status: DropStatus::Held,
                settled_preimage_hex: None,
                counter_delta: CounterDelta::None,
                updated_at: now + 4,
            })
            .await
            .unwrap()
    );
    assert!(
        next_sse_frame(&mut stale_resp, &mut stale_buf, Duration::from_millis(180))
            .await
            .is_none(),
        "SSE stream must suppress stale Expired -> Held regression frame"
    );

    // 4. shutdown_rx drain closes active Pending/Expired SSE stream immediately.
    let (drain_rec, _) = make_pending_drop_record(now, now + 3600);
    repo.insert_drop(&drain_rec).await.unwrap();
    let mut drain_resp = client
        .get(format!("{base_url}/api/drops/{}/events", drain_rec.drop_id))
        .send()
        .await
        .unwrap();
    let mut drain_buf = String::new();
    let drain_init = next_sse_frame(&mut drain_resp, &mut drain_buf, Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&drain_init.data).unwrap()["status"],
        "Pending"
    );
    let _ = shutdown_tx.send(true);
    assert!(
        next_sse_frame(&mut drain_resp, &mut drain_buf, Duration::from_secs(2))
            .await
            .is_none(),
        "active SSE stream must terminate promptly when shutdown_rx signals true"
    );

    drop(stale_resp);
    stale_server.abort();
    server_handle.abort();
}
