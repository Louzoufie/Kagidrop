mod common;

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::SigningKey;
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::{Notify, watch};
use tower::ServiceExt;
use tracing_subscriber::EnvFilter;
use zeroize::Zeroizing;

use common::{
    MockFiberTrio, SharedBufferMakeWriter, TempDirGuard, current_unix_secs,
    ensure_global_tracing_noop, make_sample_png_bytes, next_sse_frame, read_http_json,
    test_signing_key,
};
use kagidrop_api::adapters::fnn_rpc::FnnRpcClient;
use kagidrop_api::adapters::http::{build_router, build_router_with_drop_service};
use kagidrop_api::adapters::local_store::LocalBlobStore;
use kagidrop_api::adapters::ram_vault::RamPreimageVault;
use kagidrop_api::adapters::sqlite::SqliteDropRepository;
use kagidrop_api::application::config::{AppConfig, EXAMPLE_WORKER_PRIVKEY_HEX};
use kagidrop_api::application::demo_registry::{DemoDropEntry, DemoDropRegistry, DemoSlot};
use kagidrop_api::application::drop_service::{
    CreateDropInput, DEFAULT_INTERACTIVE_DEMO_YIELD, DropService,
};
use kagidrop_api::application::state_coordinator::{
    DropStateCoordinator, StateTransitionRequest,
};
use kagidrop_api::domain::anti_bomb::{InspectedPayload, inspect_payload};
use kagidrop_api::domain::attest::render_watermarked_preview;
use kagidrop_api::domain::error::DomainError;
use kagidrop_api::domain::models::{
    DropId, DropRecord, DropStatus, FileType, HoldInvoiceCreated, HoldInvoiceParams, InvoiceState,
    NodeHealth, PaymentResult, UdtTypeScript,
};
use kagidrop_api::domain::ports::{CounterDelta, DropRepository, FiberGateway, PreimageVault};
use kagidrop_api::workers::demo_bootstrapper::{
    DemoBootstrapper, hd_image_fixture_bytes, zip_archive_fixture_bytes,
};
use kagidrop_api::workers::settlement_watcher::SettlementWatcher;
use kagidrop_api::workers::ttl_sweeper::TtlSweeper;

fn try_decrement_nonzero(counter: &AtomicUsize) -> bool {
    let mut cur = counter.load(Ordering::SeqCst);
    while cur > 0 {
        match counter.compare_exchange_weak(cur, cur - 1, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => return true,
            Err(next) => cur = next,
        }
    }
    false
}

fn base_env() -> HashMap<String, String> {
    let key = test_signing_key();
    let pubkey = hex::encode(key.verifying_key().to_bytes());
    HashMap::from([
        ("FIBER_NETWORK_CURRENCY".to_string(), "Fibt".to_string()),
        (
            "WORKER_ED25519_PRIVKEY".to_string(),
            EXAMPLE_WORKER_PRIVKEY_HEX.to_string(),
        ),
        ("EXPECTED_WORKER_PUBKEY_ED25519".to_string(), pubkey),
    ])
}

fn make_demo_entry(slot: DemoSlot, drop_id: DropId, salt: &str, expires_at: i64, created_at: i64) -> DemoDropEntry {
    DemoDropEntry {
        slot,
        drop_id,
        filename: match slot {
            DemoSlot::HdImage => "Hero_Sculpt_Studio_HD.png".to_string(),
            DemoSlot::ZipArchive => "bali-brand-kit-v3.zip".to_string(),
        },
        file_type: match slot {
            DemoSlot::HdImage => FileType::Png,
            DemoSlot::ZipArchive => FileType::Zip,
        },
        plaintext_size_bytes: 2_048,
        net_udt_base: "20000000".to_string(),
        fee_base: "300000".to_string(),
        buyer_total_base: "20300000".to_string(),
        salt_b64url: Zeroizing::new(salt.to_string()),
        expires_at,
        created_at,
    }
}

fn make_drop_record(drop_id: &DropId, is_demo: bool, status: DropStatus, created_at: i64, expiry_unix: i64) -> DropRecord {
    let payment_hash = kagidrop_api::domain::crypto::sha256_hex(drop_id.as_str().as_bytes());
    let pubkey = hex::encode(test_signing_key().verifying_key().to_bytes());
    let manifest_json = serde_json::json!({
        "version": "1.0",
        "drop_id": drop_id.as_str(),
        "file_type": "png",
        "filename": "Hero_Sculpt_Studio_HD.png",
        "plaintext_size_bytes": 2048,
        "plaintext_sha256": "11".repeat(32),
        "ciphertext_sha256": "22".repeat(32),
        "preview_sha256": "33".repeat(32),
        "payment_hash": payment_hash,
        "hash_algorithm": "sha256",
        "udt_amount": "20000000",
        "expiry_unix": expiry_unix,
        "zip_entries_count": 0,
        "zip_entries": [],
        "worker_pubkey_ed25519": pubkey,
        "worker_signature": "ff".repeat(64),
    })
    .to_string();
    DropRecord {
        drop_id: drop_id.clone(),
        is_demo,
        status,
        payment_hash,
        hold_invoice: format!("fib1hold_{}", drop_id.as_str()),
        seller_token_hash: "bb".repeat(32),
        net_udt_base: "20000000".to_string(),
        fee_base: "300000".to_string(),
        buyer_total_base: "20300000".to_string(),
        manifest_json,
        preview_object_key: format!("previews/{}.png", drop_id.as_str()),
        preview_content_type: "image/png".to_string(),
        ciphertext_object_key: format!("blobs/{}.enc", drop_id.as_str()),
        settled_preimage_hex: if status == DropStatus::Settled {
            Some("cc".repeat(32))
        } else {
            None
        },
        expiry_unix,
        created_at,
        updated_at: created_at,
    }
}

#[test]
fn task1_config_demo_bootstrapper_defaults_by_env_and_preserves_public_dto() {
    let dev_cfg = AppConfig::from_map(&base_env()).expect("dev config");
    assert!(dev_cfg.demo_bootstrapper_enabled);

    let mut test_vars = base_env();
    test_vars.insert("KAGIDROP_ENV".to_string(), "test".to_string());
    let test_cfg = AppConfig::from_map(&test_vars).expect("test config");
    assert!(!test_cfg.demo_bootstrapper_enabled);

    test_vars.insert("DEMO_BOOTSTRAPPER_ENABLED".to_string(), "true".to_string());
    let test_opted_in = AppConfig::from_map(&test_vars).expect("test opt-in");
    assert!(test_opted_in.demo_bootstrapper_enabled);

    let mut prod_vars = base_env();
    let prod_sk = SigningKey::from_bytes(&[0x09; 32]);
    prod_vars.insert("KAGIDROP_ENV".to_string(), "production".to_string());
    prod_vars.insert("WORKER_ED25519_PRIVKEY".to_string(), hex::encode([0x09; 32]));
    prod_vars.insert(
        "EXPECTED_WORKER_PUBKEY_ED25519".to_string(),
        hex::encode(prod_sk.verifying_key().to_bytes()),
    );
    let prod_cfg = AppConfig::from_map(&prod_vars).expect("prod config");
    assert!(prod_cfg.demo_bootstrapper_enabled);

    let dbg = format!("{test_opted_in:?}");
    assert!(dbg.contains("demo_bootstrapper_enabled: true"));

    let public_json = serde_json::to_value(prod_cfg.to_public_dto()).unwrap();
    assert_eq!(
        public_json,
        serde_json::json!({
            "max_upload_bytes": 262_144_000u64,
            "rebalancer_mode": "auto",
            "can_reissue_enabled": false,
            "network_currency": "Fibt"
        })
    );
}

