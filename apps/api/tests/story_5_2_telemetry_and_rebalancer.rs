mod common;

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::{Notify, RwLock, watch};
use tower::ServiceExt;
use tracing_subscriber::EnvFilter;
use zeroize::Zeroizing;

use common::{
    INITIAL_DIRECTIONAL_UDT_BASE, MockFiberTrio, MockNodeInfoMode, MockReverseRebalanceMode,
    SharedBufferMakeWriter, TempDirGuard, TrioRole, ensure_global_tracing_noop, expected_fee_base,
    make_sample_png_bytes, read_http_json, test_signing_key,
};
use kagidrop_api::adapters::fnn_rpc::FnnRpcClient;
use kagidrop_api::adapters::http::{
    DEFAULT_MAX_CONCURRENT_TELEMETRY_REQUESTS, RouterDeps, TELEMETRY_RATE_LIMIT_BURST, build_router,
    build_router_with_deps, build_router_with_drop_service, build_router_with_services,
};
use kagidrop_api::adapters::local_store::LocalBlobStore;
use kagidrop_api::adapters::ram_vault::RamPreimageVault;
use kagidrop_api::adapters::sqlite::SqliteDropRepository;
use kagidrop_api::application::config::{AppConfig, EXAMPLE_WORKER_PRIVKEY_HEX};
use kagidrop_api::application::demo_registry::DemoDropRegistry;
use kagidrop_api::application::drop_service::{CreateDropInput, DropService};
use kagidrop_api::application::state_coordinator::{DropStateCoordinator, current_unix_secs};
use kagidrop_api::application::telemetry_service::TelemetryService;
use kagidrop_api::domain::error::DomainError;
use kagidrop_api::domain::models::{
    DropStatus, HoldInvoiceCreated, HoldInvoiceParams, InvoiceState, NodeHealth, PaymentResult,
    RebalancerMode, UdtTypeScript,
};
use kagidrop_api::domain::ports::{BlobStore, DropRepository, FiberGateway, PreimageVault};
use kagidrop_api::workers::auto_rebalancer::AutoRebalancer;
use kagidrop_api::workers::join_workers_with_timeout;
use kagidrop_api::workers::settlement_watcher::SettlementWatcher;

fn default_udt() -> UdtTypeScript {
    UdtTypeScript {
        code_hash: format!("0x{}", "00".repeat(32)),
        hash_type: "type".to_string(),
        args: "0x".to_string(),
    }
}