#[tokio::test]
async fn task1_demo_registry_redacts_debug_orders_slots_and_prunes_on_coordinator_and_ttl() {
    let registry = Arc::new(DemoDropRegistry::new());
    let zip_id = DropId::new();
    let img_id = DropId::new();
    let now = current_unix_secs();

    let zip_entry = make_demo_entry(DemoSlot::ZipArchive, zip_id.clone(), "k9P2mV8xQ4rT7nB1wZ5cAA", now + 3_600, now);
    let img_entry = make_demo_entry(DemoSlot::HdImage, img_id.clone(), "m8Q3nW9yR5sU8pC2xA6dAQ", now + 3_600, now);

    // Verify Debug redaction on DemoDropEntry and DemoDropDto
    let entry_dbg = format!("{img_entry:?}");
    assert!(!entry_dbg.contains("m8Q3nW9yR5sU8pC2xA6dAQ"));
    assert!(entry_dbg.contains("[REDACTED]"));

    registry.upsert_slot(zip_entry).await;
    registry.upsert_slot(img_entry).await;

    let snap = registry.snapshot_entries().await;
    assert_eq!(snap.len(), 2);
    assert_eq!(snap[0].slot, DemoSlot::HdImage);
    assert_eq!(snap[1].slot, DemoSlot::ZipArchive);
    assert_eq!(
        registry.occupied_slots().await,
        vec![DemoSlot::HdImage, DemoSlot::ZipArchive]
    );

    // Wire SQLite + Coordinator + TtlSweeper + DropService sharing registry
    let temp = TempDirGuard::new("story51_task1_prune");
    let db_path = temp.path().join("test.db");
    let db_url = format!("sqlite://{}?mode=rwc", db_path.display());
    let mut vars = base_env();
    vars.insert("KAGIDROP_ENV".to_string(), "test".to_string());
    vars.insert("DATABASE_URL".to_string(), db_url.clone());
    vars.insert(
        "LOCAL_STORAGE_DIR".to_string(),
        temp.path().join("blobs").display().to_string(),
    );
    vars.insert("BLOB_TTL_SECS".to_string(), "60".to_string());
    let config = Arc::new(AppConfig::from_map(&vars).unwrap());
    let repo = Arc::new(SqliteDropRepository::connect(&config.database_url).await.unwrap());
    let repo_dyn: Arc<dyn DropRepository> = repo.clone();
    let store = Arc::new(LocalBlobStore::new(&config.local_storage_dir));
    store.ensure_root_dir().await.unwrap();
    let store_dyn: Arc<dyn kagidrop_api::domain::ports::BlobStore> = store;
    let vault: Arc<dyn PreimageVault> = Arc::new(RamPreimageVault::new());
    let gw: Arc<dyn FiberGateway> = Arc::new(FnnRpcClient::from_app_config(&config).unwrap());

    repo.insert_drop(&make_drop_record(&img_id, true, DropStatus::Pending, now - 10, now + 3_600))
        .await
        .unwrap();
    repo.insert_drop(&make_drop_record(&zip_id, true, DropStatus::Pending, now - 10, now + 3_600))
        .await
        .unwrap();

    let coordinator = Arc::new(
        DropStateCoordinator::new(Arc::clone(&repo_dyn), Arc::clone(&vault), false)
            .with_demo_registry(Arc::clone(&registry)),
    );
    let drop_service = Arc::new(DropService::new_with_coordinator(
        Arc::clone(&config),
        Arc::clone(&store_dyn),
        Arc::clone(&repo_dyn),
        Arc::clone(&gw),
        Arc::clone(&vault),
        Arc::clone(&coordinator),
    ));

    let dtos = drop_service.list_demo_drops_at(now).await.unwrap();
    assert_eq!(dtos.len(), 2);
    assert_eq!(dtos[0].drop_id, img_id);
    assert_eq!(dtos[1].drop_id, zip_id);
    let dto_dbg = format!("{:?}", dtos[0]);
    assert!(!dto_dbg.contains("m8Q3nW9yR5sU8pC2xA6dAQ"));
    assert!(dto_dbg.contains("[REDACTED]"));

    // Transition img_id Pending -> Held via coordinator: immediately prunes img_id and fires transition_notify
    let notified = coordinator.transition_notifier().notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
    let transitioned = coordinator
        .commit_transition(StateTransitionRequest {
            drop_id: img_id.clone(),
            expected_from: vec![DropStatus::Pending],
            new_status: DropStatus::Held,
            settled_preimage_hex: None,
            counter_delta: CounterDelta::None,
            updated_at: now,
        })
        .await
        .unwrap();
    assert!(transitioned);
    tokio::time::timeout(Duration::from_millis(100), notified)
        .await
        .expect("coordinator transition_notify must wake");

    assert_eq!(registry.occupied_slots().await, vec![DemoSlot::ZipArchive]);
    assert_eq!(drop_service.list_demo_drops_at(now).await.unwrap().len(), 1);

    // TtlSweeper purge of zip_id notifies coordinator and prunes registry
    let sweeper = TtlSweeper::new(
        Arc::clone(&repo_dyn),
        Arc::clone(&store_dyn),
        config.storage_backend,
        config.blob_ttl_secs,
    )
    .with_vault(Arc::clone(&vault))
    .with_state_coordinator(Arc::clone(&coordinator));

    let ttl_notified = coordinator.transition_notifier().notified();
    tokio::pin!(ttl_notified);
    ttl_notified.as_mut().enable();
    let report = sweeper.sweep_once(now + 120).await.unwrap();
    assert_eq!(report.purged_drop_ids.len(), 2);
    tokio::time::timeout(Duration::from_millis(100), ttl_notified)
        .await
        .expect("ttl_sweeper purge must notify coordinator");
    assert!(registry.occupied_slots().await.is_empty());
}

#[tokio::test]
async fn task1_semaphore_priority_yields_to_interactive_while_preserving_interactive_429() {
    let temp = TempDirGuard::new("story51_task1_sem");
    let mut vars = base_env();
    vars.insert("KAGIDROP_ENV".to_string(), "test".to_string());
    vars.insert(
        "DATABASE_URL".to_string(),
        format!("sqlite://{}?mode=rwc", temp.path().join("db.sqlite").display()),
    );
    vars.insert(
        "LOCAL_STORAGE_DIR".to_string(),
        temp.path().join("blobs").display().to_string(),
    );
    let config = Arc::new(AppConfig::from_map(&vars).unwrap());
    let repo: Arc<dyn DropRepository> =
        Arc::new(SqliteDropRepository::connect(&config.database_url).await.unwrap());
    let store = Arc::new(LocalBlobStore::new(&config.local_storage_dir));
    store.ensure_root_dir().await.unwrap();
    let store_dyn: Arc<dyn kagidrop_api::domain::ports::BlobStore> = store;
    let vault: Arc<dyn PreimageVault> = Arc::new(RamPreimageVault::new());
    let gw: Arc<dyn FiberGateway> = Arc::new(FnnRpcClient::from_app_config(&config).unwrap());
    let drop_service = Arc::new(DropService::new(config, store_dyn, repo, gw, vault));

    // 1. Direct interactive permit still enforces immediate 429 WorkerBusy for concurrent interactive callers
    let held_interactive = drop_service.try_acquire_attestation_permit().unwrap();
    let err = drop_service
        .acquire_interactive_attestation_permit(Duration::from_secs(2))
        .await
        .unwrap_err();
    assert!(matches!(err, DomainError::WorkerBusy { retry_after_secs: 5 }));
    assert!(drop_service.acquire_demo_attestation_permit().is_none());
    drop(held_interactive);

    // 2. Active demo permit causes interactive caller to wait cleanly until demo releases, while
    // blocking demo acquisition while interactive guard is active.
    let demo_guard = drop_service
        .acquire_demo_attestation_permit()
        .expect("demo permit available");
    let svc_clone = Arc::clone(&drop_service);
    let entered = Arc::new(Notify::new());
    let entered_clone = Arc::clone(&entered);

    let interactive_task = tokio::spawn(async move {
        entered_clone.notify_one();
        svc_clone
            .acquire_interactive_attestation_permit(Duration::from_secs(2))
            .await
    });

    entered.notified().await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    drop(demo_guard);

    let (interactive_guard, interactive_permit) = interactive_task
        .await
        .unwrap()
        .expect("interactive caller must acquire once demo releases");

    // While interactive guard + permit are held, demo must yield immediately
    assert!(drop_service.acquire_demo_attestation_permit().is_none());
    drop(interactive_permit);
    drop(interactive_guard);

    // Once interactive drops, demo can acquire again
    let demo_again = drop_service.acquire_demo_attestation_permit();
    assert!(demo_again.is_some());
}