fn base_env(
    temp_dir: &std::path::Path,
    trio: &MockFiberTrio,
    rebalancer_mode: &str,
) -> HashMap<String, String> {
    let key = test_signing_key();
    let pubkey = hex::encode(key.verifying_key().to_bytes());
    let db_path = temp_dir.join("kagidrop.db");
    let db_url = format!(
        "sqlite://{}?mode=rwc",
        db_path.to_string_lossy().replace('\\', "/")
    );
    HashMap::from([
        ("KAGIDROP_ENV".to_string(), "test".to_string()),
        ("DEMO_BOOTSTRAPPER_ENABLED".to_string(), "false".to_string()),
        ("FIBER_NETWORK_CURRENCY".to_string(), "Fibt".to_string()),
        (
            "WORKER_ED25519_PRIVKEY".to_string(),
            EXAMPLE_WORKER_PRIVKEY_HEX.to_string(),
        ),
        ("EXPECTED_WORKER_PUBKEY_ED25519".to_string(), pubkey),
        ("STORAGE_BACKEND".to_string(), "local".to_string()),
        (
            "LOCAL_STORAGE_DIR".to_string(),
            temp_dir.join("blobs").to_string_lossy().to_string(),
        ),
        ("DATABASE_URL".to_string(), db_url),
        ("FNN_BUYER_RPC_URL".to_string(), trio.buyer_url.clone()),
        ("FNN_LSP_RPC_URL".to_string(), trio.lsp_url.clone()),
        ("FNN_SELLER_RPC_URL".to_string(), trio.seller_url.clone()),
        (
            "UDT_TYPE_SCRIPT_JSON".to_string(),
            serde_json::to_string(&default_udt()).unwrap(),
        ),
        ("REBALANCER_MODE".to_string(), rebalancer_mode.to_string()),
        ("RATE_LIMIT_DROPS_PER_MIN".to_string(), "300".to_string()),
        ("RATE_LIMIT_DROPS_BURST".to_string(), "100".to_string()),
        ("RATE_LIMIT_DEMO_PAY_PER_MIN".to_string(), "300".to_string()),
        ("RATE_LIMIT_DEMO_PAY_BURST".to_string(), "100".to_string()),
    ])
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
async fn p0_014_15_consecutive_demo_drops_with_auto_rebalancer_and_kpi_isolation() {
    let udt = default_udt();
    // Negative control: without AutoRebalancer (REBALANCER_MODE=manual), drop #11 exhausts Buyer liquidity (502)
    let trio_neg = MockFiberTrio::spawn(udt.clone()).await;
    trio_neg.state.lock().unwrap().set_allow_settle(true);
    let temp_neg = TempDirGuard::new("story52_p0_014_neg");
    let config_neg = Arc::new(AppConfig::from_map(&base_env(temp_neg.path(), &trio_neg, "manual")).unwrap());
    let repo_neg: Arc<dyn DropRepository> =
        Arc::new(SqliteDropRepository::connect(&config_neg.database_url).await.unwrap());
    let local_neg = Arc::new(LocalBlobStore::new(&config_neg.local_storage_dir));
    local_neg.ensure_root_dir().await.unwrap();
    let store_neg: Arc<dyn BlobStore> = local_neg;
    let vault_neg: Arc<dyn PreimageVault> = Arc::new(RamPreimageVault::new());
    let gw_neg: Arc<dyn FiberGateway> = Arc::new(trio_neg.client(udt.clone()));
    let coord_neg = Arc::new(DropStateCoordinator::new(
        Arc::clone(&repo_neg),
        Arc::clone(&vault_neg),
        false,
    ));
    let ds_neg = Arc::new(DropService::new_with_coordinator(
        Arc::clone(&config_neg),
        Arc::clone(&store_neg),
        Arc::clone(&repo_neg),
        Arc::clone(&gw_neg),
        Arc::clone(&vault_neg),
        Arc::clone(&coord_neg),
    ));
    let (neg_tx, neg_rx) = watch::channel(false);
    let neg_watcher = SettlementWatcher::new(
        Arc::clone(&config_neg),
        Arc::clone(&repo_neg),
        Arc::clone(&gw_neg),
        Arc::clone(&vault_neg),
        Arc::clone(&coord_neg),
    )
    .with_poll_interval(Duration::from_millis(25))
    .spawn(neg_rx.clone());
    let app_neg = build_router_with_deps(
        RouterDeps::new(config_neg)
            .with_storage(store_neg, repo_neg)
            .with_drop_service(Arc::clone(&ds_neg))
            .with_shutdown_rx(neg_rx),
    );
    let net_udt_base: u64 = 95_000_000_000;
    let per_drop_fee = expected_fee_base(net_udt_base);
    assert_eq!(per_drop_fee, 1_425_000_000);
    assert!(u128::from(net_udt_base + per_drop_fee) * 15 > u128::from(INITIAL_DIRECTIONAL_UDT_BASE));
    let png_bytes = make_sample_png_bytes();
    for idx in 0..11usize {
        let permit = ds_neg.acquire_demo_attestation_permit().unwrap();
        let created = ds_neg
            .create_demo_drop_with_guard(
                permit,
                CreateDropInput {
                    filename: format!("neg-{idx:02}.png"),
                    plaintext_buf: Zeroizing::new(png_bytes.clone()),
                    net_udt_base,
                    is_demo: true,
                },
            )
            .await
            .unwrap();
        drop(created.seller_token);
        let (st, _, _) = read_http_json(
            app_neg
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(format!("/api/drops/{}/demo-pay", created.drop_id))
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        if idx < 10 {
            assert_eq!(st, StatusCode::ACCEPTED, "manual drop #{idx} should succeed");
            let dl = tokio::time::Instant::now() + Duration::from_secs(4);
            loop {
                let (_, _, m) = read_http_json(
                    app_neg
                        .clone()
                        .oneshot(
                            Request::builder()
                                .uri(format!("/api/drops/{}", created.drop_id))
                                .body(Body::empty())
                                .unwrap(),
                        )
                        .await
                        .unwrap(),
                )
                .await;
                if m["status"] == "Settled" {
                    break;
                }
                assert!(tokio::time::Instant::now() < dl);
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        } else {
            assert_eq!(
                st,
                StatusCode::BAD_GATEWAY,
                "drop #11 without AutoRebalancer must fail on Buyer liquidity exhaustion"
            );
        }
    }
    let _ = neg_tx.send(true);
    let _ = neg_watcher.await;
    drop(trio_neg);

    // Positive run: 15/15 consecutive drops succeed with AutoRebalancer
    let trio = MockFiberTrio::spawn(udt.clone()).await;
    trio.state.lock().unwrap().set_allow_settle(true);

    let temp = TempDirGuard::new("story52_p0_014");
    let config = Arc::new(AppConfig::from_map(&base_env(temp.path(), &trio, "auto")).unwrap());
    let repo: Arc<dyn DropRepository> =
        Arc::new(SqliteDropRepository::connect(&config.database_url).await.unwrap());
    let local_store = Arc::new(LocalBlobStore::new(&config.local_storage_dir));
    local_store.ensure_root_dir().await.unwrap();
    let store: Arc<dyn BlobStore> = local_store;
    let vault: Arc<dyn PreimageVault> = Arc::new(RamPreimageVault::new());
    let gw: Arc<dyn FiberGateway> = Arc::new(trio.client(udt));
    let rebalance_lock = Arc::new(RwLock::new(()));
    let registry = Arc::new(DemoDropRegistry::new());
    let coordinator = Arc::new(
        DropStateCoordinator::new(Arc::clone(&repo), Arc::clone(&vault), false)
            .with_demo_registry(registry),
    );
    let drop_service = Arc::new(
        DropService::new_with_coordinator(
            Arc::clone(&config),
            Arc::clone(&store),
            Arc::clone(&repo),
            Arc::clone(&gw),
            Arc::clone(&vault),
            Arc::clone(&coordinator),
        )
        .with_rebalance_lock(Arc::clone(&rebalance_lock)),
    );
    let telemetry_service = Arc::new(TelemetryService::new(
        Arc::clone(&gw),
        Arc::clone(&repo),
        Arc::clone(&rebalance_lock),
        RebalancerMode::Auto,
    ));

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let watcher_handle = SettlementWatcher::new(
        Arc::clone(&config),
        Arc::clone(&repo),
        Arc::clone(&gw),
        Arc::clone(&vault),
        Arc::clone(&coordinator),
    )
    .with_poll_interval(Duration::from_millis(35))
    .spawn(shutdown_rx.clone());

    let rebalancer_handle = AutoRebalancer::new(
        Arc::clone(&gw),
        Arc::clone(&repo),
        Arc::clone(&rebalance_lock),
        Arc::clone(coordinator.transition_notifier()),
        RebalancerMode::Auto,
        shutdown_rx.clone(),
    )
    .with_check_interval(Duration::from_secs(10))
    .spawn();

    let app = build_router_with_deps(
        RouterDeps::new(Arc::clone(&config))
            .with_storage(store, Arc::clone(&repo))
            .with_drop_service(Arc::clone(&drop_service))
            .with_telemetry_service(Arc::clone(&telemetry_service))
            .with_shutdown_rx(shutdown_rx),
    );

    // 95,000.00 UDT net + 1,425.00 UDT fee = 96,425.00 UDT per drop:
    // 15 drops = 1,446,375.00 UDT total > 1,000,000.00 UDT initial Buyer outbound.
    let mut created_salts = Vec::with_capacity(15);

    for idx in 0..15usize {
        let permit = drop_service
            .acquire_demo_attestation_permit()
            .expect("demo permit available");
        let created = drop_service
            .create_demo_drop_with_guard(
                permit,
                CreateDropInput {
                    filename: format!("stress-{idx:02}.png"),
                    plaintext_buf: Zeroizing::new(png_bytes.clone()),
                    net_udt_base,
                    is_demo: true,
                },
            )
            .await
            .expect("create demo drop");
        created_salts.push(created.salt_b64url.as_str().to_string());
        drop(created.seller_token);

        let (pay_status, pay_headers, pay_json) = read_http_json(
            app.clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(format!("/api/drops/{}/demo-pay", created.drop_id))
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(
            pay_status,
            StatusCode::ACCEPTED,
            "drop #{idx} demo-pay must succeed without liquidity exhaustion: {pay_json}"
        );
        assert_eq!(pay_headers.get(header::CACHE_CONTROL).unwrap(), "no-store");
        assert_eq!(pay_json["status"], "Inflight");

        let settle_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let (meta_status, _, meta_json) = read_http_json(
                app.clone()
                    .oneshot(
                        Request::builder()
                            .uri(format!("/api/drops/{}", created.drop_id))
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap(),
            )
            .await;
            assert_eq!(meta_status, StatusCode::OK);
            if meta_json["status"] == "Settled" {
                assert!(
                    meta_json["settled_preimage_hex"].as_str().is_some_and(|h| h.len() == 64),
                    "Settled drop #{idx} must expose settled_preimage_hex"
                );
                break;
            }
            assert!(
                tokio::time::Instant::now() < settle_deadline,
                "drop #{idx} failed to settle within 5s (last status={})",
                meta_json["status"]
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        // After drops #6 (idx=5) and #14 (idx=13), Buyer outbound dips < 25% -> wait for reactive AutoRebalancer to restore to 60%
        if matches!(idx, 5 | 13) {
            let rebalance_deadline = tokio::time::Instant::now() + Duration::from_secs(4);
            loop {
                let (t_status, _, t_json) = read_http_json(
                    app.clone()
                        .oneshot(
                            Request::builder()
                                .uri("/api/dashboard/telemetry")
                                .body(Body::empty())
                                .unwrap(),
                        )
                        .await
                        .unwrap(),
                )
                .await;
                assert_eq!(t_status, StatusCode::OK);
                if t_json["nodes"][0]["local_balance_base"].as_str() == Some("1200000000000")
                    && !t_json["buyer_below_threshold"].as_bool().unwrap()
                {
                    break;
                }
                assert!(
                    tokio::time::Instant::now() < rebalance_deadline,
                    "AutoRebalancer failed to restore Buyer to 60% after drop #{idx}: {t_json}"
                );
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
    }

    // Verify exact 2 circular reverse rebalances & exact KPI fee isolation (no rebalance fees added!)
    let captured_rebalances = trio.state.lock().unwrap().captured_reverse_rebalances.clone();
    assert_eq!(
        captured_rebalances,
        vec![778_550_000_000u64, 771_400_000_000u64],
        "expected exact 2 circular reverse rebalances bringing Buyer back to 60%"
    );

    let (tel_status, tel_headers, tel_json) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri("/api/dashboard/telemetry")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(tel_status, StatusCode::OK);
    assert_eq!(tel_headers.get(header::CACHE_CONTROL).unwrap(), "no-store");
    assert_eq!(tel_headers.get(header::X_CONTENT_TYPE_OPTIONS).unwrap(), "nosniff");

    assert_eq!(
        tel_json["kpis"]["cumulative_lsp_fees_base"],
        (15u64 * per_drop_fee).to_string()
    );
    assert_eq!(tel_json["kpis"]["settled_drops"], 15);
    assert_eq!(tel_json["kpis"]["auto_refunds_verified"], 0);
    assert_eq!(tel_json["rebalancer_mode"], "auto");
    assert!(
        tel_json["rebalancer_status"]
            .as_str()
            .unwrap()
            .starts_with("Rebalanced +771400000000")
    );
    assert!(tel_json["last_rebalance_unix"].as_i64().is_some());
    assert_eq!(tel_json["buyer_below_threshold"], false);
    assert_eq!(tel_json["threshold_percent"], 25);
    assert_eq!(tel_json["target_percent"], 60);
    assert_eq!(tel_json["recent_drops"].as_array().unwrap().len(), 15);
    assert_eq!(tel_json["recent_drops"][0]["status"], "Settled");
    assert_eq!(tel_json["recent_drops"][0]["file_type"], "png");
    assert_eq!(tel_json["channels"].as_array().unwrap().len(), 4);
    assert_eq!(tel_json["nodes"][1]["channel_count"], 2);
    assert_eq!(tel_json["nodes"][1]["capacity_base"], "4000000000000");
    assert_eq!(
        tel_json["nodes"][0]["local_balance_base"],
        "1103575000000"
    );

    let tel_str = serde_json::to_string(&tel_json).unwrap();
    for salt in &created_salts {
        assert!(!tel_str.contains(salt), "salt leaked into telemetry snapshot");
    }

    let _ = shutdown_tx.send(true);
    tokio::time::timeout(Duration::from_secs(2), async {
        let _ = tokio::join!(watcher_handle, rebalancer_handle);
    })
    .await
    .expect("workers must exit promptly on shutdown");
}

#[tokio::test]
async fn live_binary_wires_telemetry_service_and_auto_vs_manual_rebalancer_modes() {
    let udt = default_udt();

    // 1. Live binary under REBALANCER_MODE=auto: starts healthy (26% = 520B), remains idle,
    //    then a live demo-pay settlement pushes Buyer < 25% and triggers reactive transition_notify rebalancing!
    let trio_auto = MockFiberTrio::spawn(udt.clone()).await;
    {
        let mut st = trio_auto.state.lock().unwrap();
        st.set_allow_settle(true);
        st.ch_buyer_lsp.side_a_local = 520_000_000_000; // 26% (>= 25%)
        st.ch_buyer_lsp.side_b_local = 1_480_000_000_000;
    }

    let tmp_auto = TempDirGuard::new("story52_bin_auto");
    let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bind_auto = format!("127.0.0.1:{}", probe.local_addr().unwrap().port());
    drop(probe);
    let env_auto = base_env(tmp_auto.path(), &trio_auto, "auto");
    let mut cmd_auto = Command::new(env!("CARGO_BIN_EXE_kagidrop-api"));
    for (k, v) in &env_auto {
        cmd_auto.env(k, v);
    }
    cmd_auto
        .env("BIND_ADDR", &bind_auto)
        .stdout(Stdio::from(
            std::fs::File::create(tmp_auto.path().join("stdout.log")).unwrap(),
        ))
        .stderr(Stdio::from(
            std::fs::File::create(tmp_auto.path().join("stderr.log")).unwrap(),
        ));

    let mut guard_auto = ChildKillGuard(Some(cmd_auto.spawn().expect("spawn auto binary")));
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let base_auto = format!("http://{bind_auto}");

    let ready_auto = tokio::time::Instant::now() + Duration::from_secs(6);
    loop {
        if let Ok(resp) = http.get(format!("{base_auto}/api/dashboard/telemetry")).send().await
            && resp.status() == reqwest::StatusCode::OK
        {
            let body: Value = resp.json().await.unwrap();
            assert_eq!(body["nodes"][0]["local_balance_base"], "520000000000");
            assert_eq!(body["rebalancer_status"], "Idle (Healthy)");
            break;
        }
        assert!(tokio::time::Instant::now() < ready_auto, "auto binary failed to become ready");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    // Upload & pay a 95,000.00 UDT drop -> Buyer drops to ~21.1% (< 25%) -> reactive AutoRebalancer restores to 60%
    let boundary = "----kagidrop52bin";
    let mut multipart_body = Vec::new();
    multipart_body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"net_udt_base\"\r\n\r\n95000000000\r\n"
        )
        .as_bytes(),
    );
    multipart_body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"binary-reactive.png\"\r\nContent-Type: image/png\r\n\r\n"
        )
        .as_bytes(),
    );
    multipart_body.extend_from_slice(&make_sample_png_bytes());
    multipart_body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let create_resp = http
        .post(format!("{base_auto}/api/drops"))
        .header("content-type", format!("multipart/form-data; boundary={boundary}"))
        .body(multipart_body)
        .send()
        .await
        .unwrap();
    assert_eq!(create_resp.status(), reqwest::StatusCode::CREATED);
    let created_json: Value = create_resp.json().await.unwrap();
    let drop_id = created_json["drop_id"].as_str().unwrap();

    let pay_resp = http
        .post(format!("{base_auto}/api/drops/{drop_id}/demo-pay"))
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(pay_resp.status(), reqwest::StatusCode::ACCEPTED);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    loop {
        if let Ok(resp) = http.get(format!("{base_auto}/api/dashboard/telemetry")).send().await
            && resp.status() == reqwest::StatusCode::OK
        {
            let body: Value = resp.json().await.unwrap();
            if body["nodes"][0]["local_balance_base"].as_str() == Some("1200000000000")
                && body["kpis"]["settled_drops"] == 1
            {
                assert_eq!(body["rebalancer_mode"], "auto");
                assert_eq!(
                    body["rebalancer_status"],
                    "Rebalanced +776425000000 base UDT"
                );
                assert_eq!(body["kpis"]["cumulative_lsp_fees_base"], "1425000000");
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "live binary AutoRebalancer did not restore Buyer to 60% reactively"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    guard_auto.stop_and_wait();

    // 2. Live binary under REBALANCER_MODE=manual does NOT spawn AutoRebalancer, exposes Cut #2 reset-channels
    let trio_man = MockFiberTrio::spawn(udt).await;
    {
        let mut st = trio_man.state.lock().unwrap();
        st.ch_buyer_lsp.side_a_local = 400_000_000_000; // 20% < 25%
        st.ch_buyer_lsp.side_b_local = 1_600_000_000_000;
    }

    let tmp_man = TempDirGuard::new("story52_bin_manual");
    let probe_man = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bind_man = format!("127.0.0.1:{}", probe_man.local_addr().unwrap().port());
    drop(probe_man);
    let env_man = base_env(tmp_man.path(), &trio_man, "manual");
    let mut cmd_man = Command::new(env!("CARGO_BIN_EXE_kagidrop-api"));
    for (k, v) in &env_man {
        cmd_man.env(k, v);
    }
    cmd_man
        .env("BIND_ADDR", &bind_man)
        .stdout(Stdio::from(
            std::fs::File::create(tmp_man.path().join("stdout.log")).unwrap(),
        ))
        .stderr(Stdio::from(
            std::fs::File::create(tmp_man.path().join("stderr.log")).unwrap(),
        ));

    let mut guard_man = ChildKillGuard(Some(cmd_man.spawn().expect("spawn manual binary")));
    let base_man = format!("http://{bind_man}");

    let ready_deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    loop {
        if let Ok(resp) = http.get(format!("{base_man}/api/config")).send().await
            && resp.status() == reqwest::StatusCode::OK
        {
            break;
        }
        assert!(tokio::time::Instant::now() < ready_deadline);
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    tokio::time::sleep(Duration::from_millis(200)).await;
    let snap_before: Value = http
        .get(format!("{base_man}/api/dashboard/telemetry"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap_before["rebalancer_mode"], "manual");
    assert_eq!(snap_before["rebalancer_status"], "Manual (Idle)");
    assert_eq!(snap_before["buyer_below_threshold"], true);
    assert_eq!(
        snap_before["nodes"][0]["local_balance_base"],
        "400000000000"
    );
    assert!(
        trio_man
            .state
            .lock()
            .unwrap()
            .captured_reverse_rebalances
            .is_empty()
    );

    let reset_resp = http
        .post(format!("{base_man}/api/dashboard/reset-channels"))
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(reset_resp.status(), StatusCode::OK);
    assert_eq!(
        reset_resp.headers().get("cache-control").unwrap(),
        "no-store"
    );
    let reset_json: Value = reset_resp.json().await.unwrap();
    assert_eq!(reset_json["rebalanced_base"], "800000000000");
    assert_eq!(
        reset_json["rebalancer_status"],
        "Rebalanced +800000000000 base UDT"
    );

    let snap_after: Value = http
        .get(format!("{base_man}/api/dashboard/telemetry"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        snap_after["nodes"][0]["local_balance_base"],
        "1200000000000"
    );
    assert_eq!(snap_after["nodes"][0]["outbound_percent"], 60);
    assert_eq!(snap_after["buyer_below_threshold"], false);
    assert_eq!(snap_after["kpis"]["cumulative_lsp_fees_base"], "0");
    guard_man.stop_and_wait();
}

#[tokio::test]
async fn p1_010_per_node_2s_timeout_degraded_null_balances_and_node_info_resilience() {
    let udt = default_udt();
    let trio = MockFiberTrio::spawn(udt.clone()).await;
    let temp = TempDirGuard::new("story52_p1_010");
    let config = Arc::new(AppConfig::from_map(&base_env(temp.path(), &trio, "auto")).unwrap());

    // Unwired router returns 503 SERVICE_UNAVAILABLE with Retry-After: 5
    let unwired_app = build_router(Arc::clone(&config));
    for (method, uri) in [
        ("GET", "/api/dashboard/telemetry"),
        ("POST", "/api/dashboard/reset-channels"),
    ] {
        let (st, hdrs, json) = read_http_json(
            unwired_app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(uri)
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(hdrs.get(header::RETRY_AFTER).unwrap(), "5");
        assert_eq!(json["error"]["code"], "SERVICE_UNAVAILABLE");
    }

    let repo: Arc<dyn DropRepository> =
        Arc::new(SqliteDropRepository::connect(&config.database_url).await.unwrap());
    let local_store = Arc::new(LocalBlobStore::new(&config.local_storage_dir));
    local_store.ensure_root_dir().await.unwrap();
    let store: Arc<dyn BlobStore> = local_store;
    let vault: Arc<dyn PreimageVault> = Arc::new(RamPreimageVault::new());
    let gw: Arc<dyn FiberGateway> = Arc::new(trio.client(udt));

    // Uses build_router_with_services verbatim to confirm automatic TelemetryService wiring
    let app = build_router_with_services(Arc::clone(&config), store, repo, gw, vault);

    // 1. KagiDrop_LSP list_channels hangs 4s -> settles <= 2.6s with LSP "Offline / Degraded" + null balances,
    //    while Buyer and Seller stay Online with live balances
    trio.state
        .lock()
        .unwrap()
        .behavior_mut(TrioRole::Lsp)
        .list_channels_delay = Some(Duration::from_secs(4));

    let started = Instant::now();
    let (st1, hdr1, json1) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri("/api/dashboard/telemetry")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let elapsed1 = started.elapsed();
    assert_eq!(st1, StatusCode::OK);
    assert_eq!(hdr1.get(header::CACHE_CONTROL).unwrap(), "no-store");
    assert!(
        elapsed1 <= Duration::from_millis(2_600),
        "degraded telemetry exceeded 2.6s cap: {elapsed1:?}"
    );

    assert_eq!(json1["nodes"][0]["name"], "Buyer");
    assert_eq!(json1["nodes"][0]["online"], true);
    assert_eq!(json1["nodes"][0]["status_label"], "Online");
    assert_eq!(json1["nodes"][0]["local_balance_base"], "1000000000000");

    assert_eq!(json1["nodes"][1]["name"], "KagiDrop_LSP");
    assert_eq!(json1["nodes"][1]["online"], false);
    assert_eq!(json1["nodes"][1]["status_label"], "Offline / Degraded");
    assert!(json1["nodes"][1]["local_balance_base"].is_null());
    assert!(json1["nodes"][1]["remote_balance_base"].is_null());
    assert!(json1["nodes"][1]["capacity_base"].is_null());
    assert!(json1["nodes"][1]["outbound_percent"].is_null());
    assert!(json1["nodes"][1]["channel_count"].is_null());

    assert_eq!(json1["nodes"][2]["name"], "Seller");
    assert_eq!(json1["nodes"][2]["online"], true);
    assert_eq!(json1["nodes"][2]["status_label"], "Online");
    assert_eq!(json1["nodes"][2]["local_balance_base"], "1000000000000");
    let ch1 = json1["channels"].as_array().unwrap();
    assert_eq!(ch1.len(), 2, "degraded LSP channels must be excluded: {ch1:?}");
    assert!(ch1.iter().all(|c| c["node_name"] != "KagiDrop_LSP" && c["online"] == true));

    // 2. Fast list_channels + Error/Unsupported/MalformedJson/Delay node_info STILL keeps all 3 nodes online
    {
        let mut st = trio.state.lock().unwrap();
        st.behavior_mut(TrioRole::Lsp).list_channels_delay = None;
        st.behavior_mut(TrioRole::Buyer).node_info_mode =
            MockNodeInfoMode::Error("node_info unavailable".to_string());
        st.behavior_mut(TrioRole::Lsp).node_info_mode = MockNodeInfoMode::MalformedJson;
        st.behavior_mut(TrioRole::Seller).node_info_mode =
            MockNodeInfoMode::Delay(Duration::from_secs(4));
    }
    let started2 = Instant::now();
    let (st2, _, json2) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri("/api/dashboard/telemetry")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    let elapsed2 = started2.elapsed();
    assert_eq!(st2, StatusCode::OK);
    assert!(
        elapsed2 <= Duration::from_millis(2_600),
        "node_info hang exceeded 2.6s cap: {elapsed2:?}"
    );
    for idx in 0..3 {
        assert_eq!(json2["nodes"][idx]["online"], true);
        assert_eq!(json2["nodes"][idx]["status_label"], "Online");
        assert!(json2["nodes"][idx]["local_balance_base"].as_str().is_some());
    }
    assert_eq!(json2["nodes"][1]["channel_count"], 2);
    assert_eq!(json2["nodes"][1]["capacity_base"], "4000000000000");
    let ch2 = json2["channels"].as_array().unwrap();
    assert_eq!(ch2.len(), 4);
    assert!(ch2.iter().all(|c| c["online"] == true));

    // 3. Erroring node marks offline with all 5 nullable fields null, excluded from channels[], zero secrets
    {
        let mut st = trio.state.lock().unwrap();
        st.behavior_mut(TrioRole::Seller).node_info_mode = MockNodeInfoMode::Ok;
        st.behavior_mut(TrioRole::Seller).list_channels_error =
            Some("err seller_token=topsecret999 #s=secrethash".to_string());
    }
    let (st3, _, json3) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri("/api/dashboard/telemetry")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st3, StatusCode::OK);
    assert_eq!(json3["nodes"][2]["online"], false);
    assert_eq!(json3["nodes"][2]["status_label"], "Offline / Degraded");
    for field in [
        "local_balance_base",
        "remote_balance_base",
        "capacity_base",
        "outbound_percent",
        "channel_count",
    ] {
        assert!(json3["nodes"][2][field].is_null(), "offline Seller {field} must be null");
    }
    let ch3 = json3["channels"].as_array().unwrap();
    assert!(ch3.iter().all(|c| c["node_name"] != "Seller"));
    let raw3 = serde_json::to_string(&json3).unwrap();
    assert!(!raw3.contains("topsecret999"));
    assert!(!raw3.contains("secrethash"));

    // 4. Concurrency semaphore caps GET /api/dashboard/telemetry at DEFAULT_MAX_CONCURRENT_TELEMETRY_REQUESTS (429 + Retry-After)
    {
        let mut st = trio.state.lock().unwrap();
        st.behavior_mut(TrioRole::Seller).list_channels_error = None;
        st.behavior_mut(TrioRole::Buyer).list_channels_delay = Some(Duration::from_millis(300));
    }
    let mut in_flight = Vec::with_capacity(DEFAULT_MAX_CONCURRENT_TELEMETRY_REQUESTS);
    for _ in 0..DEFAULT_MAX_CONCURRENT_TELEMETRY_REQUESTS {
        let app_c = app.clone();
        in_flight.push(tokio::spawn(async move {
            app_c
                .oneshot(
                    Request::builder()
                        .uri("/api/dashboard/telemetry")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap()
        }));
    }
    tokio::time::sleep(Duration::from_millis(40)).await;
    let (st_429, hdr_429, json_429) = read_http_json(
        app.oneshot(
            Request::builder()
                .uri("/api/dashboard/telemetry")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(st_429, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(hdr_429.get(header::RETRY_AFTER).unwrap(), "5");
    assert_eq!(hdr_429.get(header::CACHE_CONTROL).unwrap(), "no-store");
    assert_eq!(json_429["error"]["code"], "RATE_LIMITED");
    for h in in_flight {
        assert_eq!(h.await.unwrap().status(), StatusCode::OK);
    }
}

#[tokio::test]
async fn p1_013_manual_reset_channels_validation_conflict_offline_rpc_fault_and_rate_limit() {
    let udt = default_udt();
    let trio = MockFiberTrio::spawn(udt.clone()).await;
    {
        let mut st = trio.state.lock().unwrap();
        st.ch_buyer_lsp.side_a_local = 800_000_000_000; // 40% (< 60%)
        st.ch_buyer_lsp.side_b_local = 1_200_000_000_000;
    }

    let temp = TempDirGuard::new("story52_p1_013");
    let mut env = base_env(temp.path(), &trio, "manual");
    env.insert("RATE_LIMIT_DEMO_PAY_PER_MIN".to_string(), "60".to_string());
    env.insert("RATE_LIMIT_DEMO_PAY_BURST".to_string(), "12".to_string());
    let config = Arc::new(AppConfig::from_map(&env).unwrap());

    let repo: Arc<dyn DropRepository> =
        Arc::new(SqliteDropRepository::connect(&config.database_url).await.unwrap());
    let local_store = Arc::new(LocalBlobStore::new(&config.local_storage_dir));
    local_store.ensure_root_dir().await.unwrap();
    let store: Arc<dyn BlobStore> = local_store;
    let vault: Arc<dyn PreimageVault> = Arc::new(RamPreimageVault::new());
    let gw: Arc<dyn FiberGateway> = Arc::new(trio.client(udt));
    let drop_service = Arc::new(DropService::new(
        Arc::clone(&config),
        Arc::clone(&store),
        Arc::clone(&repo),
        Arc::clone(&gw),
        Arc::clone(&vault),
    ));
    let rebalance_lock = Arc::clone(drop_service.rebalance_lock());

    // Uses build_router_with_drop_service verbatim to verify automatic TelemetryService sharing rebalance_lock
    let app = build_router_with_drop_service(config, store, Arc::clone(&repo), drop_service);

    // 1. Validation: bad JSON, non-object, extra field -> 400 INVALID_INPUT; > 4 KiB -> 413 PAYLOAD_TOO_LARGE
    for bad_body in ["{bad", "[]", "123", "{\"extra\": 1}"] {
        let (st, hdrs, json) = read_http_json(
            app.clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/dashboard/reset-channels")
                        .body(Body::from(bad_body))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "body {bad_body} must return 400");
        assert_eq!(hdrs.get(header::CACHE_CONTROL).unwrap(), "no-store");
        assert_eq!(json["error"]["code"], "INVALID_INPUT");
    }

    let (st_big, hdr_big, json_big) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/dashboard/reset-channels")
                    .body(Body::from(vec![b' '; 4 * 1024 + 64]))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_big, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(hdr_big.get(header::CACHE_CONTROL).unwrap(), "no-store");
    assert_eq!(hdr_big.get(header::X_CONTENT_TYPE_OPTIONS).unwrap(), "nosniff");
    assert_eq!(json_big["error"]["code"], "PAYLOAD_TOO_LARGE");

    // 2. Lock contention -> 409 STATE_CONFLICT with no-store headers
    let held_read = rebalance_lock.read().await;
    let (st_409, hdr_409, json_409) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/dashboard/reset-channels")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_409, StatusCode::CONFLICT);
    assert_eq!(hdr_409.get(header::CACHE_CONTROL).unwrap(), "no-store");
    assert_eq!(json_409["error"]["code"], "STATE_CONFLICT");
    drop(held_read);

    // 3. Buyer < 60% -> 200 OK restores to 60% (400,000.00 UDT rebalanced)
    let (st_ok, hdr_ok, json_ok) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/dashboard/reset-channels")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_ok, StatusCode::OK);
    assert_eq!(hdr_ok.get(header::CACHE_CONTROL).unwrap(), "no-store");
    assert_eq!(hdr_ok.get(header::X_CONTENT_TYPE_OPTIONS).unwrap(), "nosniff");
    assert_eq!(json_ok["rebalanced_base"], "400000000000");
    assert_eq!(
        json_ok["rebalancer_status"],
        "Rebalanced +400000000000 base UDT"
    );
    let ts_after_reset = repo
        .get_telemetry_counters()
        .await
        .unwrap()
        .last_rebalance_unix
        .expect("timestamp recorded");

    // 4. Repeat at >= 60% -> 200 OK short-circuits "0", preserves timestamp, zero new RPC rebalances
    let (st_skip, _, json_skip) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/dashboard/reset-channels")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_skip, StatusCode::OK);
    assert_eq!(json_skip["rebalanced_base"], "0");
    assert_eq!(json_skip["rebalancer_status"], "Skipped (Healthy >= 60%)");
    assert_eq!(
        repo.get_telemetry_counters()
            .await
            .unwrap()
            .last_rebalance_unix,
        Some(ts_after_reset)
    );
    assert_eq!(
        trio.state.lock().unwrap().captured_reverse_rebalances.len(),
        1
    );

    // 5. Buyer offline -> 503 SERVICE_UNAVAILABLE + Retry-After: 5 + no-store
    trio.state
        .lock()
        .unwrap()
        .behavior_mut(TrioRole::Buyer)
        .list_channels_error = Some("buyer down".to_string());
    let (st_503, hdr_503, json_503) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/dashboard/reset-channels")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_503, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(hdr_503.get(header::RETRY_AFTER).unwrap(), "5");
    assert_eq!(hdr_503.get(header::CACHE_CONTROL).unwrap(), "no-store");
    assert_eq!(hdr_503.get(header::X_CONTENT_TYPE_OPTIONS).unwrap(), "nosniff");
    assert_eq!(json_503["error"]["code"], "SERVICE_UNAVAILABLE");

    // 5b. Buyer online with zero UDT capacity -> 503 SERVICE_UNAVAILABLE
    {
        let mut st = trio.state.lock().unwrap();
        st.behavior_mut(TrioRole::Buyer).list_channels_error = None;
        st.ch_buyer_lsp.side_a_local = 0;
        st.ch_buyer_lsp.side_b_local = 0;
    }
    let (st_cap0, hdr_cap0, json_cap0) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/dashboard/reset-channels")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_cap0, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(hdr_cap0.get(header::CACHE_CONTROL).unwrap(), "no-store");
    assert_eq!(json_cap0["error"]["code"], "SERVICE_UNAVAILABLE");

    // 6. Seller InflightThenFail + Buyer new_invoice RPC fault -> 502 FIBER_RPC_ERROR, cancel_invoice cleanup,
    //    bounded safe Failed status (never exposing internal URL/secret on GET /telemetry), last_rebalance_unix preserved
    {
        let mut st = trio.state.lock().unwrap();
        st.ch_buyer_lsp.side_a_local = 600_000_000_000;
        st.ch_buyer_lsp.side_b_local = 1_400_000_000_000;
        st.behavior_mut(TrioRole::Seller).reverse_rebalance_mode =
            MockReverseRebalanceMode::InflightThenFail;
    }
    let (st_fail_poll, _, _) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/dashboard/reset-channels")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_fail_poll, StatusCode::BAD_GATEWAY);
    assert!(
        !trio.state.lock().unwrap().captured_buyer_cancels.is_empty(),
        "InflightThenFail must trigger Buyer cancel_invoice cleanup"
    );

    {
        let mut st = trio.state.lock().unwrap();
        st.behavior_mut(TrioRole::Seller).reverse_rebalance_mode =
            MockReverseRebalanceMode::ImmediateSuccess;
        st.behavior_mut(TrioRole::Buyer).reverse_rebalance_error =
            Some("buyer invoice err payment_preimage=0xdeadbeef1234".to_string());
    }
    let (st_502, hdr_502, json_502) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/dashboard/reset-channels")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_502, StatusCode::BAD_GATEWAY);
    assert_eq!(hdr_502.get(header::CACHE_CONTROL).unwrap(), "no-store");
    assert_eq!(hdr_502.get(header::X_CONTENT_TYPE_OPTIONS).unwrap(), "nosniff");
    assert_eq!(json_502["error"]["code"], "FIBER_RPC_ERROR");

    let counters = repo.get_telemetry_counters().await.unwrap();
    assert_eq!(counters.last_rebalance_status, "Failed: Upstream Fiber RPC error");
    assert_eq!(counters.last_rebalance_unix, Some(ts_after_reset));
    assert!(!counters.last_rebalance_status.contains("deadbeef1234"));
    assert_eq!(counters.cumulative_lsp_fees_base, "0");
    assert_eq!(counters.settled_drops_count, 0);
    assert_eq!(counters.auto_refunds_count, 0);

    // 7. Per-IP rate limiter (burst=12 on a fresh client IP) enforces 429 RATE_LIMITED + Retry-After: 5 + no-store
    {
        let mut st = trio.state.lock().unwrap();
        st.behavior_mut(TrioRole::Buyer).reverse_rebalance_error = None;
        st.ch_buyer_lsp.side_a_local = 1_200_000_000_000;
        st.ch_buyer_lsp.side_b_local = 800_000_000_000;
    }
    let peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 77)), 4242);
    for _ in 0..12 {
        let mut req = Request::builder()
            .method("POST")
            .uri("/api/dashboard/reset-channels")
            .body(Body::from("{}"))
            .unwrap();
        req.extensions_mut().insert(ConnectInfo(peer));
        let (st, _, _) = read_http_json(app.clone().oneshot(req).await.unwrap()).await;
        assert_eq!(st, StatusCode::OK);
    }
    let mut rl_req = Request::builder()
        .method("POST")
        .uri("/api/dashboard/reset-channels")
        .body(Body::from("{}"))
        .unwrap();
    rl_req.extensions_mut().insert(ConnectInfo(peer));
    let (st_429, hdr_429, json_429) =
        read_http_json(app.clone().oneshot(rl_req).await.unwrap()).await;
    assert_eq!(st_429, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(hdr_429.get(header::RETRY_AFTER).unwrap(), "5");
    assert_eq!(hdr_429.get(header::CACHE_CONTROL).unwrap(), "no-store");
    assert_eq!(hdr_429.get(header::X_CONTENT_TYPE_OPTIONS).unwrap(), "nosniff");
    assert_eq!(json_429["error"]["code"], "RATE_LIMITED");

    // 8. Manual reset also succeeds (200 OK) under REBALANCER_MODE=auto when Buyer is at 40%
    let mut auto_env = base_env(temp.path(), &trio, "auto");
    auto_env.insert("RATE_LIMIT_DEMO_PAY_PER_MIN".to_string(), "300".to_string());
    let auto_cfg = Arc::new(AppConfig::from_map(&auto_env).unwrap());
    let auto_gw: Arc<dyn FiberGateway> = Arc::new(trio.client(default_udt()));
    let auto_vault: Arc<dyn PreimageVault> = Arc::new(RamPreimageVault::new());
    let auto_store: Arc<dyn BlobStore> = Arc::new(LocalBlobStore::new(&auto_cfg.local_storage_dir));
    let auto_app = build_router_with_services(auto_cfg, auto_store, Arc::clone(&repo), auto_gw, auto_vault);
    {
        let mut st = trio.state.lock().unwrap();
        st.ch_buyer_lsp.side_a_local = 800_000_000_000;
        st.ch_buyer_lsp.side_b_local = 1_200_000_000_000;
    }
    let (st_auto_reset, _, json_auto_reset) = read_http_json(
        auto_app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/dashboard/reset-channels")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_auto_reset, StatusCode::OK);
    assert_eq!(json_auto_reset["rebalanced_base"], "400000000000");
}

#[tokio::test]
async fn contended_demo_pay_and_demo_timeout_serialize_cleanly_with_rebalance_lock() {
    let udt = default_udt();
    let trio = MockFiberTrio::spawn(udt.clone()).await;
    {
        let mut st = trio.state.lock().unwrap();
        st.set_allow_settle(true);
        st.ch_buyer_lsp.side_a_local = 400_000_000_000; // 20%
        st.ch_buyer_lsp.side_b_local = 1_600_000_000_000;
        st.behavior_mut(TrioRole::Seller).reverse_rebalance_delay =
            Some(Duration::from_millis(250));
        st.behavior_mut(TrioRole::Seller).reverse_rebalance_mode =
            MockReverseRebalanceMode::InflightThenSuccess;
    }

    let temp = TempDirGuard::new("story52_live_contention");
    let config = Arc::new(AppConfig::from_map(&base_env(temp.path(), &trio, "manual")).unwrap());
    let repo: Arc<dyn DropRepository> =
        Arc::new(SqliteDropRepository::connect(&config.database_url).await.unwrap());
    let local_store = Arc::new(LocalBlobStore::new(&config.local_storage_dir));
    local_store.ensure_root_dir().await.unwrap();
    let store: Arc<dyn BlobStore> = local_store;
    let vault: Arc<dyn PreimageVault> = Arc::new(RamPreimageVault::new());
    let gw: Arc<dyn FiberGateway> = Arc::new(trio.client(udt));
    let rebalance_lock = Arc::new(RwLock::new(()));
    let coordinator = Arc::new(DropStateCoordinator::new(
        Arc::clone(&repo),
        Arc::clone(&vault),
        false,
    ));
    let drop_service = Arc::new(
        DropService::new_with_coordinator(
            Arc::clone(&config),
            Arc::clone(&store),
            Arc::clone(&repo),
            Arc::clone(&gw),
            Arc::clone(&vault),
            Arc::clone(&coordinator),
        )
        .with_rebalance_lock(Arc::clone(&rebalance_lock))
        .with_demo_timeout_hold_duration(Duration::from_millis(220)),
    );
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let watcher_handle = SettlementWatcher::new(
        Arc::clone(&config),
        Arc::clone(&repo),
        Arc::clone(&gw),
        Arc::clone(&vault),
        Arc::clone(&coordinator),
    )
    .with_poll_interval(Duration::from_millis(25))
    .spawn(shutdown_rx.clone());

    let app = build_router_with_deps(
        RouterDeps::new(Arc::clone(&config))
            .with_storage(store, Arc::clone(&repo))
            .with_drop_service(Arc::clone(&drop_service))
            .with_shutdown_rx(shutdown_rx),
    );

    let png = make_sample_png_bytes();
    let p1 = drop_service.acquire_demo_attestation_permit().unwrap();
    let d_pay = drop_service
        .create_demo_drop_with_guard(
            p1,
            CreateDropInput {
                filename: "contend-pay.png".to_string(),
                plaintext_buf: Zeroizing::new(png.clone()),
                net_udt_base: 50_000_000_000,
                is_demo: true,
            },
        )
        .await
        .unwrap();
    let p2 = drop_service.acquire_demo_attestation_permit().unwrap();
    let d_timeout = drop_service
        .create_demo_drop_with_guard(
            p2,
            CreateDropInput {
                filename: "contend-timeout.png".to_string(),
                plaintext_buf: Zeroizing::new(png),
                net_udt_base: 50_000_000_000,
                is_demo: true,
            },
        )
        .await
        .unwrap();

    // 1. Launch slow reverse rebalance (write lock held ~350ms via delay + InflightThenSuccess polling):
    //    concurrent second reset-channels -> immediate 409; concurrent demo-pay -> serializes cleanly & settles!
    let app_reset = app.clone();
    let reset_task = tokio::spawn(async move {
        read_http_json(
            app_reset
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/dashboard/reset-channels")
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;

    let (st_dup, _, json_dup) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/dashboard/reset-channels")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_dup, StatusCode::CONFLICT);
    assert_eq!(json_dup["error"]["code"], "STATE_CONFLICT");

    let (st_pay, _, _) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/demo-pay", d_pay.drop_id))
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_pay, StatusCode::ACCEPTED);
    let (st_first, _, json_first) = reset_task.await.unwrap();
    assert_eq!(st_first, StatusCode::OK);
    assert_eq!(json_first["rebalanced_base"], "800000000000");

    // 2. While live demo-timeout holds rebalance_lock.read(), reset-channels rejects with 409 STATE_CONFLICT
    {
        let mut st = trio.state.lock().unwrap();
        st.behavior_mut(TrioRole::Seller).reverse_rebalance_delay = None;
        st.behavior_mut(TrioRole::Seller).reverse_rebalance_mode =
            MockReverseRebalanceMode::ImmediateSuccess;
    }
    let (st_to, _, _) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/demo-timeout", d_timeout.drop_id))
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_to, StatusCode::ACCEPTED);

    let (st_409_to, _, json_409_to) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/dashboard/reset-channels")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(st_409_to, StatusCode::CONFLICT);
    assert_eq!(json_409_to["error"]["code"], "STATE_CONFLICT");

    // Wait for demo-timeout to finish cancelling and releasing rebalance_lock.read()
    let dl = tokio::time::Instant::now() + Duration::from_secs(4);
    loop {
        let rec = repo.get_drop(&d_timeout.drop_id).await.unwrap().unwrap();
        if rec.status == kagidrop_api::domain::models::DropStatus::Cancelled
            && rebalance_lock.try_write().is_ok()
        {
            break;
        }
        assert!(tokio::time::Instant::now() < dl);
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let _ = shutdown_tx.send(true);
    let _ = watcher_handle.await;
}

#[tokio::test]
async fn recent_drops_sanitization_and_zero_leak_tracing_capture_audit() {
    ensure_global_tracing_noop();
    let log_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_env_filter(EnvFilter::new("kagidrop_api=debug,info"))
        .with_writer(SharedBufferMakeWriter(Arc::clone(&log_buf)))
        .finish();
    let _trace_guard = tracing::subscriber::set_default(subscriber);
    tracing::callsite::rebuild_interest_cache();

    let udt = default_udt();
    let trio = MockFiberTrio::spawn(udt.clone()).await;
    {
        let mut st = trio.state.lock().unwrap();
        st.set_allow_settle(true);
        st.ch_buyer_lsp.side_a_local = 400_000_000_000; // 20% < 25%
        st.ch_buyer_lsp.side_b_local = 1_600_000_000_000;
    }

    let temp = TempDirGuard::new("story52_zero_leak_tracing");
    let config = Arc::new(AppConfig::from_map(&base_env(temp.path(), &trio, "auto")).unwrap());
    let repo: Arc<dyn DropRepository> =
        Arc::new(SqliteDropRepository::connect(&config.database_url).await.unwrap());
    let local_store = Arc::new(LocalBlobStore::new(&config.local_storage_dir));
    local_store.ensure_root_dir().await.unwrap();
    let store: Arc<dyn BlobStore> = local_store;
    let vault: Arc<dyn PreimageVault> = Arc::new(RamPreimageVault::new());
    let gw: Arc<dyn FiberGateway> = Arc::new(trio.client(udt));
    let rebalance_lock = Arc::new(RwLock::new(()));
    let coordinator = Arc::new(DropStateCoordinator::new(
        Arc::clone(&repo),
        Arc::clone(&vault),
        false,
    ));
    let drop_service = Arc::new(
        DropService::new_with_coordinator(
            Arc::clone(&config),
            Arc::clone(&store),
            Arc::clone(&repo),
            Arc::clone(&gw),
            Arc::clone(&vault),
            Arc::clone(&coordinator),
        )
        .with_rebalance_lock(Arc::clone(&rebalance_lock)),
    );
    let telemetry_service = Arc::new(TelemetryService::new(
        Arc::clone(&gw),
        Arc::clone(&repo),
        Arc::clone(&rebalance_lock),
        RebalancerMode::Auto,
    ));

    // Create interactive drop capturing seller_token & salt_b64url to verify neither leaks
    let permit = drop_service.try_acquire_attestation_permit().unwrap();
    let created = drop_service
        .create_drop_with_permit(
            permit,
            CreateDropInput {
                filename: "audit-render.png".to_string(),
                plaintext_buf: Zeroizing::new(make_sample_png_bytes()),
                net_udt_base: 10_000_000,
                is_demo: false,
            },
        )
        .await
        .unwrap();
    let salt_secret = created.salt_b64url.as_str().to_string();
    let seller_tok_secret = created.seller_token.as_str().to_string();
    let persisted = repo.get_drop(&created.drop_id).await.unwrap().unwrap();

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let watcher_handle = SettlementWatcher::new(
        Arc::clone(&config),
        Arc::clone(&repo),
        Arc::clone(&gw),
        Arc::clone(&vault),
        Arc::clone(&coordinator),
    )
    .with_poll_interval(Duration::from_millis(25))
    .spawn(shutdown_rx.clone());

    let app = build_router_with_deps(
        RouterDeps::new(Arc::clone(&config))
            .with_storage(store, Arc::clone(&repo))
            .with_drop_service(Arc::clone(&drop_service))
            .with_telemetry_service(telemetry_service)
            .with_shutdown_rx(shutdown_rx),
    );

    // 1. Run AutoRebalancer check once -> succeeds from 20% -> 60%
    let (_tx, rx) = watch::channel(false);
    let mut rebalancer = AutoRebalancer::new(
        Arc::clone(&gw),
        Arc::clone(&repo),
        Arc::clone(&rebalance_lock),
        Arc::clone(coordinator.transition_notifier()),
        RebalancerMode::Auto,
        rx,
    );
    rebalancer.check_and_rebalance_once().await;

    // 1b. Settle the interactive drop so SQLite holds a real `settled_preimage_hex`,
    //     plus create 21 additional drops to verify the `recent_drops` 20-row cap!
    let (pay_st, _, _) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/drops/{}/demo-pay", created.drop_id))
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(pay_st, StatusCode::ACCEPTED);
    let dl = tokio::time::Instant::now() + Duration::from_secs(4);
    let settled_rec = loop {
        let rec = repo.get_drop(&created.drop_id).await.unwrap().unwrap();
        if rec.status == kagidrop_api::domain::models::DropStatus::Settled {
            break rec;
        }
        assert!(tokio::time::Instant::now() < dl);
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let settled_preimage = settled_rec.settled_preimage_hex.clone().unwrap();

    for extra_idx in 0..21usize {
        let p = drop_service.try_acquire_attestation_permit().unwrap();
        let _ = drop_service
            .create_drop_with_permit(
                p,
                CreateDropInput {
                    filename: format!("extra-{extra_idx:02}.png"),
                    plaintext_buf: Zeroizing::new(make_sample_png_bytes()),
                    net_udt_base: 10_000_000,
                    is_demo: false,
                },
            )
            .await
            .unwrap();
    }

    // 2. Call GET /api/dashboard/telemetry -> inspect 20-row cap, settled non-leak, and allowlist
    let (tel_st, _, tel_json) = read_http_json(
        app.clone()
            .oneshot(
                Request::builder()
                    .uri("/api/dashboard/telemetry")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(tel_st, StatusCode::OK);
    let recent = tel_json["recent_drops"].as_array().unwrap();
    assert_eq!(recent.len(), 20, "recent_drops must be capped at 20 rows");
    assert_eq!(recent[0]["status"], "Pending");
    assert_eq!(recent[0]["file_type"], "png");
    let row = recent[0].as_object().unwrap();
    assert_eq!(row.len(), 11);
    for key in [
        "drop_id",
        "filename",
        "file_type",
        "is_demo",
        "status",
        "net_udt_base",
        "fee_base",
        "buyer_total_base",
        "created_at",
        "expires_at",
        "updated_at",
    ] {
        assert!(row.contains_key(key), "recent_drops missing '{key}'");
    }
    let tel_str = serde_json::to_string(&tel_json).unwrap();
    for secret in [
        salt_secret.as_str(),
        seller_tok_secret.as_str(),
        persisted.seller_token_hash.as_str(),
        persisted.hold_invoice.as_str(),
        persisted.payment_hash.as_str(),
        settled_preimage.as_str(),
        "seller_token_hash",
        "settled_preimage_hex",
        "hold_invoice",
        "manifest_json",
    ] {
        assert!(!tel_str.contains(secret), "telemetry JSON leaked '{secret}'");
    }

    // Also verify `with_recent_drops_limit(5)` trims recent_drops to 5 and surfaces the settled drop when filtered
    let custom_tel = TelemetryService::new(
        Arc::clone(&gw),
        Arc::clone(&repo),
        Arc::clone(&rebalance_lock),
        RebalancerMode::Auto,
    )
    .with_recent_drops_limit(5);
    assert_eq!(custom_tel.snapshot().await.unwrap().recent_drops.len(), 5);

    // 3. Trigger scrubbed error paths in AutoRebalancer, FnnRpcClient list_channels, and reset-channels
    {
        let mut st = trio.state.lock().unwrap();
        st.ch_buyer_lsp.side_a_local = 400_000_000_000;
        st.ch_buyer_lsp.side_b_local = 1_600_000_000_000;
        st.behavior_mut(TrioRole::Seller).list_channels_error = Some(
            "http://rpcuser:rpcpass@fnn-seller:8227 payment_preimage=0x99887766"
                .to_string(),
        );
        st.behavior_mut(TrioRole::Seller).reverse_rebalance_error = Some(
            "upstream fault http://rpcuser:rpcpass@fnn-seller:8227 seller_token=leak_attempt_xyz #s=leak_salt_123456789012 payment_preimage=0xabcd1234"
                .to_string(),
        );
    }
    let _ = gw.node_health().await;
    rebalancer.check_and_rebalance_once().await;

    let (err_st, _, _) = read_http_json(
        app.oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/dashboard/reset-channels")
                .header("authorization", "Bearer auth_leak_999")
                .header("x-seller-token", "header_tok_888")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(err_st, StatusCode::BAD_GATEWAY);

    let _ = shutdown_tx.send(true);
    let _ = watcher_handle.await;

    // 4. Positive + negative tracing log verification
    let logs = String::from_utf8_lossy(&log_buf.lock().unwrap()).into_owned();
    assert!(!logs.trim().is_empty(), "tracing log capture must be non-empty");
    for expected in [
        "http_request",
        "fnn node_health check failed",
        "starting guarded circular reverse rebalance",
        "completed guarded circular reverse rebalance",
        "guarded circular reverse rebalance failed",
        "auto_rebalancer reverse rebalance failed",
    ] {
        assert!(
            logs.contains(expected),
            "expected positive log event '{expected}' in captured logs:\n{logs}"
        );
    }
    for forbidden in [
        salt_secret.as_str(),
        seller_tok_secret.as_str(),
        persisted.seller_token_hash.as_str(),
        "leak_attempt_xyz",
        "leak_salt_123456789012",
        "0x99887766",
        "0xabcd1234",
        "rpcuser",
        "rpcpass",
        "auth_leak_999",
        "header_tok_888",
    ] {
        assert!(
            !logs.contains(forbidden),
            "secret '{forbidden}' leaked into tracing logs:\n{logs}"
        );
    }
}

#[tokio::test]
async fn telemetry_rate_limiter_enforces_429_and_live_offline_status_precedence() {
    let udt = default_udt();
    let trio = MockFiberTrio::spawn(udt.clone()).await;
    let temp = TempDirGuard::new("story52_tel_ratelimit");
    let cfg = Arc::new(AppConfig::from_map(&base_env(temp.path(), &trio, "auto")).unwrap());
    let repo: Arc<dyn DropRepository> =
        Arc::new(SqliteDropRepository::connect(&cfg.database_url).await.unwrap());
    let local_store = Arc::new(LocalBlobStore::new(&cfg.local_storage_dir));
    local_store.ensure_root_dir().await.unwrap();
    let store: Arc<dyn BlobStore> = local_store;
    let vault: Arc<dyn PreimageVault> = Arc::new(RamPreimageVault::new());
    let gw: Arc<dyn FiberGateway> = Arc::new(FnnRpcClient::from_app_config(&cfg).unwrap());
    let coordinator = Arc::new(DropStateCoordinator::new(
        Arc::clone(&repo),
        Arc::clone(&vault),
        false,
    ));
    let drop_service = Arc::new(DropService::new_with_coordinator(
        Arc::clone(&cfg),
        Arc::clone(&store),
        Arc::clone(&repo),
        Arc::clone(&gw),
        Arc::clone(&vault),
        coordinator,
    ));
    let app = build_router_with_services(
        Arc::clone(&cfg),
        Arc::clone(&store),
        Arc::clone(&repo),
        Arc::clone(&gw),
        Arc::clone(&vault),
    );

    // 1. Burst requests up to TELEMETRY_RATE_LIMIT_BURST from one dedicated IP succeed, then 429
    //    (loop a few extra requests in case slow localhost node_health polls refilled ~1 token).
    for idx in 0..TELEMETRY_RATE_LIMIT_BURST {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/dashboard/telemetry")
                    .header("x-forwarded-for", "198.51.100.77")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "burst request #{idx} should succeed");
    }

    let mut hit_429 = None;
    for _ in 0..8 {
        let (st, hdr, json) = read_http_json(
            app.clone()
                .oneshot(
                    Request::builder()
                        .uri("/api/dashboard/telemetry")
                        .header("x-forwarded-for", "198.51.100.77")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        if st == StatusCode::TOO_MANY_REQUESTS {
            hit_429 = Some((hdr, json));
            break;
        }
        assert_eq!(st, StatusCode::OK);
    }
    let (hdr_429, json_429) = hit_429.expect("expected 429 RATE_LIMITED after saturating burst");
    assert_eq!(hdr_429.get(header::RETRY_AFTER).unwrap(), "5");
    assert_eq!(hdr_429.get(header::CACHE_CONTROL).unwrap(), "no-store");
    assert_eq!(json_429["error"]["code"], "RATE_LIMITED");

    // Distinct client IP remains unaffected by 198.51.100.77 saturation
    let other_ip_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/dashboard/telemetry")
                .header("x-forwarded-for", "198.51.100.78")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(other_ip_resp.status(), StatusCode::OK);

    // 2. Stale persisted "Rebalanced +..." status must not mask live Buyer offline state
    repo.update_rebalance_status("Rebalanced +1000000 base UDT", Some(1_700_000_000), 1_700_000_000)
        .await
        .unwrap();
    trio.state
        .lock()
        .unwrap()
        .behavior_mut(TrioRole::Buyer)
        .list_channels_error = Some("buyer rpc down".to_string());

    let (st_off, _, json_off) = read_http_json(
        app.oneshot(
            Request::builder()
                .uri("/api/dashboard/telemetry")
                .header("x-forwarded-for", "198.51.100.79")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(st_off, StatusCode::OK);
    assert_eq!(json_off["rebalancer_status"], "Idle (Buyer Offline)");

    // Manual mode with non-Idle persisted status also surfaces live Buyer offline instead of stale Rebalanced
    let manual_tel = TelemetryService::new(
        Arc::clone(&gw),
        Arc::clone(&repo),
        Arc::clone(drop_service.rebalance_lock()),
        RebalancerMode::Manual,
    );
    assert_eq!(
        manual_tel.snapshot().await.unwrap().rebalancer_status,
        "Manual (Buyer Offline)"
    );
}

#[tokio::test]
async fn seeded_stale_running_status_cleared_on_live_binary_startup_and_shutdown_drain() {
    let udt = default_udt();
    let trio = MockFiberTrio::spawn(udt).await;
    let tmp = TempDirGuard::new("story52_stale_running");
    let env = base_env(tmp.path(), &trio, "manual");
    let cfg = AppConfig::from_map(&env).unwrap();

    // Seed stale "Running" status into SQLite BEFORE spawning binary (simulates hard crash recovery)
    let seed_repo = SqliteDropRepository::connect(&cfg.database_url).await.unwrap();
    seed_repo
        .update_rebalance_status("Running", None, 1_700_000_000)
        .await
        .unwrap();
    drop(seed_repo);

    let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bind_addr = format!("127.0.0.1:{}", probe.local_addr().unwrap().port());
    drop(probe);

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_kagidrop-api"));
    for (k, v) in &env {
        cmd.env(k, v);
    }
    cmd.env("BIND_ADDR", &bind_addr)
        .stdout(Stdio::from(
            std::fs::File::create(tmp.path().join("stdout.log")).unwrap(),
        ))
        .stderr(Stdio::from(
            std::fs::File::create(tmp.path().join("stderr.log")).unwrap(),
        ));

    let mut child_guard = ChildKillGuard(Some(cmd.spawn().expect("spawn binary")));
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://{bind_addr}");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    loop {
        if let Ok(resp) = http.get(format!("{base}/api/dashboard/telemetry")).send().await
            && resp.status() == reqwest::StatusCode::OK
        {
            let json: Value = resp.json().await.unwrap();
            assert_eq!(
                json["rebalancer_status"], "Manual (Idle)",
                "startup must clear seeded 'Running' status before serving HTTP"
            );
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "binary failed to become ready");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    #[cfg(unix)]
    {
        let mut child = child_guard.0.take().unwrap();
        let pid_str = child.id().to_string();
        let kill_status = Command::new("kill")
            .args(["-TERM", &pid_str])
            .status()
            .expect("send SIGTERM via kill");
        assert!(kill_status.success(), "kill -TERM failed");
        let exit = tokio::time::timeout(Duration::from_secs(6), async move {
            loop {
                if let Some(st) = child.try_wait().unwrap() {
                    return st;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("binary did not exit cleanly after SIGTERM");
        assert!(exit.success(), "binary exited non-zero after SIGTERM: {exit:?}");
    }
    #[cfg(not(unix))]
    {
        child_guard.stop_and_wait();
    }
}

#[tokio::test]
async fn join_workers_with_timeout_drains_cleanly_and_aborts_stuck_workers() {
    let udt = default_udt();
    let trio = MockFiberTrio::spawn(udt.clone()).await;
    {
        let mut st = trio.state.lock().unwrap();
        st.ch_buyer_lsp.side_a_local = 400_000_000_000;
        st.ch_buyer_lsp.side_b_local = 1_600_000_000_000;
    }
    let tmp = TempDirGuard::new("story52_join_workers");
    let cfg = Arc::new(AppConfig::from_map(&base_env(tmp.path(), &trio, "manual")).unwrap());
    let repo: Arc<dyn DropRepository> =
        Arc::new(SqliteDropRepository::connect(&cfg.database_url).await.unwrap());
    let gw: Arc<dyn FiberGateway> = Arc::new(FnnRpcClient::from_app_config(&cfg).unwrap());
    let lock = Arc::new(RwLock::new(()));
    let tel = TelemetryService::new(gw, Arc::clone(&repo), lock, RebalancerMode::Manual);

    // 1. Clean drain awaits quick workers + tracked manual reset task
    let (_tx, mut rx) = watch::channel(false);
    let clean_worker = tokio::spawn(async move {
        let _ = rx.changed().await;
    });
    let reset_res = tel.execute_manual_reset_channels().await.unwrap();
    assert_eq!(reset_res.rebalanced_base, "800000000000");

    let _ = _tx.send(true);
    let drained_clean =
        join_workers_with_timeout(vec![clean_worker], &tel, Duration::from_secs(2)).await;
    assert!(drained_clean, "clean shutdown must complete within timeout");

    // 2. Stuck worker exceeding shutdown budget is aborted without hanging caller
    let stuck_worker = tokio::spawn(std::future::pending::<()>());
    let stuck_abort = stuck_worker.abort_handle();
    let started = Instant::now();
    let drained_stuck =
        join_workers_with_timeout(vec![stuck_worker], &tel, Duration::from_millis(80)).await;
    assert!(!drained_stuck, "stuck worker must report timeout");
    assert!(started.elapsed() < Duration::from_millis(500));
    tokio::task::yield_now().await;
    assert!(stuck_abort.is_finished(), "timed-out worker handle must be aborted");
}

#[tokio::test]
async fn contended_demo_timeout_and_auto_rebalancer_preserve_lock_exclusivity() {
    struct GatedRebalanceGateway {
        inner: Arc<dyn FiberGateway>,
        rebalance_active: Arc<AtomicBool>,
        rebalance_started: Arc<Notify>,
        rebalance_release: Arc<Notify>,
        cancel_while_rebalancing: Arc<AtomicBool>,
    }

    #[async_trait]
    impl FiberGateway for GatedRebalanceGateway {
        async fn seller_new_hold_invoice(
            &self,
            params: HoldInvoiceParams,
        ) -> Result<HoldInvoiceCreated, DomainError> {
            self.inner.seller_new_hold_invoice(params).await
        }
        async fn seller_get_invoice(&self, payment_hash: &str) -> Result<InvoiceState, DomainError> {
            self.inner.seller_get_invoice(payment_hash).await
        }
        async fn seller_settle_invoice(
            &self,
            payment_hash: &str,
            preimage: &Zeroizing<[u8; 32]>,
        ) -> Result<(), DomainError> {
            self.inner.seller_settle_invoice(payment_hash, preimage).await
        }
        async fn seller_cancel_invoice(&self, payment_hash: &str) -> Result<(), DomainError> {
            if self.rebalance_active.load(Ordering::SeqCst) {
                self.cancel_while_rebalancing.store(true, Ordering::SeqCst);
            }
            self.inner.seller_cancel_invoice(payment_hash).await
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
        async fn buyer_get_payment(&self, payment_hash: &str) -> Result<PaymentResult, DomainError> {
            self.inner.buyer_get_payment(payment_hash).await
        }
        async fn node_health(&self) -> Vec<NodeHealth> {
            self.inner.node_health().await
        }
        async fn execute_reverse_rebalance(&self, amount_udt_base: u64) -> Result<(), DomainError> {
            self.rebalance_active.store(true, Ordering::SeqCst);
            self.rebalance_started.notify_one();
            self.rebalance_release.notified().await;
            let res = self.inner.execute_reverse_rebalance(amount_udt_base).await;
            self.rebalance_active.store(false, Ordering::SeqCst);
            res
        }
    }

    let udt = default_udt();
    let trio = MockFiberTrio::spawn(udt).await;
    {
        let mut st = trio.state.lock().unwrap();
        st.ch_buyer_lsp.side_a_local = 400_000_000_000; // 20% (< 25%) triggers AutoRebalancer
        st.ch_buyer_lsp.side_b_local = 1_600_000_000_000;
    }

    let temp = TempDirGuard::new("story52_contended_timeout");
    let cfg = Arc::new(AppConfig::from_map(&base_env(temp.path(), &trio, "auto")).unwrap());
    let repo: Arc<dyn DropRepository> =
        Arc::new(SqliteDropRepository::connect(&cfg.database_url).await.unwrap());
    let local_store = Arc::new(LocalBlobStore::new(&cfg.local_storage_dir));
    local_store.ensure_root_dir().await.unwrap();
    let store: Arc<dyn BlobStore> = local_store;
    let vault: Arc<dyn PreimageVault> = Arc::new(RamPreimageVault::new());
    let inner_gw: Arc<dyn FiberGateway> = Arc::new(FnnRpcClient::from_app_config(&cfg).unwrap());
    let rebalance_active = Arc::new(AtomicBool::new(false));
    let rebalance_started = Arc::new(Notify::new());
    let rebalance_release = Arc::new(Notify::new());
    let cancel_while_rebalancing = Arc::new(AtomicBool::new(false));
    let gw: Arc<dyn FiberGateway> = Arc::new(GatedRebalanceGateway {
        inner: inner_gw,
        rebalance_active: Arc::clone(&rebalance_active),
        rebalance_started: Arc::clone(&rebalance_started),
        rebalance_release: Arc::clone(&rebalance_release),
        cancel_while_rebalancing: Arc::clone(&cancel_while_rebalancing),
    });

    let rebalance_lock = Arc::new(RwLock::new(()));
    let coordinator = Arc::new(
        DropStateCoordinator::new(Arc::clone(&repo), Arc::clone(&vault), false)
            .with_demo_registry(Arc::new(DemoDropRegistry::default())),
    );
    let drop_service = Arc::new(
        DropService::new_with_coordinator(
            Arc::clone(&cfg),
            Arc::clone(&store),
            Arc::clone(&repo),
            Arc::clone(&gw),
            Arc::clone(&vault),
            Arc::clone(&coordinator),
        )
        .with_rebalance_lock(Arc::clone(&rebalance_lock))
        .with_demo_timeout_hold_duration(Duration::from_millis(120))
        .with_demo_timeout_overall_deadline(Duration::from_secs(10)),
    );
    let watcher = SettlementWatcher::new(
        Arc::clone(&cfg),
        Arc::clone(&repo),
        Arc::clone(&gw),
        Arc::clone(&vault),
        Arc::clone(&coordinator),
    );

    let permit = drop_service.try_acquire_attestation_permit().unwrap();
    let created = drop_service
        .create_drop_with_permit(
            permit,
            CreateDropInput {
                filename: "contended-demo.png".to_string(),
                plaintext_buf: Zeroizing::new(make_sample_png_bytes()),
                net_udt_base: 50_000_000,
                is_demo: true,
            },
        )
        .await
        .unwrap();

    let (_shutdown_tx, shutdown_rx) = watch::channel(false);
    let mut rebalancer = AutoRebalancer::new(
        Arc::clone(&gw),
        Arc::clone(&repo),
        Arc::clone(&rebalance_lock),
        Arc::clone(coordinator.transition_notifier()),
        RebalancerMode::Auto,
        shutdown_rx,
    );

    // 1. Trigger demo_timeout and promote drop Pending -> Held so simulation is holding rebalance_read
    let out = drop_service.demo_timeout(created.drop_id.as_str()).await.unwrap();
    assert_eq!(out.status, "SimulatingTimeout");
    watcher.tick_once(current_unix_secs()).await.unwrap();
    assert_eq!(
        repo.get_drop(&created.drop_id).await.unwrap().unwrap().status,
        DropStatus::Held
    );

    // 2. Contend lifecycle_lock briefly while spawning AutoRebalancer:
    //    when simulation drops rebalance_read to wait for lifecycle_lock, AutoRebalancer acquires
    //    rebalance_lock.write(). Holding rebalance_release past REBALANCE_READ_LOCK_TIMEOUT (2s)
    //    must cause demo_timeout + compensation to fail closed WITHOUT calling seller_cancel_invoice unlocked.
    let held_lifecycle = coordinator.acquire_lifecycle_lock(&created.drop_id).await;
    let reb_handle = tokio::spawn(async move {
        rebalancer.check_and_rebalance_once().await;
    });
    rebalance_started.notified().await;
    drop(held_lifecycle);

    // Wait until demo_timeout + compensation (2s + 2s REBALANCE_READ_LOCK_TIMEOUT) finish failing closed
    // by observing K purged from PreimageVault while execute_reverse_rebalance is STILL active!
    let vault_dl = tokio::time::Instant::now() + Duration::from_secs(6);
    while vault.get(&created.drop_id).await.is_some()
        || vault.is_withhold_settle(&created.drop_id).await
    {
        assert!(
            tokio::time::Instant::now() < vault_dl,
            "expected contended demo-timeout compensation to purge K and clear withhold without cancelling unlocked"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        !cancel_while_rebalancing.load(Ordering::SeqCst),
        "demo-timeout MUST NOT call seller_cancel_invoice unlocked while AutoRebalancer holds rebalance_lock.write()"
    );
    assert!(rebalance_active.load(Ordering::SeqCst));

    // 3. Release AutoRebalancer and let SettlementWatcher cancel the orphaned Held drop cleanly
    rebalance_release.notify_one();
    reb_handle.await.unwrap();
    watcher.tick_once(current_unix_secs()).await.unwrap();
    let final_rec = repo.get_drop(&created.drop_id).await.unwrap().unwrap();
    assert_eq!(final_rec.status, DropStatus::Cancelled);
    assert_eq!(
        repo.get_telemetry_counters().await.unwrap().auto_refunds_count,
        1
    );
}