#[tokio::test]
async fn task2_bundled_fixtures_pass_anti_bomb_preview_and_bootstrapper_reconcile_and_backoff() {
    let hd_bytes = hd_image_fixture_bytes();
    let zip_bytes = zip_archive_fixture_bytes();

    match inspect_payload(hd_bytes).expect("HD PNG must pass anti_bomb") {
        InspectedPayload::Image {
            file_type,
            width,
            height,
        } => {
            assert_eq!(file_type, FileType::Png);
            assert_eq!((width, height), (1_920, 1_080));
        }
        other => panic!("expected Image payload, got {other:?}"),
    }
    let (preview_bytes, preview_ct) =
        render_watermarked_preview(hd_bytes, FileType::Png).expect("watermarked preview");
    assert_eq!(preview_ct, "image/png");
    assert!(!preview_bytes.is_empty());

    match inspect_payload(zip_bytes).expect("ZIP must pass anti_bomb") {
        InspectedPayload::Zip { entries, .. } => {
            let paths: Vec<&str> = entries.iter().map(|e| e.path.as_str()).collect();
            assert_eq!(
                paths,
                vec![
                    "assets/README.md",
                    "assets/palette.json",
                    "assets/kagidrop-mark.svg",
                    "assets/manifest-notes.txt",
                ]
            );
        }
        other => panic!("expected Zip payload, got {other:?}"),
    }

    // max_upload_bytes guard rejects oversized fixture cleanly
    let temp_small = TempDirGuard::new("story51_small_cap");
    let mut small_vars = base_env();
    small_vars.insert("KAGIDROP_ENV".to_string(), "test".to_string());
    small_vars.insert(
        "DATABASE_URL".to_string(),
        format!("sqlite://{}?mode=rwc", temp_small.path().join("db.sqlite").display()),
    );
    small_vars.insert(
        "LOCAL_STORAGE_DIR".to_string(),
        temp_small.path().join("blobs").display().to_string(),
    );
    small_vars.insert("MAX_UPLOAD_BYTES".to_string(), "128".to_string());
    let small_cfg = Arc::new(AppConfig::from_map(&small_vars).unwrap());
    let small_repo: Arc<dyn DropRepository> =
        Arc::new(SqliteDropRepository::connect(&small_cfg.database_url).await.unwrap());
    let small_store = Arc::new(LocalBlobStore::new(&small_cfg.local_storage_dir));
    small_store.ensure_root_dir().await.unwrap();
    let small_store_dyn: Arc<dyn kagidrop_api::domain::ports::BlobStore> = small_store;
    let small_vault: Arc<dyn PreimageVault> = Arc::new(RamPreimageVault::new());
    let small_gw: Arc<dyn FiberGateway> = Arc::new(FnnRpcClient::from_app_config(&small_cfg).unwrap());
    let small_coord = Arc::new(DropStateCoordinator::new(
        Arc::clone(&small_repo),
        Arc::clone(&small_vault),
        false,
    ));
    let small_svc = Arc::new(DropService::new_with_coordinator(
        Arc::clone(&small_cfg),
        small_store_dyn,
        Arc::clone(&small_repo),
        small_gw,
        small_vault,
        Arc::clone(&small_coord),
    ));
    let small_boot = DemoBootstrapper::new(small_cfg, small_repo, small_svc, small_coord);
    let err = small_boot
        .reconcile_once(current_unix_secs())
        .await
        .unwrap_err();
    assert!(matches!(err, DomainError::PayloadTooLarge(_)));

    // Transient seller_new_hold_invoice error recovers on next backoff tick in spawn()
    struct FlakyInvoiceGateway {
        inner: FnnRpcClient,
        fail_first_n: AtomicUsize,
    }
    #[async_trait::async_trait]
    impl FiberGateway for FlakyInvoiceGateway {
        async fn seller_new_hold_invoice(
            &self,
            params: HoldInvoiceParams,
        ) -> Result<HoldInvoiceCreated, DomainError> {
            if try_decrement_nonzero(&self.fail_first_n) {
                return Err(DomainError::UpstreamRpc("transient fnn error".to_string()));
            }
            self.inner.seller_new_hold_invoice(params).await
        }
        async fn seller_get_invoice(&self, payment_hash_hex: &str) -> Result<InvoiceState, DomainError> {
            self.inner.seller_get_invoice(payment_hash_hex).await
        }
        async fn seller_settle_invoice(
            &self,
            payment_hash_hex: &str,
            preimage: &Zeroizing<[u8; 32]>,
        ) -> Result<(), DomainError> {
            self.inner.seller_settle_invoice(payment_hash_hex, preimage).await
        }
        async fn seller_cancel_invoice(&self, payment_hash_hex: &str) -> Result<(), DomainError> {
            self.inner.seller_cancel_invoice(payment_hash_hex).await
        }
        async fn buyer_send_payment(
            &self,
            invoice: &str,
            max_fee_amount: u64,
            max_fee_rate: u64,
        ) -> Result<PaymentResult, DomainError> {
            self.inner
                .buyer_send_payment(invoice, max_fee_amount, max_fee_rate)
                .await
        }
        async fn buyer_get_payment(&self, payment_hash_hex: &str) -> Result<PaymentResult, DomainError> {
            self.inner.buyer_get_payment(payment_hash_hex).await
        }
        async fn node_health(&self) -> Vec<NodeHealth> {
            self.inner.node_health().await
        }
        async fn execute_reverse_rebalance(&self, amount_udt_base: u64) -> Result<(), DomainError> {
            self.inner.execute_reverse_rebalance(amount_udt_base).await
        }
    }

    let udt = UdtTypeScript {
        code_hash: format!("0x{}", "00".repeat(32)),
        hash_type: "type".to_string(),
        args: "0x".to_string(),
    };
    let trio = MockFiberTrio::spawn(udt.clone()).await;
    let temp = TempDirGuard::new("story51_task2_boot");
    let mut vars = base_env();
    vars.insert("KAGIDROP_ENV".to_string(), "test".to_string());
    vars.insert("DEMO_BOOTSTRAPPER_ENABLED".to_string(), "true".to_string());
    vars.insert(
        "DATABASE_URL".to_string(),
        format!("sqlite://{}?mode=rwc", temp.path().join("db.sqlite").display()),
    );
    vars.insert(
        "LOCAL_STORAGE_DIR".to_string(),
        temp.path().join("blobs").display().to_string(),
    );
    vars.insert("FNN_BUYER_RPC_URL".to_string(), trio.buyer_url.clone());
    vars.insert("FNN_LSP_RPC_URL".to_string(), trio.lsp_url.clone());
    vars.insert("FNN_SELLER_RPC_URL".to_string(), trio.seller_url.clone());
    let config = Arc::new(AppConfig::from_map(&vars).unwrap());
    let repo: Arc<dyn DropRepository> =
        Arc::new(SqliteDropRepository::connect(&config.database_url).await.unwrap());
    let store = Arc::new(LocalBlobStore::new(&config.local_storage_dir));
    store.ensure_root_dir().await.unwrap();
    let store_dyn: Arc<dyn kagidrop_api::domain::ports::BlobStore> = store;
    let vault: Arc<dyn PreimageVault> = Arc::new(RamPreimageVault::new());
    let flaky_gw: Arc<dyn FiberGateway> = Arc::new(FlakyInvoiceGateway {
        inner: trio.client(udt),
        fail_first_n: AtomicUsize::new(2),
    });
    let coord = Arc::new(DropStateCoordinator::new(
        Arc::clone(&repo),
        Arc::clone(&vault),
        false,
    ));
    let svc = Arc::new(DropService::new_with_coordinator(
        Arc::clone(&config),
        store_dyn,
        Arc::clone(&repo),
        flaky_gw,
        Arc::clone(&vault),
        Arc::clone(&coord),
    ));

    let boot = DemoBootstrapper::new(
        Arc::clone(&config),
        Arc::clone(&repo),
        Arc::clone(&svc),
        Arc::clone(&coord),
    )
    .with_reconcile_interval(Duration::from_secs(1))
    .with_backoff_schedule(vec![20, 40, 80]);

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let handle = boot.spawn(shutdown_rx);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(9);
    loop {
        let drops = svc.list_demo_drops().await.unwrap();
        if drops.len() == 2 {
            assert_eq!(drops[0].file_type, FileType::Png);
            assert_eq!(drops[1].file_type, FileType::Zip);
            assert_eq!(drops[0].salt_b64url.len(), 22);
            assert_eq!(drops[1].salt_b64url.len(), 22);
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "DemoBootstrapper failed to populate 2 slots after transient RPC errors"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let _ = shutdown_tx.send(true);
    tokio::time::timeout(Duration::from_secs(2), handle)
        .await
        .expect("bootstrapper shutdown")
        .expect("bootstrapper join");
}

#[tokio::test]
async fn task3_http_get_demo_drops_and_config_headers_and_interactive_priority() {
    // 1. Router without DropService returns 503 on GET /api/demo-drops and no_store_headers on GET /api/config
    let min_cfg = Arc::new(AppConfig::from_map(&base_env()).unwrap());
    let min_app = build_router(Arc::clone(&min_cfg));
    let cfg_resp = min_app
        .clone()
        .oneshot(Request::builder().uri("/api/config").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(cfg_resp.status(), StatusCode::OK);
    assert_eq!(
        cfg_resp.headers().get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(
        cfg_resp
            .headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );

    let (status_503, _, json_503) = read_http_json(
        min_app
            .oneshot(
                Request::builder()
                    .uri("/api/demo-drops")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status_503, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(json_503["error"]["code"], "SERVICE_UNAVAILABLE");

    // 2. Router with DropService returns {"drops": []} initially, then 2 ordered drops after reconcile_once
    let udt = UdtTypeScript {
        code_hash: format!("0x{}", "00".repeat(32)),
        hash_type: "type".to_string(),
        args: "0x".to_string(),
    };
    let trio = MockFiberTrio::spawn(udt.clone()).await;
    let temp = TempDirGuard::new("story51_task3_http");
    let mut vars = base_env();
    vars.insert("KAGIDROP_ENV".to_string(), "test".to_string());
    vars.insert(
        "DATABASE_URL".to_string(),
        format!("sqlite://{}?mode=rwc", temp.path().join("db.sqlite").display()),
    );
    vars.insert(
        "LOCAL_STORAGE_DIR".to_string(),
        temp.path().join("blobs").display().to_string(),
    );
    vars.insert("FNN_BUYER_RPC_URL".to_string(), trio.buyer_url.clone());
    vars.insert("FNN_LSP_RPC_URL".to_string(), trio.lsp_url.clone());
    vars.insert("FNN_SELLER_RPC_URL".to_string(), trio.seller_url.clone());
    let config = Arc::new(AppConfig::from_map(&vars).unwrap());
    let repo: Arc<dyn DropRepository> =
        Arc::new(SqliteDropRepository::connect(&config.database_url).await.unwrap());
    let store = Arc::new(LocalBlobStore::new(&config.local_storage_dir));
    store.ensure_root_dir().await.unwrap();
    let store_dyn: Arc<dyn kagidrop_api::domain::ports::BlobStore> = store;
    let vault: Arc<dyn PreimageVault> = Arc::new(RamPreimageVault::new());
    let gw: Arc<dyn FiberGateway> = Arc::new(trio.client(udt));
    let coord = Arc::new(DropStateCoordinator::new(
        Arc::clone(&repo),
        Arc::clone(&vault),
        false,
    ));
    let svc = Arc::new(DropService::new_with_coordinator(
        Arc::clone(&config),
        Arc::clone(&store_dyn),
        Arc::clone(&repo),
        gw,
        vault,
        Arc::clone(&coord),
    ));
    let app = build_router_with_drop_service(
        Arc::clone(&config),
        store_dyn,
        Arc::clone(&repo),
        Arc::clone(&svc),
    );

    let (status_empty, headers_empty, json_empty) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri("/api/demo-drops")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(status_empty, StatusCode::OK);
    assert_eq!(
        headers_empty.get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    assert_eq!(
        headers_empty
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert_eq!(json_empty, serde_json::json!({ "drops": [] }));

    let boot = DemoBootstrapper::new(config, repo, Arc::clone(&svc), coord);
    let report = boot.reconcile_once(current_unix_secs()).await.unwrap();
    assert_eq!(report.active_slots, 2);
    assert_eq!(report.replenished_count, 2);

    // Un-throttled polling: 40 rapid GET /api/demo-drops requests never hit 429
    for idx in 0..40 {
        let (status, headers, json) = read_http_json(
            app.clone()
                .oneshot(
                    Request::builder()
                        .uri("/api/demo-drops")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "poll {idx} must return 200");
        assert_eq!(
            headers.get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        assert_eq!(
            headers
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        if idx == 0 {
            let drops = json["drops"].as_array().expect("drops array");
            assert_eq!(drops.len(), 2);
            assert_eq!(drops[0]["file_type"], "png");
            assert_eq!(drops[0]["filename"], "Hero_Sculpt_Studio_HD.png");
            assert_eq!(drops[0]["status"], "Pending");
            assert_eq!(drops[1]["file_type"], "zip");
            assert_eq!(drops[1]["filename"], "bali-brand-kit-v3.zip");
            assert_eq!(drops[1]["status"], "Pending");
            for item in drops {
                let obj = item.as_object().unwrap();
                assert_eq!(obj.len(), 9);
                assert!(obj["drop_id"].as_str().unwrap().starts_with("kd_"));
                assert_eq!(obj["salt_b64url"].as_str().unwrap().len(), 22);
                assert!(obj["plaintext_size_bytes"].as_u64().unwrap() > 0);
                assert!(obj["net_udt_base"].as_str().is_some());
                assert!(obj["fee_base"].as_str().is_some());
                assert!(obj["buyer_total_base"].as_str().is_some());
            }
        }
    }
}

fn build_multipart_upload(boundary: &str, net_udt_base: &str, filename: &str, bytes: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"net_udt_base\"\r\n\r\n{net_udt_base}\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

fn collect_blob_files(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_blob_files(&path, out);
            } else if path.is_file() {
                out.push(path);
            }
        }
    }
}

#[tokio::test]
async fn task5_lifecycle_replenishment_within_10s_and_zero_leak_sm4() {
    ensure_global_tracing_noop();
    let log_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_env_filter(EnvFilter::new("kagidrop_api=debug,info"))
        .with_writer(SharedBufferMakeWriter(Arc::clone(&log_buf)))
        .finish();
    let _trace_guard = tracing::subscriber::set_default(subscriber);
    tracing::callsite::rebuild_interest_cache();

    let udt = UdtTypeScript {
        code_hash: format!("0x{}", "00".repeat(32)),
        hash_type: "type".to_string(),
        args: "0x".to_string(),
    };
    let trio = MockFiberTrio::spawn(udt.clone()).await;
    trio.state.lock().unwrap().set_allow_settle(true);

    let temp = TempDirGuard::new("story51_task5_lifecycle");
    let db_path = temp.path().join("kagidrop.db");
    let db_url = format!("sqlite://{}?mode=rwc", db_path.to_string_lossy().replace('\\', "/"));
    let blobs_dir = temp.path().join("blobs");

    let mut vars = base_env();
    vars.insert("KAGIDROP_ENV".to_string(), "test".to_string());
    vars.insert("DEMO_BOOTSTRAPPER_ENABLED".to_string(), "true".to_string());
    vars.insert("DATABASE_URL".to_string(), db_url.clone());
    vars.insert(
        "LOCAL_STORAGE_DIR".to_string(),
        blobs_dir.to_string_lossy().to_string(),
    );
    vars.insert("FNN_BUYER_RPC_URL".to_string(), trio.buyer_url.clone());
    vars.insert("FNN_LSP_RPC_URL".to_string(), trio.lsp_url.clone());
    vars.insert("FNN_SELLER_RPC_URL".to_string(), trio.seller_url.clone());
    let config = Arc::new(AppConfig::from_map(&vars).unwrap());

    let repo = Arc::new(SqliteDropRepository::connect(&config.database_url).await.unwrap());
    let repo_dyn: Arc<dyn DropRepository> = repo.clone();
    let store = Arc::new(LocalBlobStore::new(&config.local_storage_dir));
    store.ensure_root_dir().await.unwrap();
    let store_dyn: Arc<dyn kagidrop_api::domain::ports::BlobStore> = store;
    let vault: Arc<dyn PreimageVault> = Arc::new(RamPreimageVault::new());
    let gw: Arc<dyn FiberGateway> = Arc::new(trio.client(udt.clone()));
    let registry = Arc::new(DemoDropRegistry::new());
    let coord = Arc::new(
        DropStateCoordinator::new(Arc::clone(&repo_dyn), Arc::clone(&vault), false)
            .with_demo_registry(Arc::clone(&registry)),
    );
    let svc = Arc::new(
        DropService::new_with_coordinator(
            Arc::clone(&config),
            Arc::clone(&store_dyn),
            Arc::clone(&repo_dyn),
            Arc::clone(&gw),
            Arc::clone(&vault),
            Arc::clone(&coord),
        )
        .with_demo_timeout_hold_duration(Duration::from_millis(60)),
    );

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let watcher_handle = SettlementWatcher::new(
        Arc::clone(&config),
        Arc::clone(&repo_dyn),
        Arc::clone(&gw),
        Arc::clone(&vault),
        Arc::clone(&coord),
    )
    .with_poll_interval(Duration::from_millis(50))
    .spawn(shutdown_rx.clone());

    let boot_handle = DemoBootstrapper::new(
        Arc::clone(&config),
        Arc::clone(&repo_dyn),
        Arc::clone(&svc),
        Arc::clone(&coord),
    )
    .with_reconcile_interval(Duration::from_millis(200))
    .with_backoff_schedule(vec![20, 40, 80])
    .spawn(shutdown_rx.clone());

    // Wait for initial 2 slots
    let mut initial_drops = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(9);
    while tokio::time::Instant::now() < deadline {
        let drops = svc.list_demo_drops().await.unwrap();
        if drops.len() == 2 {
            initial_drops = drops;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(initial_drops.len(), 2, "initial 2 demo drops must seed");

    let img1_id = initial_drops[0].drop_id.clone();
    let img1_salt = initial_drops[0].salt_b64url.as_str().to_string();
    let img1_k = vault.get(&img1_id).await.expect("preimage K in RAM");
    let zip1_id = initial_drops[1].drop_id.clone();
    let zip1_salt = initial_drops[1].salt_b64url.as_str().to_string();
    let zip1_k = vault.get(&zip1_id).await.expect("zip1 preimage K in RAM");
    let zip1_k_hex = hex::encode(*zip1_k);

    // Path A: Pending -> Held -> Settled via demo_pay -> immediate prune & <= 10s replenishment
    svc.demo_pay(img1_id.as_str()).await.unwrap();
    let mut img2_id = None;
    let settle_deadline = tokio::time::Instant::now() + Duration::from_secs(9);
    while tokio::time::Instant::now() < settle_deadline {
        let drops = svc.list_demo_drops().await.unwrap();
        if drops.len() == 2
            && drops[0].drop_id != img1_id
            && repo.get_drop(&img1_id).await.unwrap().unwrap().status == DropStatus::Settled
        {
            img2_id = Some(drops[0].drop_id.clone());
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let img2_id = img2_id.expect("Settled HdImage slot must replenish within <= 10s");
    assert_ne!(img2_id, img1_id);
    // Settled drop public metadata never leaks #s
    let settled_meta = serde_json::to_string(&svc.get_public_drop(img1_id.as_str()).await.unwrap()).unwrap();
    assert!(!settled_meta.contains(&img1_salt));

    // Path B: Pending -> Held -> Cancelled via demo_timeout -> immediate prune & <= 10s replenishment
    let timeout_out = svc.demo_timeout(zip1_id.as_str()).await.unwrap();
    assert_eq!(timeout_out.status, "SimulatingTimeout");
    let mut zip2_id = None;
    let cancel_deadline = tokio::time::Instant::now() + Duration::from_secs(9);
    while tokio::time::Instant::now() < cancel_deadline {
        let drops = svc.list_demo_drops().await.unwrap();
        if drops.len() == 2
            && drops[1].drop_id != zip1_id
            && repo.get_drop(&zip1_id).await.unwrap().unwrap().status == DropStatus::Cancelled
        {
            zip2_id = Some(drops[1].drop_id.clone());
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let zip2_id = zip2_id.expect("Cancelled ZipArchive slot must replenish within <= 10s");
    assert_ne!(zip2_id, zip1_id);
    assert!(vault.get(&zip1_id).await.is_none());

    // Path C1: Pending -> Expired via Fiber invoice Expired status
    let img2_rec = repo.get_drop(&img2_id).await.unwrap().unwrap();
    {
        let mut st = trio.state.lock().unwrap();
        if let Some(inv) = st.invoices_by_hash.get_mut(&img2_rec.payment_hash) {
            inv.status = "Expired".to_string();
        }
    }
    let mut img3_id = None;
    let exp_deadline = tokio::time::Instant::now() + Duration::from_secs(9);
    while tokio::time::Instant::now() < exp_deadline {
        let drops = svc.list_demo_drops().await.unwrap();
        if drops.len() == 2
            && drops[0].drop_id != img2_id
            && repo.get_drop(&img2_id).await.unwrap().unwrap().status == DropStatus::Expired
        {
            img3_id = Some(drops[0].drop_id.clone());
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let img3_id = img3_id.expect("Expired HdImage slot must replenish within <= 10s");
    assert!(vault.get(&img2_id).await.is_none());

    // Path C2: Pending -> Expired via real wall-clock expiry_unix <= now (while invoice stays Open)
    sqlx::query("UPDATE drops SET expiry_unix = ? WHERE drop_id = ?")
        .bind(current_unix_secs() - 1)
        .bind(img3_id.as_str())
        .execute(repo.pool())
        .await
        .unwrap();
    let mut img4_id = None;
    let wall_exp_deadline = tokio::time::Instant::now() + Duration::from_secs(9);
    while tokio::time::Instant::now() < wall_exp_deadline {
        let drops = svc.list_demo_drops().await.unwrap();
        if drops.len() == 2
            && drops[0].drop_id != img3_id
            && repo.get_drop(&img3_id).await.unwrap().unwrap().status == DropStatus::Expired
        {
            img4_id = Some(drops[0].drop_id.clone());
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let img4_id = img4_id.expect("Wall-clock expired HdImage slot must replenish within <= 10s");
    assert!(vault.get(&img3_id).await.is_none());

    let _ = shutdown_tx.send(true);
    let _ = tokio::join!(watcher_handle, boot_handle);

    // Path D: TtlSweeper purge prunes demo_registry and DemoBootstrapper replenishes
    let sweeper = TtlSweeper::new(
        Arc::clone(&repo_dyn),
        Arc::clone(&store_dyn),
        config.storage_backend,
        2,
    )
    .with_vault(Arc::clone(&vault))
    .with_fiber_gateway(Arc::clone(&gw))
    .with_state_coordinator(Arc::clone(&coord));
    let purge_report = sweeper.sweep_once(current_unix_secs() + 10).await.unwrap();
    assert!(!purge_report.purged_drop_ids.is_empty());
    assert!(registry.occupied_slots().await.is_empty());

    let boot_sync = DemoBootstrapper::new(
        Arc::clone(&config),
        Arc::clone(&repo_dyn),
        Arc::clone(&svc),
        Arc::clone(&coord),
    );
    let post_ttl_report = boot_sync.reconcile_once(current_unix_secs()).await.unwrap();
    assert_eq!(post_ttl_report.active_slots, 2);
    assert_eq!(post_ttl_report.replenished_count, 2);
    let after_ttl = svc.list_demo_drops().await.unwrap();
    assert_ne!(after_ttl[0].drop_id, img4_id);
    assert_ne!(after_ttl[1].drop_id, zip2_id);

    // SM-4 / NFR-4 Zero-retention scan across SQLite bytes + local blobs + tracing JSON logs
    let db_bytes = std::fs::read(&db_path).expect("read sqlite bytes");
    for tracked in [
        img1_salt.as_bytes(),
        zip1_salt.as_bytes(),
        &URL_SAFE_NO_PAD.decode(&img1_salt).unwrap(),
        &URL_SAFE_NO_PAD.decode(&zip1_salt).unwrap(),
    ] {
        assert!(!contains_subslice(&db_bytes, tracked), "salt leaked into SQLite");
    }
    let mut blob_files = Vec::new();
    collect_blob_files(&blobs_dir, &mut blob_files);
    assert!(!blob_files.is_empty(), "expected local blobs on disk");
    for blob_path in &blob_files {
        let bytes = std::fs::read(blob_path).expect("read local blob");
        assert!(
            !contains_subslice(&bytes, img1_salt.as_bytes())
                && !contains_subslice(&bytes, zip1_salt.as_bytes())
                && !contains_subslice(&bytes, img1_k.as_slice())
                && !contains_subslice(&bytes, zip1_k.as_slice()),
            "secret leaked into local blob {}",
            blob_path.display()
        );
    }
    let _ = img1_k;
    let _ = zip1_k;
    let logs = String::from_utf8_lossy(&log_buf.lock().unwrap()).into_owned();
    assert!(!logs.trim().is_empty(), "tracing capture must be non-empty");
    for secret in [&img1_salt, &zip1_salt, &zip1_k_hex] {
        assert!(!logs.contains(secret), "secret leaked into tracing logs");
    }
}

#[tokio::test]
async fn task5_interactive_post_drop_preempts_demo_bootstrapper_and_preserves_429() {
    let udt = UdtTypeScript {
        code_hash: format!("0x{}", "00".repeat(32)),
        hash_type: "type".to_string(),
        args: "0x".to_string(),
    };
    let trio = MockFiberTrio::spawn(udt.clone()).await;
    let temp = TempDirGuard::new("story51_task5_preempt");
    let mut vars = base_env();
    vars.insert("KAGIDROP_ENV".to_string(), "test".to_string());
    vars.insert(
        "DATABASE_URL".to_string(),
        format!("sqlite://{}?mode=rwc", temp.path().join("db.sqlite").display()),
    );
    vars.insert(
        "LOCAL_STORAGE_DIR".to_string(),
        temp.path().join("blobs").display().to_string(),
    );
    vars.insert("FNN_BUYER_RPC_URL".to_string(), trio.buyer_url.clone());
    vars.insert("FNN_LSP_RPC_URL".to_string(), trio.lsp_url.clone());
    vars.insert("FNN_SELLER_RPC_URL".to_string(), trio.seller_url.clone());
    let config = Arc::new(AppConfig::from_map(&vars).unwrap());
    let repo: Arc<dyn DropRepository> =
        Arc::new(SqliteDropRepository::connect(&config.database_url).await.unwrap());
    let store = Arc::new(LocalBlobStore::new(&config.local_storage_dir));
    store.ensure_root_dir().await.unwrap();
    let store_dyn: Arc<dyn kagidrop_api::domain::ports::BlobStore> = store;
    let vault: Arc<dyn PreimageVault> = Arc::new(RamPreimageVault::new());
    let gw: Arc<dyn FiberGateway> = Arc::new(trio.client(udt));
    let coord = Arc::new(DropStateCoordinator::new(
        Arc::clone(&repo),
        Arc::clone(&vault),
        false,
    ));
    let svc = Arc::new(DropService::new_with_coordinator(
        Arc::clone(&config),
        Arc::clone(&store_dyn),
        Arc::clone(&repo),
        gw,
        vault,
        Arc::clone(&coord),
    ));
    let app = build_router_with_drop_service(
        Arc::clone(&config),
        store_dyn,
        Arc::clone(&repo),
        Arc::clone(&svc),
    );

    // 1. Demo guard held for 80ms -> interactive POST /api/drops waits for yield & succeeds 201
    let demo_guard = svc.acquire_demo_attestation_permit().expect("demo guard");
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(80)).await;
        drop(demo_guard);
    });

    let png = make_sample_png_bytes();
    let boundary = "----Story51Boundary";
    let body = build_multipart_upload(boundary, "15000000", "user.png", &png);
    let req = Request::builder()
        .method("POST")
        .uri("/api/drops")
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap();
    let (status, _, json) = read_http_json(app.clone().oneshot(req).await.unwrap()).await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(json["drop_id"].as_str().unwrap().starts_with("kd_"));

    // 2. Concurrent interactive POST /api/drops while interactive permit held returns immediate 429
    let held = svc.try_acquire_attestation_permit().unwrap();
    let body2 = build_multipart_upload(boundary, "15000000", "user2.png", &png);
    let req2 = Request::builder()
        .method("POST")
        .uri("/api/drops")
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body2))
        .unwrap();
    let (status_429, headers_429, json_429) =
        read_http_json(app.oneshot(req2).await.unwrap()).await;
    assert_eq!(status_429, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        headers_429.get(header::RETRY_AFTER).and_then(|v| v.to_str().ok()),
        Some("5")
    );
    assert_eq!(json_429["error"]["code"], "WORKER_BUSY");
    drop(held);
}

struct ChildKillGuard(Option<Child>);
impl ChildKillGuard {
    fn stop_and_wait(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
impl Drop for ChildKillGuard {
    fn drop(&mut self) {
        self.stop_and_wait();
    }
}

#[tokio::test]
async fn task5_live_binary_startup_recovery_demo_drops_pay_and_10s_replenish_e2e() {
    let udt = UdtTypeScript {
        code_hash: format!("0x{}", "00".repeat(32)),
        hash_type: "type".to_string(),
        args: "0x".to_string(),
    };
    let trio = MockFiberTrio::spawn(udt.clone()).await;
    trio.state.lock().unwrap().set_allow_settle(true);

    let tmp = TempDirGuard::new("story51_live_bin");
    let db_path = tmp.path().join("kagidrop.db");
    let db_url = format!("sqlite://{}?mode=rwc", db_path.to_string_lossy().replace('\\', "/"));
    let blobs_dir = tmp.path().join("blobs");

    // Pre-insert an orphan Pending row so we prove run_startup_recovery completes before HTTP bind
    let orphan_id = DropId::new();
    let pre_repo = SqliteDropRepository::connect(&db_url).await.unwrap();
    let now = current_unix_secs();
    pre_repo
        .insert_drop(&make_drop_record(
            &orphan_id,
            false,
            DropStatus::Pending,
            now - 30,
            now + 3_600,
        ))
        .await
        .unwrap();
    pre_repo.pool().close().await;

    let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let bind_addr = format!("127.0.0.1:{port}");
    let pubkey = hex::encode(test_signing_key().verifying_key().to_bytes());
    let udt_json = serde_json::to_string(&udt).unwrap();

    let stdout_log: PathBuf = tmp.path().join("stdout.log");
    let stderr_log: PathBuf = tmp.path().join("stderr.log");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_kagidrop-api"));
    cmd.env("KAGIDROP_ENV", "test")
        .env("DEMO_BOOTSTRAPPER_ENABLED", "true")
        .env("FIBER_NETWORK_CURRENCY", "Fibt")
        .env("WORKER_ED25519_PRIVKEY", EXAMPLE_WORKER_PRIVKEY_HEX)
        .env("EXPECTED_WORKER_PUBKEY_ED25519", &pubkey)
        .env("STORAGE_BACKEND", "local")
        .env("LOCAL_STORAGE_DIR", blobs_dir.to_string_lossy().as_ref())
        .env("DATABASE_URL", &db_url)
        .env("BIND_ADDR", &bind_addr)
        .env("FNN_BUYER_RPC_URL", &trio.buyer_url)
        .env("FNN_LSP_RPC_URL", &trio.lsp_url)
        .env("FNN_SELLER_RPC_URL", &trio.seller_url)
        .env("UDT_TYPE_SCRIPT_JSON", &udt_json)
        .env("RUST_LOG", "kagidrop_api=debug,info")
        .stdout(Stdio::from(std::fs::File::create(&stdout_log).unwrap()))
        .stderr(Stdio::from(std::fs::File::create(&stderr_log).unwrap()));

    let mut guard = ChildKillGuard(Some(cmd.spawn().expect("spawn kagidrop-api")));
    let base_url = format!("http://{bind_addr}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    let ready_deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    loop {
        if let Ok(resp) = http.get(format!("{base_url}/api/config")).send().await
            && resp.status() == StatusCode::OK
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < ready_deadline,
            "kagidrop-api failed readiness"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    // Confirm pre-bind startup recovery marked orphan_id Expired before bind
    let orphan_resp = http
        .get(format!("{base_url}/api/drops/{orphan_id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(orphan_resp.status(), StatusCode::OK);
    let orphan_json: Value = orphan_resp.json().await.unwrap();
    assert_eq!(orphan_json["status"], "Expired");

    // Wait <= 10s for DemoBootstrapper to expose 2 pre-seeded drops via GET /api/demo-drops
    let mut initial_drops: Vec<Value> = Vec::new();
    let seed_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < seed_deadline {
        let resp = http
            .get(format!("{base_url}/api/demo-drops"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers().get("cache-control").and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        assert_eq!(
            resp.headers()
                .get("x-content-type-options")
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        let body: Value = resp.json().await.unwrap();
        let arr = body["drops"].as_array().unwrap().clone();
        if arr.len() == 2 {
            initial_drops = arr;
            break;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    assert_eq!(initial_drops.len(), 2, "live binary must expose 2 demo drops <= 10s");
    assert_eq!(initial_drops[0]["file_type"], "png");
    assert_eq!(initial_drops[1]["file_type"], "zip");

    let slot0_id = initial_drops[0]["drop_id"].as_str().unwrap().to_string();
    let slot0_salt = initial_drops[0]["salt_b64url"].as_str().unwrap().to_string();

    // Verify GET /api/drops/{slot0_id}/events initial SSE frame omits #s and preimage_hex
    let mut sse_resp = http
        .get(format!("{base_url}/api/drops/{slot0_id}/events"))
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let mut sse_buf = String::new();
    let initial_frame = next_sse_frame(&mut sse_resp, &mut sse_buf, Duration::from_secs(2))
        .await
        .expect("initial SSE frame");
    assert_eq!(initial_frame.event, "status");
    assert!(!initial_frame.data.contains(&slot0_salt));
    let frame_json: Value = serde_json::from_str(&initial_frame.data).unwrap();
    assert_eq!(frame_json["status"], "Pending");
    assert!(frame_json["preimage_hex"].is_null());
    drop(sse_resp);

    // Pay slot 0 via demo-pay -> settles and replenishes fresh replacement drop_id <= 10s
    let pay_resp = http
        .post(format!("{base_url}/api/drops/{slot0_id}/demo-pay"))
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(pay_resp.status(), StatusCode::ACCEPTED);

    let mut replaced_id: Option<String> = None;
    let replenish_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < replenish_deadline {
        let drop_res = http
            .get(format!("{base_url}/api/drops/{slot0_id}"))
            .send()
            .await
            .unwrap();
        let drop_json: Value = drop_res.json().await.unwrap();
        let demo_res = http
            .get(format!("{base_url}/api/demo-drops"))
            .send()
            .await
            .unwrap();
        let demo_json: Value = demo_res.json().await.unwrap();
        let arr = demo_json["drops"].as_array().unwrap();
        if drop_json["status"] == "Settled"
            && arr.len() == 2
            && arr[0]["drop_id"].as_str() != Some(slot0_id.as_str())
        {
            replaced_id = Some(arr[0]["drop_id"].as_str().unwrap().to_string());
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        replaced_id.is_some(),
        "live binary must settle slot 0 and replenish a fresh demo drop <= 10s"
    );

    guard.stop_and_wait();

    let db_bytes = std::fs::read(&db_path).expect("read live binary sqlite");
    assert!(!contains_subslice(&db_bytes, slot0_salt.as_bytes()));
    let mut live_blobs = Vec::new();
    collect_blob_files(&blobs_dir, &mut live_blobs);
    assert!(!live_blobs.is_empty());
    for blob_path in &live_blobs {
        let bytes = std::fs::read(blob_path).expect("read live blob");
        assert!(!contains_subslice(&bytes, slot0_salt.as_bytes()));
    }

    let combined_logs = format!(
        "{}\n{}",
        std::fs::read_to_string(&stdout_log).unwrap_or_default(),
        std::fs::read_to_string(&stderr_log).unwrap_or_default()
    );
    assert!(!combined_logs.trim().is_empty());
    assert!(!combined_logs.contains(&slot0_salt));
}

#[tokio::test]
async fn patch_list_demo_drops_at_prunes_stale_entries_notifies_and_replenishes() {
    let udt = UdtTypeScript {
        code_hash: format!("0x{}", "00".repeat(32)),
        hash_type: "type".to_string(),
        args: "0x".to_string(),
    };
    let trio = MockFiberTrio::spawn(udt.clone()).await;
    let temp = TempDirGuard::new("story51_patch_stale_prune");
    let mut vars = base_env();
    vars.insert("KAGIDROP_ENV".to_string(), "test".to_string());
    vars.insert(
        "DATABASE_URL".to_string(),
        format!("sqlite://{}?mode=rwc", temp.path().join("db.sqlite").display()),
    );
    vars.insert(
        "LOCAL_STORAGE_DIR".to_string(),
        temp.path().join("blobs").display().to_string(),
    );
    vars.insert("BLOB_TTL_SECS".to_string(), "600".to_string());
    vars.insert("SETTLE_SAFETY_MARGIN_SECS".to_string(), "300".to_string());
    vars.insert("ENABLE_HOLD_INVOICE_REISSUE".to_string(), "true".to_string());
    vars.insert("FNN_BUYER_RPC_URL".to_string(), trio.buyer_url.clone());
    vars.insert("FNN_LSP_RPC_URL".to_string(), trio.lsp_url.clone());
    vars.insert("FNN_SELLER_RPC_URL".to_string(), trio.seller_url.clone());
    let config = Arc::new(AppConfig::from_map(&vars).unwrap());

    let repo = Arc::new(SqliteDropRepository::connect(&config.database_url).await.unwrap());
    let repo_dyn: Arc<dyn DropRepository> = repo.clone();
    let store = Arc::new(LocalBlobStore::new(&config.local_storage_dir));
    store.ensure_root_dir().await.unwrap();
    let store_dyn: Arc<dyn kagidrop_api::domain::ports::BlobStore> = store;
    let vault: Arc<dyn PreimageVault> = Arc::new(RamPreimageVault::new());
    let gw: Arc<dyn FiberGateway> = Arc::new(trio.client(udt));
    let coord = Arc::new(DropStateCoordinator::new(
        Arc::clone(&repo_dyn),
        Arc::clone(&vault),
        config.can_reissue_enabled,
    ));
    let svc = Arc::new(DropService::new_with_coordinator(
        Arc::clone(&config),
        Arc::clone(&store_dyn),
        Arc::clone(&repo_dyn),
        Arc::clone(&gw),
        Arc::clone(&vault),
        Arc::clone(&coord),
    ));
    let app = build_router_with_drop_service(
        Arc::clone(&config),
        store_dyn,
        Arc::clone(&repo_dyn),
        Arc::clone(&svc),
    );
    let boot = DemoBootstrapper::new(
        Arc::clone(&config),
        Arc::clone(&repo_dyn),
        Arc::clone(&svc),
        Arc::clone(&coord),
    );

    let now = current_unix_secs();

    // Helper assertion verifying list_demo_drops_at + GET /api/demo-drops prune & fire transition_notifier
    async fn assert_pruned_and_notified(
        svc: &DropService,
        coord: &DropStateCoordinator,
        app: &axum::Router,
        now: i64,
        expected_remaining: usize,
    ) {
        let notified = coord.transition_notifier().notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let listed = svc.list_demo_drops_at(now).await.unwrap();
        assert_eq!(listed.len(), expected_remaining);
        tokio::time::timeout(Duration::from_millis(100), notified)
            .await
            .expect("list_demo_drops_at pruning must fire notify_lifecycle_changed");
        if expected_remaining == 0 {
            assert!(svc.demo_registry().occupied_slots().await.is_empty());
        }
        let (status, _, json) = read_http_json(
            app.clone()
                .oneshot(
                    Request::builder()
                        .uri("/api/demo-drops")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json["drops"].as_array().unwrap().len(), expected_remaining);
    }

    // (a) entry.expires_at elapsed & (b) settle_safety_margin_secs window elapsed (now < record.expiry_unix < now + 300)
    let id_a = DropId::new();
    let id_b = DropId::new();
    repo.insert_drop(&make_drop_record(&id_a, true, DropStatus::Pending, now - 10, now + 3_600))
        .await
        .unwrap();
    repo.insert_drop(&make_drop_record(&id_b, true, DropStatus::Pending, now - 10, now + 200))
        .await
        .unwrap();
    svc.demo_registry()
        .upsert_slot(make_demo_entry(DemoSlot::HdImage, id_a, "k9P2mV8xQ4rT7nB1wZ5cAA", now - 1, now - 10))
        .await;
    svc.demo_registry()
        .upsert_slot(make_demo_entry(DemoSlot::ZipArchive, id_b, "m8Q3nW9yR5sU8pC2xA6dAQ", now + 200, now - 10))
        .await;
    assert_pruned_and_notified(&svc, &coord, &app, now, 0).await;

    // (c) blob_ttl_secs elapsed & (d) missing SQLite row
    let id_c = DropId::new();
    let id_d = DropId::new();
    repo.insert_drop(&make_drop_record(&id_c, true, DropStatus::Pending, now - 600, now + 3_600))
        .await
        .unwrap();
    svc.demo_registry()
        .upsert_slot(make_demo_entry(DemoSlot::HdImage, id_c, "k9P2mV8xQ4rT7nB1wZ5cAA", now + 3_600, now - 600))
        .await;
    svc.demo_registry()
        .upsert_slot(make_demo_entry(DemoSlot::ZipArchive, id_d, "m8Q3nW9yR5sU8pC2xA6dAQ", now + 3_600, now - 10))
        .await;
    assert_pruned_and_notified(&svc, &coord, &app, now, 0).await;

    // (e) !record.is_demo & (f) out-of-band Held SQLite status
    let id_e = DropId::new();
    let id_f = DropId::new();
    repo.insert_drop(&make_drop_record(&id_e, false, DropStatus::Pending, now - 10, now + 3_600))
        .await
        .unwrap();
    repo.insert_drop(&make_drop_record(&id_f, true, DropStatus::Held, now - 10, now + 3_600))
        .await
        .unwrap();
    svc.demo_registry()
        .upsert_slot(make_demo_entry(DemoSlot::HdImage, id_e, "k9P2mV8xQ4rT7nB1wZ5cAA", now + 3_600, now - 10))
        .await;
    svc.demo_registry()
        .upsert_slot(make_demo_entry(DemoSlot::ZipArchive, id_f, "m8Q3nW9yR5sU8pC2xA6dAQ", now + 3_600, now - 10))
        .await;
    assert_pruned_and_notified(&svc, &coord, &app, now, 0).await;

    // DemoBootstrapper replenishes both slots cleanly afterward
    let report = boot.reconcile_once(now).await.unwrap();
    assert_eq!(report.active_slots, 2);
    assert_eq!(report.replenished_count, 2);

    // Even with can_reissue_enabled = true, transitioning a demo-registered drop to Expired clears preimage_vault
    let active = svc.list_demo_drops().await.unwrap();
    let demo_id = active[0].drop_id.clone();
    assert!(vault.get(&demo_id).await.is_some());
    assert!(
        coord
            .commit_transition(StateTransitionRequest {
                drop_id: demo_id.clone(),
                expected_from: vec![DropStatus::Pending],
                new_status: DropStatus::Expired,
                settled_preimage_hex: None,
                counter_delta: CounterDelta::None,
                updated_at: current_unix_secs(),
            })
            .await
            .unwrap()
    );
    assert!(vault.get(&demo_id).await.is_none());
    assert_eq!(svc.demo_registry().occupied_slots().await, vec![DemoSlot::ZipArchive]);
}

#[tokio::test]
async fn patch_demo_bootstrapper_contention_partial_cap_shutdown_and_spawn_retry() {
    let udt = UdtTypeScript {
        code_hash: format!("0x{}", "00".repeat(32)),
        hash_type: "type".to_string(),
        args: "0x".to_string(),
    };
    let trio = MockFiberTrio::spawn(udt.clone()).await;

    // Helper setup closure-free via inline setup for primary contention/shutdown/retry tests
    let temp = TempDirGuard::new("story51_patch_contention");
    let mut vars = base_env();
    vars.insert("KAGIDROP_ENV".to_string(), "test".to_string());
    vars.insert("DEMO_BOOTSTRAPPER_ENABLED".to_string(), "true".to_string());
    vars.insert(
        "DATABASE_URL".to_string(),
        format!("sqlite://{}?mode=rwc", temp.path().join("db.sqlite").display()),
    );
    vars.insert(
        "LOCAL_STORAGE_DIR".to_string(),
        temp.path().join("blobs").display().to_string(),
    );
    vars.insert("FNN_BUYER_RPC_URL".to_string(), trio.buyer_url.clone());
    vars.insert("FNN_LSP_RPC_URL".to_string(), trio.lsp_url.clone());
    vars.insert("FNN_SELLER_RPC_URL".to_string(), trio.seller_url.clone());
    let config = Arc::new(AppConfig::from_map(&vars).unwrap());
    let repo: Arc<dyn DropRepository> =
        Arc::new(SqliteDropRepository::connect(&config.database_url).await.unwrap());
    let store = Arc::new(LocalBlobStore::new(&config.local_storage_dir));
    store.ensure_root_dir().await.unwrap();
    let store_dyn: Arc<dyn kagidrop_api::domain::ports::BlobStore> = store;
    let vault: Arc<dyn PreimageVault> = Arc::new(RamPreimageVault::new());
    let gw: Arc<dyn FiberGateway> = Arc::new(trio.client(udt.clone()));
    let coord = Arc::new(DropStateCoordinator::new(
        Arc::clone(&repo),
        Arc::clone(&vault),
        false,
    ));
    let svc = Arc::new(DropService::new_with_coordinator(
        Arc::clone(&config),
        Arc::clone(&store_dyn),
        Arc::clone(&repo),
        Arc::clone(&gw),
        Arc::clone(&vault),
        Arc::clone(&coord),
    ));

    // 1. Exhausted backoff under persistent interactive semaphore contention skips via continue cleanly
    let held_permit = svc.try_acquire_attestation_permit().unwrap();
    let boot_exhaust = DemoBootstrapper::new(
        Arc::clone(&config),
        Arc::clone(&repo),
        Arc::clone(&svc),
        Arc::clone(&coord),
    )
    .with_backoff_schedule(vec![10, 10]);
    let exhaust_report = boot_exhaust.reconcile_once(current_unix_secs()).await.unwrap();
    assert_eq!(exhaust_report.active_slots, 0);
    assert_eq!(exhaust_report.replenished_count, 0);
    assert!(exhaust_report.yielded_or_contended);

    // 2. Shutdown watch aborts long per-slot contention backoff immediately
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let boot_shutdown = DemoBootstrapper::new(
        Arc::clone(&config),
        Arc::clone(&repo),
        Arc::clone(&svc),
        Arc::clone(&coord),
    )
    .with_backoff_schedule(vec![5_000, 5_000]);
    let tx_clone = shutdown_tx.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        let _ = tx_clone.send(true);
    });
    let start = tokio::time::Instant::now();
    let shutdown_report = boot_shutdown
        .reconcile_once_with_shutdown(current_unix_secs(), Some(&mut shutdown_rx))
        .await
        .unwrap();
    assert!(start.elapsed() < Duration::from_millis(500));
    assert_eq!(shutdown_report.replenished_count, 0);
    assert!(shutdown_report.yielded_or_contended);
    drop(held_permit);

    // 3. Brief interactive contention recovers cleanly on backoff
    let brief_permit = svc.try_acquire_attestation_permit().unwrap();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(40)).await;
        drop(brief_permit);
    });
    let boot_recover = DemoBootstrapper::new(
        Arc::clone(&config),
        Arc::clone(&repo),
        Arc::clone(&svc),
        Arc::clone(&coord),
    )
    .with_backoff_schedule(vec![15, 30, 60, 120]);
    let recover_report = boot_recover.reconcile_once(current_unix_secs()).await.unwrap();
    assert!(recover_report.yielded_or_contended);
    assert_eq!(recover_report.replenished_count, 2);
    assert_eq!(recover_report.active_slots, 2);

    // 4. MAX_UPLOAD_BYTES between ZipArchive and HdImage still seeds ZipArchive cleanly
    let zip_len = zip_archive_fixture_bytes().len();
    let hd_len = hd_image_fixture_bytes().len();
    assert!(zip_len < hd_len);
    let cap = zip_len + 256;
    assert!(cap < hd_len);
    let temp_mid = TempDirGuard::new("story51_patch_midcap");
    let mut mid_vars = vars.clone();
    mid_vars.insert(
        "DATABASE_URL".to_string(),
        format!("sqlite://{}?mode=rwc", temp_mid.path().join("db.sqlite").display()),
    );
    mid_vars.insert(
        "LOCAL_STORAGE_DIR".to_string(),
        temp_mid.path().join("blobs").display().to_string(),
    );
    mid_vars.insert("MAX_UPLOAD_BYTES".to_string(), cap.to_string());
    let mid_cfg = Arc::new(AppConfig::from_map(&mid_vars).unwrap());
    let mid_repo: Arc<dyn DropRepository> =
        Arc::new(SqliteDropRepository::connect(&mid_cfg.database_url).await.unwrap());
    let mid_store = Arc::new(LocalBlobStore::new(&mid_cfg.local_storage_dir));
    mid_store.ensure_root_dir().await.unwrap();
    let mid_store_dyn: Arc<dyn kagidrop_api::domain::ports::BlobStore> = mid_store;
    let mid_vault: Arc<dyn PreimageVault> = Arc::new(RamPreimageVault::new());
    let mid_coord = Arc::new(DropStateCoordinator::new(
        Arc::clone(&mid_repo),
        Arc::clone(&mid_vault),
        false,
    ));
    let mid_svc = Arc::new(DropService::new_with_coordinator(
        Arc::clone(&mid_cfg),
        mid_store_dyn,
        Arc::clone(&mid_repo),
        Arc::clone(&gw),
        mid_vault,
        Arc::clone(&mid_coord),
    ));
    let mid_boot = DemoBootstrapper::new(mid_cfg, mid_repo, Arc::clone(&mid_svc), mid_coord);
    let mid_report = mid_boot.reconcile_once(current_unix_secs()).await.unwrap();
    assert_eq!(mid_report.active_slots, 1);
    assert_eq!(mid_report.replenished_count, 1);
    let mid_drops = mid_svc.list_demo_drops().await.unwrap();
    assert_eq!(mid_drops.len(), 1);
    assert_eq!(mid_drops[0].file_type, FileType::Zip);

    // 5. spawn() retries when active_slots < 2 (first HdImage RPC fails while ZipArchive succeeds -> Ok(active_slots: 1) -> retries to 2)
    struct FailFirstGateway {
        inner: FnnRpcClient,
        fail_first_n: AtomicUsize,
    }
    #[async_trait::async_trait]
    impl FiberGateway for FailFirstGateway {
        async fn seller_new_hold_invoice(&self, params: HoldInvoiceParams) -> Result<HoldInvoiceCreated, DomainError> {
            if try_decrement_nonzero(&self.fail_first_n) {
                return Err(DomainError::UpstreamRpc("transient slot 0 fail".to_string()));
            }
            self.inner.seller_new_hold_invoice(params).await
        }
        async fn seller_get_invoice(&self, payment_hash_hex: &str) -> Result<InvoiceState, DomainError> {
            self.inner.seller_get_invoice(payment_hash_hex).await
        }
        async fn seller_settle_invoice(&self, payment_hash_hex: &str, preimage: &Zeroizing<[u8; 32]>) -> Result<(), DomainError> {
            self.inner.seller_settle_invoice(payment_hash_hex, preimage).await
        }
        async fn seller_cancel_invoice(&self, payment_hash_hex: &str) -> Result<(), DomainError> {
            self.inner.seller_cancel_invoice(payment_hash_hex).await
        }
        async fn buyer_send_payment(&self, invoice: &str, max_fee_amount: u64, max_fee_rate: u64) -> Result<PaymentResult, DomainError> {
            self.inner.buyer_send_payment(invoice, max_fee_amount, max_fee_rate).await
        }
        async fn buyer_get_payment(&self, payment_hash_hex: &str) -> Result<PaymentResult, DomainError> {
            self.inner.buyer_get_payment(payment_hash_hex).await
        }
        async fn node_health(&self) -> Vec<NodeHealth> {
            self.inner.node_health().await
        }
        async fn execute_reverse_rebalance(&self, amount_udt_base: u64) -> Result<(), DomainError> {
            self.inner.execute_reverse_rebalance(amount_udt_base).await
        }
    }

    let temp_retry = TempDirGuard::new("story51_patch_spawn_retry");
    let mut retry_vars = vars;
    retry_vars.insert(
        "DATABASE_URL".to_string(),
        format!("sqlite://{}?mode=rwc", temp_retry.path().join("db.sqlite").display()),
    );
    retry_vars.insert(
        "LOCAL_STORAGE_DIR".to_string(),
        temp_retry.path().join("blobs").display().to_string(),
    );
    let retry_cfg = Arc::new(AppConfig::from_map(&retry_vars).unwrap());
    let retry_repo: Arc<dyn DropRepository> =
        Arc::new(SqliteDropRepository::connect(&retry_cfg.database_url).await.unwrap());
    let retry_store = Arc::new(LocalBlobStore::new(&retry_cfg.local_storage_dir));
    retry_store.ensure_root_dir().await.unwrap();
    let retry_store_dyn: Arc<dyn kagidrop_api::domain::ports::BlobStore> = retry_store;
    let retry_vault: Arc<dyn PreimageVault> = Arc::new(RamPreimageVault::new());
    let retry_gw: Arc<dyn FiberGateway> = Arc::new(FailFirstGateway {
        inner: trio.client(udt),
        fail_first_n: AtomicUsize::new(1),
    });
    let retry_coord = Arc::new(DropStateCoordinator::new(
        Arc::clone(&retry_repo),
        Arc::clone(&retry_vault),
        false,
    ));
    let retry_svc = Arc::new(DropService::new_with_coordinator(
        Arc::clone(&retry_cfg),
        retry_store_dyn,
        Arc::clone(&retry_repo),
        retry_gw,
        retry_vault,
        Arc::clone(&retry_coord),
    ));
    let retry_boot = DemoBootstrapper::new(
        retry_cfg,
        retry_repo,
        Arc::clone(&retry_svc),
        retry_coord,
    )
    .with_reconcile_interval(Duration::from_secs(60))
    .with_backoff_schedule(vec![20, 40]);

    let (retry_tx, retry_rx) = watch::channel(false);
    let retry_handle = retry_boot.spawn(retry_rx);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if retry_svc.list_demo_drops().await.unwrap().len() == 2 {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "spawn must retry active_slots < 2 via backoff");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let _ = retry_tx.send(true);
    tokio::time::timeout(Duration::from_secs(2), retry_handle)
        .await
        .expect("retry spawn shutdown")
        .expect("retry spawn join");
}

#[tokio::test]
async fn patch_interactive_yield_timeout_returns_worker_busy_and_demo_rpc_timeout_releases() {
    let udt = UdtTypeScript {
        code_hash: format!("0x{}", "00".repeat(32)),
        hash_type: "type".to_string(),
        args: "0x".to_string(),
    };
    let trio = MockFiberTrio::spawn(udt.clone()).await;

    struct HangingInvoiceGateway {
        inner: FnnRpcClient,
    }
    #[async_trait::async_trait]
    impl FiberGateway for HangingInvoiceGateway {
        async fn seller_new_hold_invoice(&self, _params: HoldInvoiceParams) -> Result<HoldInvoiceCreated, DomainError> {
            tokio::time::sleep(Duration::from_secs(10)).await;
            unreachable!("demo timeout must cancel before 10s")
        }
        async fn seller_get_invoice(&self, payment_hash_hex: &str) -> Result<InvoiceState, DomainError> {
            self.inner.seller_get_invoice(payment_hash_hex).await
        }
        async fn seller_settle_invoice(&self, payment_hash_hex: &str, preimage: &Zeroizing<[u8; 32]>) -> Result<(), DomainError> {
            self.inner.seller_settle_invoice(payment_hash_hex, preimage).await
        }
        async fn seller_cancel_invoice(&self, payment_hash_hex: &str) -> Result<(), DomainError> {
            self.inner.seller_cancel_invoice(payment_hash_hex).await
        }
        async fn buyer_send_payment(&self, invoice: &str, max_fee_amount: u64, max_fee_rate: u64) -> Result<PaymentResult, DomainError> {
            self.inner.buyer_send_payment(invoice, max_fee_amount, max_fee_rate).await
        }
        async fn buyer_get_payment(&self, payment_hash_hex: &str) -> Result<PaymentResult, DomainError> {
            self.inner.buyer_get_payment(payment_hash_hex).await
        }
        async fn node_health(&self) -> Vec<NodeHealth> {
            self.inner.node_health().await
        }
        async fn execute_reverse_rebalance(&self, amount_udt_base: u64) -> Result<(), DomainError> {
            self.inner.execute_reverse_rebalance(amount_udt_base).await
        }
    }

    let temp = TempDirGuard::new("story51_patch_timeout");
    let mut vars = base_env();
    vars.insert("KAGIDROP_ENV".to_string(), "test".to_string());
    vars.insert(
        "DATABASE_URL".to_string(),
        format!("sqlite://{}?mode=rwc", temp.path().join("db.sqlite").display()),
    );
    vars.insert(
        "LOCAL_STORAGE_DIR".to_string(),
        temp.path().join("blobs").display().to_string(),
    );
    vars.insert("FNN_BUYER_RPC_URL".to_string(), trio.buyer_url.clone());
    vars.insert("FNN_LSP_RPC_URL".to_string(), trio.lsp_url.clone());
    vars.insert("FNN_SELLER_RPC_URL".to_string(), trio.seller_url.clone());
    let config = Arc::new(AppConfig::from_map(&vars).unwrap());
    let repo: Arc<dyn DropRepository> =
        Arc::new(SqliteDropRepository::connect(&config.database_url).await.unwrap());
    let store = Arc::new(LocalBlobStore::new(&config.local_storage_dir));
    store.ensure_root_dir().await.unwrap();
    let store_dyn: Arc<dyn kagidrop_api::domain::ports::BlobStore> = store;
    let vault: Arc<dyn PreimageVault> = Arc::new(RamPreimageVault::new());
    let gw: Arc<dyn FiberGateway> = Arc::new(HangingInvoiceGateway {
        inner: trio.client(udt),
    });
    let svc = Arc::new(DropService::new(config, store_dyn, repo, gw, vault));

    // 1. DemoPermitGuard held past max_demo_yield returns DomainError::WorkerBusy { retry_after_secs: 5 }
    let demo_guard = svc.acquire_demo_attestation_permit().expect("demo guard");
    let err = svc
        .acquire_interactive_attestation_permit(Duration::from_millis(50))
        .await
        .unwrap_err();
    assert!(matches!(err, DomainError::WorkerBusy { retry_after_secs: 5 }));
    drop(demo_guard);

    // 2. Hung demo seller_new_hold_invoice aborts at DEMO_NEW_INVOICE_TIMEOUT (3s < 5s) and wakes interactive caller
    let demo_guard2 = svc.acquire_demo_attestation_permit().expect("demo guard 2");
    let svc_demo = Arc::clone(&svc);
    let demo_task = tokio::spawn(async move {
        svc_demo
            .create_demo_drop_with_guard(
                demo_guard2,
                CreateDropInput {
                    filename: "bali-brand-kit-v3.zip".to_string(),
                    plaintext_buf: Zeroizing::new(zip_archive_fixture_bytes().to_vec()),
                    net_udt_base: 45_000_000,
                    is_demo: true,
                },
            )
            .await
    });

    tokio::time::sleep(Duration::from_millis(50)).await;
    let wait_start = tokio::time::Instant::now();
    let (interactive_guard, interactive_permit) = svc
        .acquire_interactive_attestation_permit(DEFAULT_INTERACTIVE_DEMO_YIELD)
        .await
        .expect("interactive caller must acquire within 5s after 3s demo RPC timeout");
    assert!(wait_start.elapsed() < DEFAULT_INTERACTIVE_DEMO_YIELD);
    drop(interactive_permit);
    drop(interactive_guard);

    let demo_err = demo_task.await.unwrap().unwrap_err();
    assert!(
        matches!(demo_err, DomainError::UpstreamRpc(ref msg) if msg.contains("timed out")),
        "unexpected demo error: {demo_err:?}"
    );
}
