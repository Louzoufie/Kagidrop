mod common;

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ed25519_dalek::SigningKey;
use serde_json::Value;
use sqlx::Row;
use tokio::net::TcpListener;
use zeroize::Zeroizing;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use common::{
    INITIAL_DIRECTIONAL_UDT_BASE, MockFiberTrio, TempDirGuard, channel_local_balance,
    direct_list_channels, expected_fee_base, next_sse_frame,
};
use kagidrop_api::adapters::sqlite::SqliteDropRepository;
use kagidrop_api::application::config::{
    AppConfig, ConfigError, EXAMPLE_R2_ACCESS_KEY_ID, EXAMPLE_R2_SECRET_ACCESS_KEY,
    EXAMPLE_WORKER_PRIVKEY_HEX,
};
use kagidrop_api::domain::attest::verify_manifest_signature;
use kagidrop_api::domain::crypto::{decode_salt_b64url, decrypt_blob_for_verification, sha256_hex};
use kagidrop_api::domain::models::{AttestationManifest, UdtTypeScript};

const PRODUCTION_NON_EXAMPLE_PRIVKEY_HEX: &str =
    "4242424242424242424242424242424242424242424242424242424242424242";
const MAX_API_VMHWM_BYTES: u64 = 2_560 * 1024 * 1024; // 2,560 MiB (2.5 GiB container cap)
const SIMULATED_CADDY_CLIENT_IP: &str = "203.0.113.42";

fn default_udt() -> UdtTypeScript {
    UdtTypeScript {
        code_hash: format!("0x{}", "00".repeat(32)),
        hash_type: "type".to_string(),
        args: "0x".to_string(),
    }
}

fn production_pubkey_hex() -> String {
    let mut seed = [0u8; 32];
    hex::decode_to_slice(PRODUCTION_NON_EXAMPLE_PRIVKEY_HEX, &mut seed).expect("valid seed hex");
    let signing = SigningKey::from_bytes(&seed);
    hex::encode(signing.verifying_key().to_bytes())
}

fn build_stored_zip_with_sentinel(entry_name: &str, sentinel: &str) -> Vec<u8> {
    let cursor = std::io::Cursor::new(Vec::new());
    let mut writer = ZipWriter::new(cursor);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    writer.start_file(entry_name, opts).expect("start zip entry");
    writer
        .write_all(sentinel.as_bytes())
        .expect("write zip sentinel");
    writer.finish().expect("finish zip").into_inner()
}

fn parse_env_template(raw: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            map.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    map
}

struct SpawnedApiBinary {
    child: Option<Child>,
    stdout_thread: Option<JoinHandle<Vec<u8>>>,
    stderr_thread: Option<JoinHandle<Vec<u8>>>,
}

impl SpawnedApiBinary {
    fn spawn(envs: &HashMap<String, String>) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_kagidrop-api"));
        cmd.envs(envs)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().expect("spawn kagidrop-api binary");

        let mut stdout = child.stdout.take().expect("piped stdout");
        let mut stderr = child.stderr.take().expect("piped stderr");

        let stdout_thread = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stdout.read_to_end(&mut buf);
            buf
        });
        let stderr_thread = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stderr.read_to_end(&mut buf);
            buf
        });

        Self {
            child: Some(child),
            stdout_thread: Some(stdout_thread),
            stderr_thread: Some(stderr_thread),
        }
    }

    fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    fn wait_exit_collecting(mut self) -> (std::process::ExitStatus, String, String) {
        let mut child = self.child.take().expect("child already consumed");
        let status = child.wait().expect("wait for kagidrop-api exit");
        let stdout_bytes = self
            .stdout_thread
            .take()
            .expect("stdout thread")
            .join()
            .unwrap_or_default();
        let stderr_bytes = self
            .stderr_thread
            .take()
            .expect("stderr thread")
            .join()
            .unwrap_or_default();
        (
            status,
            String::from_utf8_lossy(&stdout_bytes).into_owned(),
            String::from_utf8_lossy(&stderr_bytes).into_owned(),
        )
    }

    fn stop_and_collect(&mut self) -> (String, String) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        let stdout_bytes = self
            .stdout_thread
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        let stderr_bytes = self
            .stderr_thread
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        (
            String::from_utf8_lossy(&stdout_bytes).into_owned(),
            String::from_utf8_lossy(&stderr_bytes).into_owned(),
        )
    }
}

impl Drop for SpawnedApiBinary {
    fn drop(&mut self) {
        let _ = self.stop_and_collect();
    }
}

fn parse_proc_status_vm_hwm_bytes(status_text: &str) -> Option<u64> {
    for line in status_text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("VmHWM:") {
            let kb_str = rest.trim().strip_suffix("kB")?.trim();
            let kb = kb_str.parse::<u64>().ok()?;
            return kb.checked_mul(1024);
        }
    }
    None
}

fn collect_files_recursive(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files_recursive(&path, out);
        } else {
            out.push(path);
        }
    }
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn proc_status_vm_hwm_parser_handles_linux_proc_format_and_2560mib_cap() {
    let sample = "Name:\tkagidrop-api\nVmPeak:\t  210000 kB\nVmHWM:\t  131072 kB\nVmRSS:\t  120000 kB\n";
    let parsed = parse_proc_status_vm_hwm_bytes(sample).expect("parse VmHWM");
    assert_eq!(parsed, 131_072 * 1024);
    assert!(parsed > 0 && parsed <= MAX_API_VMHWM_BYTES);

    let missing = "Name:\tkagidrop-api\nVmRSS:\t 1024 kB\n";
    assert_eq!(parse_proc_status_vm_hwm_bytes(missing), None);
}

#[tokio::test]
async fn production_mode_rejects_committed_example_placeholders_and_env_templates() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();

    // 1. Committed .env.example & .env.vps.example must NEVER pass KAGIDROP_ENV=production unmodified
    let mut dev_template =
        parse_env_template(&std::fs::read_to_string(repo_root.join(".env.example")).unwrap());
    dev_template.insert("KAGIDROP_ENV".to_string(), "production".to_string());
    assert!(matches!(
        AppConfig::from_map(&dev_template),
        Err(ConfigError::Invalid {
            key: "WORKER_ED25519_PRIVKEY",
            ..
        })
    ));

    let vps_template =
        parse_env_template(&std::fs::read_to_string(repo_root.join(".env.vps.example")).unwrap());
    assert!(AppConfig::from_map(&vps_template).is_err());

    // 2. Compiled binary rejects EXAMPLE_WORKER_PRIVKEY_HEX when KAGIDROP_ENV=production
    let tmp = TempDirGuard::new("story54_prod_reject");
    let example_pub = {
        let mut seed = [0u8; 32];
        hex::decode_to_slice(EXAMPLE_WORKER_PRIVKEY_HEX, &mut seed).unwrap();
        hex::encode(SigningKey::from_bytes(&seed).verifying_key().to_bytes())
    };
    let db_url = format!(
        "sqlite://{}?mode=rwc",
        tmp.path().join("reject.db").to_string_lossy().replace('\\', "/")
    );
    let base_bad_key = HashMap::from([
        ("KAGIDROP_ENV".to_string(), "production".to_string()),
        ("BIND_ADDR".to_string(), "127.0.0.1:0".to_string()),
        ("FIBER_NETWORK_CURRENCY".to_string(), "Fibt".to_string()),
        (
            "WORKER_ED25519_PRIVKEY".to_string(),
            EXAMPLE_WORKER_PRIVKEY_HEX.to_string(),
        ),
        ("EXPECTED_WORKER_PUBKEY_ED25519".to_string(), example_pub),
        ("STORAGE_BACKEND".to_string(), "local".to_string()),
        (
            "LOCAL_STORAGE_DIR".to_string(),
            tmp.path().join("blobs").to_string_lossy().to_string(),
        ),
        ("DATABASE_URL".to_string(), db_url.clone()),
    ]);
    let (status_key, _stdout_key, stderr_key) =
        SpawnedApiBinary::spawn(&base_bad_key).wait_exit_collecting();
    assert!(!status_key.success(), "production binary must abort on example privkey");
    assert!(
        stderr_key.contains("placeholder private key is forbidden when KAGIDROP_ENV=production"),
        "unexpected stderr on example privkey rejection: {stderr_key}"
    );

    // 3. Compiled binary rejects EXAMPLE_R2_ACCESS_KEY_ID when KAGIDROP_ENV=production & STORAGE_BACKEND=r2
    let bad_r2 = HashMap::from([
        ("KAGIDROP_ENV".to_string(), "production".to_string()),
        ("BIND_ADDR".to_string(), "127.0.0.1:0".to_string()),
        ("FIBER_NETWORK_CURRENCY".to_string(), "Fibt".to_string()),
        (
            "WORKER_ED25519_PRIVKEY".to_string(),
            PRODUCTION_NON_EXAMPLE_PRIVKEY_HEX.to_string(),
        ),
        (
            "EXPECTED_WORKER_PUBKEY_ED25519".to_string(),
            production_pubkey_hex(),
        ),
        ("STORAGE_BACKEND".to_string(), "r2".to_string()),
        ("R2_BUCKET".to_string(), "kagidrop-prod".to_string()),
        (
            "R2_ENDPOINT".to_string(),
            "https://example.r2.cloudflarestorage.com".to_string(),
        ),
        (
            "R2_PUBLIC_ORIGIN".to_string(),
            "https://blobs.demo.kagidrop.app".to_string(),
        ),
        (
            "R2_ACCESS_KEY_ID".to_string(),
            EXAMPLE_R2_ACCESS_KEY_ID.to_string(),
        ),
        (
            "R2_SECRET_ACCESS_KEY".to_string(),
            EXAMPLE_R2_SECRET_ACCESS_KEY.to_string(),
        ),
        ("DATABASE_URL".to_string(), db_url),
    ]);
    let (status_r2, _stdout_r2, stderr_r2) =
        SpawnedApiBinary::spawn(&bad_r2).wait_exit_collecting();
    assert!(!status_r2.success(), "production binary must abort on example R2 key");
    assert!(
        stderr_r2.contains("placeholder R2 access key is forbidden when KAGIDROP_ENV=production"),
        "unexpected stderr on example R2 rejection: {stderr_r2}"
    );
}

#[tokio::test]
async fn live_production_binary_passes_15_of_15_stress_rebalance_demo_timeout_sm2_sm3_sm4_and_envelope() {
    let udt = default_udt();
    let trio = MockFiberTrio::spawn(udt.clone()).await;
    trio.state.lock().unwrap().set_allow_settle(true);

    let tmp = TempDirGuard::new("story54_prod_e2e");
    let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bind_addr = format!("127.0.0.1:{}", probe.local_addr().unwrap().port());
    drop(probe);

    let pubkey_hex = production_pubkey_hex();
    let db_path = tmp.path().join("kagidrop.db");
    let db_url = format!(
        "sqlite://{}?mode=rwc",
        db_path.to_string_lossy().replace('\\', "/")
    );
    let blobs_dir = tmp.path().join("blobs");

    let env_map = HashMap::from([
        ("KAGIDROP_ENV".to_string(), "production".to_string()),
        ("BIND_ADDR".to_string(), bind_addr.clone()),
        ("FIBER_NETWORK_CURRENCY".to_string(), "Fibt".to_string()),
        (
            "WORKER_ED25519_PRIVKEY".to_string(),
            PRODUCTION_NON_EXAMPLE_PRIVKEY_HEX.to_string(),
        ),
        ("EXPECTED_WORKER_PUBKEY_ED25519".to_string(), pubkey_hex.clone()),
        ("STORAGE_BACKEND".to_string(), "local".to_string()),
        (
            "LOCAL_STORAGE_DIR".to_string(),
            blobs_dir.to_string_lossy().to_string(),
        ),
        ("DATABASE_URL".to_string(), db_url.clone()),
        ("FNN_BUYER_RPC_URL".to_string(), trio.buyer_url.clone()),
        ("FNN_LSP_RPC_URL".to_string(), trio.lsp_url.clone()),
        ("FNN_SELLER_RPC_URL".to_string(), trio.seller_url.clone()),
        (
            "UDT_TYPE_SCRIPT_JSON".to_string(),
            serde_json::to_string(&udt).unwrap(),
        ),
        ("REBALANCER_MODE".to_string(), "auto".to_string()),
        ("DEMO_BOOTSTRAPPER_ENABLED".to_string(), "true".to_string()),
        ("RATE_LIMIT_DROPS_PER_MIN".to_string(), "120".to_string()),
        ("RATE_LIMIT_DROPS_BURST".to_string(), "30".to_string()),
        ("RATE_LIMIT_DEMO_PAY_PER_MIN".to_string(), "120".to_string()),
        ("RATE_LIMIT_DEMO_PAY_BURST".to_string(), "30".to_string()),
        ("RUST_LOG".to_string(), "info".to_string()),
    ]);

    let mut api_proc = SpawnedApiBinary::spawn(&env_map);
    let base_url = format!("http://{bind_addr}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. Wait until HTTP /api/config is ready AND DemoBootstrapper seeds 2 active slots
    let ready_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(resp) = http.get(format!("{base_url}/api/config")).send().await
            && resp.status() == reqwest::StatusCode::OK
        {
            let cfg_json: Value = resp.json().await.unwrap();
            assert_eq!(cfg_json["network_currency"], "Fibt");
            assert_eq!(cfg_json["rebalancer_mode"], "auto");
            break;
        }
        assert!(
            tokio::time::Instant::now() < ready_deadline,
            "production kagidrop-api failed to become ready"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    let seed_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let resp = http.get(format!("{base_url}/api/demo-drops")).send().await.unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let body: Value = resp.json().await.unwrap();
        if body["drops"].as_array().is_some_and(|a| a.len() == 2) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < seed_deadline,
            "DemoBootstrapper failed to seed 2 active slots within 10s"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    // 2. Execute 15/15 consecutive drops at 95,000.00 UDT via simulated Caddy X-Forwarded-For IP
    let net_udt_base: u64 = 95_000_000_000;
    let per_drop_fee = expected_fee_base(net_udt_base);
    assert_eq!(per_drop_fee, 1_425_000_000);
    assert!(u128::from(net_udt_base + per_drop_fee) * 15 > u128::from(INITIAL_DIRECTIONAL_UDT_BASE));

    let mut sentinels = Vec::with_capacity(15);
    let mut salts = Vec::with_capacity(15);
    let mut seller_tokens = Vec::with_capacity(15);
    let mut settled_preimages = Vec::with_capacity(15);
    let mut captured_public_http_bodies = Vec::new();
    let mut captured_pre_settle_sse = Vec::new();

    for idx in 0..15usize {
        let sentinel = format!("KAGIDROP_RUST_SM4_SENTINEL_{idx:02}_ENDTOEND");
        let zip_bytes = build_stored_zip_with_sentinel("payload.txt", &sentinel);
        sentinels.push(sentinel);

        let boundary = format!("----kagidrop54stress{idx:02}");
        let mut multipart = Vec::new();
        multipart.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"net_udt_base\"\r\n\r\n{net_udt_base}\r\n"
            )
            .as_bytes(),
        );
        multipart.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"stress-{idx:02}.zip\"\r\nContent-Type: application/zip\r\n\r\n"
            )
            .as_bytes(),
        );
        multipart.extend_from_slice(&zip_bytes);
        multipart.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

        let create_resp = http
            .post(format!("{base_url}/api/drops"))
            .header("x-forwarded-for", SIMULATED_CADDY_CLIENT_IP)
            .header("content-type", format!("multipart/form-data; boundary={boundary}"))
            .body(multipart)
            .send()
            .await
            .unwrap();
        assert_eq!(
            create_resp.status(),
            reqwest::StatusCode::CREATED,
            "drop #{idx} POST /api/drops failed"
        );
        let created: Value = create_resp.json().await.unwrap();
        let drop_id = created["drop_id"].as_str().unwrap().to_string();
        let salt_b64url = created["salt_b64url"].as_str().unwrap().to_string();
        let seller_token = created["seller_token"].as_str().unwrap().to_string();
        salts.push(salt_b64url.clone());
        seller_tokens.push(seller_token);

        let meta_resp = http
            .get(format!("{base_url}/api/drops/{drop_id}"))
            .send()
            .await
            .unwrap();
        assert_eq!(meta_resp.status(), reqwest::StatusCode::OK);
        let meta_text = meta_resp.text().await.unwrap();
        captured_public_http_bodies.push(meta_text.clone());
        let meta_json: Value = serde_json::from_str(&meta_text).unwrap();
        assert!(meta_json["settled_preimage_hex"].is_null());
        assert_eq!(meta_json["fee_base"], per_drop_fee.to_string());

        let manifest: AttestationManifest =
            serde_json::from_value(meta_json["manifest"].clone()).unwrap();
        verify_manifest_signature(&manifest, &pubkey_hex).expect("Ed25519 JCS manifest verify");

        // Subscribe SSE before triggering demo-pay
        let mut sse_resp = http
            .get(format!("{base_url}/api/drops/{drop_id}/events"))
            .send()
            .await
            .unwrap();
        assert_eq!(sse_resp.status(), reqwest::StatusCode::OK);
        assert!(
            sse_resp
                .headers()
                .get("content-type")
                .unwrap()
                .to_str()
                .unwrap()
                .contains("text/event-stream")
        );
        let mut sse_buf = String::new();
        let initial_frame = next_sse_frame(&mut sse_resp, &mut sse_buf, Duration::from_secs(3))
            .await
            .expect("initial Pending SSE frame");
        assert_eq!(initial_frame.event, "status");
        captured_pre_settle_sse.push(initial_frame.data);

        let pay_resp = http
            .post(format!("{base_url}/api/drops/{drop_id}/demo-pay"))
            .header("x-forwarded-for", SIMULATED_CADDY_CLIENT_IP)
            .body("{}")
            .send()
            .await
            .unwrap();
        assert_eq!(
            pay_resp.status(),
            reqwest::StatusCode::ACCEPTED,
            "drop #{idx} demo-pay must not be rate-limited or liquidity-exhausted"
        );

        let preimage_hex;
        loop {
            let frame = next_sse_frame(&mut sse_resp, &mut sse_buf, Duration::from_secs(5))
                .await
                .expect("SSE status frame");
            if frame.event != "status" {
                continue;
            }
            let ev: Value = serde_json::from_str(&frame.data).unwrap();
            match ev["status"].as_str().unwrap() {
                "Pending" | "Held" => {
                    assert!(ev["preimage_hex"].is_null());
                    captured_pre_settle_sse.push(frame.data);
                }
                "Settled" => {
                    preimage_hex = ev["preimage_hex"].as_str().unwrap().to_string();
                    break;
                }
                other => panic!("unexpected SSE status '{other}' on drop #{idx}"),
            }
        }
        settled_preimages.push(preimage_hex.clone());

        let ct_path = meta_json["ciphertext_url"].as_str().unwrap();
        let ct_resp = http.get(format!("{base_url}{ct_path}")).send().await.unwrap();
        assert_eq!(ct_resp.status(), reqwest::StatusCode::OK);
        let ct_bytes = ct_resp.bytes().await.unwrap();
        assert_eq!(sha256_hex(&ct_bytes), manifest.ciphertext_sha256);

        let mut k_arr = [0u8; 32];
        hex::decode_to_slice(&preimage_hex, &mut k_arr).unwrap();
        let salt_arr = decode_salt_b64url(&salt_b64url).unwrap();
        let decrypted =
            decrypt_blob_for_verification(&ct_bytes, &k_arr, &salt_arr).expect("decrypt drop");
        assert_eq!(sha256_hex(&decrypted), manifest.plaintext_sha256);
        assert_eq!(&*decrypted, zip_bytes.as_slice());

        // Wait for reactive AutoRebalancer after drops #6 (idx=5) and #14 (idx=13)
        if matches!(idx, 5 | 13) {
            let rebal_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            loop {
                let tel: Value = http
                    .get(format!("{base_url}/api/dashboard/telemetry"))
                    .send()
                    .await
                    .unwrap()
                    .json()
                    .await
                    .unwrap();
                if tel["nodes"][0]["local_balance_base"].as_str() == Some("1200000000000")
                    && !tel["buyer_below_threshold"].as_bool().unwrap()
                {
                    break;
                }
                assert!(
                    tokio::time::Instant::now() < rebal_deadline,
                    "AutoRebalancer failed to restore Buyer to 60% after drop #{idx}: {tel}"
                );
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        }
    }

    // 3. Verify SM-2 telemetry fee isolation (exact 15 * 1_425_000_000, zero rebalance fees)
    let tel_mid_text = http
        .get(format!("{base_url}/api/dashboard/telemetry"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    captured_public_http_bodies.push(tel_mid_text.clone());
    let tel_mid: Value = serde_json::from_str(&tel_mid_text).unwrap();
    assert_eq!(
        tel_mid["kpis"]["cumulative_lsp_fees_base"],
        (15u64 * per_drop_fee).to_string()
    );
    assert_eq!(tel_mid["kpis"]["settled_drops"], 15);
    assert_eq!(tel_mid["kpis"]["auto_refunds_verified"], 0);
    assert_eq!(
        trio.state.lock().unwrap().captured_reverse_rebalances.len(),
        2
    );

    // 4. SM-3: Trigger demo-timeout on an active is_demo slot -> Held -> Cancelled <= 3s -> replenish back to 2
    let demo_list_before: Value = http
        .get(format!("{base_url}/api/demo-drops"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let target_demo = &demo_list_before["drops"][0];
    let target_demo_id = target_demo["drop_id"].as_str().unwrap().to_string();
    let cancelled_demo_salt = target_demo["salt_b64url"].as_str().unwrap().to_string();

    let buyer_balance_before: u64 = direct_list_channels(&http, &trio.buyer_url)
        .await
        .iter()
        .map(channel_local_balance)
        .sum();

    let mut timeout_sse = http
        .get(format!("{base_url}/api/drops/{target_demo_id}/events"))
        .send()
        .await
        .unwrap();
    assert_eq!(timeout_sse.status(), reqwest::StatusCode::OK);
    let mut timeout_sse_buf = String::new();
    let init_demo_frame =
        next_sse_frame(&mut timeout_sse, &mut timeout_sse_buf, Duration::from_secs(3))
            .await
            .expect("demo Pending frame");
    captured_pre_settle_sse.push(init_demo_frame.data);

    let timeout_resp = http
        .post(format!("{base_url}/api/drops/{target_demo_id}/demo-timeout"))
        .header("x-forwarded-for", SIMULATED_CADDY_CLIENT_IP)
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(timeout_resp.status(), reqwest::StatusCode::ACCEPTED);

    let mut held_at: Option<Instant> = None;
    let refund_elapsed;
    loop {
        let frame = next_sse_frame(&mut timeout_sse, &mut timeout_sse_buf, Duration::from_secs(6))
            .await
            .expect("demo-timeout SSE frame");
        if frame.event != "status" {
            continue;
        }
        captured_pre_settle_sse.push(frame.data.clone());
        let ev: Value = serde_json::from_str(&frame.data).unwrap();
        match ev["status"].as_str().unwrap() {
            "Held" => {
                if held_at.is_none() {
                    held_at = Some(Instant::now());
                }
            }
            "Cancelled" => {
                let start = held_at.expect("must observe Held before Cancelled");
                refund_elapsed = start.elapsed();
                assert!(ev["preimage_hex"].is_null());
                break;
            }
            "Pending" => {}
            other => panic!("unexpected demo-timeout status '{other}'"),
        }
    }
    assert!(
        refund_elapsed <= Duration::from_secs(3),
        "SM-3 Held -> Cancelled SLA violated: {:?}",
        refund_elapsed
    );

    let buyer_balance_after: u64 = direct_list_channels(&http, &trio.buyer_url)
        .await
        .iter()
        .map(channel_local_balance)
        .sum();
    assert_eq!(
        buyer_balance_after, buyer_balance_before,
        "100% Buyer UDT must be restored after demo-timeout cancel"
    );

    let tel_final_text = http
        .get(format!("{base_url}/api/dashboard/telemetry"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    captured_public_http_bodies.push(tel_final_text.clone());
    let tel_final: Value = serde_json::from_str(&tel_final_text).unwrap();
    assert_eq!(tel_final["kpis"]["auto_refunds_verified"], 1);
    assert_eq!(
        tel_final["kpis"]["cumulative_lsp_fees_base"],
        (15u64 * per_drop_fee).to_string()
    );

    // DemoBootstrapper replenishes back to 2 active Pending slots within <= 10s
    let replenish_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let resp = http.get(format!("{base_url}/api/demo-drops")).send().await.unwrap();
        let body: Value = resp.json().await.unwrap();
        let drops_arr = body["drops"].as_array().unwrap();
        let text = serde_json::to_string(&body).unwrap();
        assert!(
            !text.contains(&cancelled_demo_salt),
            "cancelled demo salt must not remain in GET /api/demo-drops"
        );
        if drops_arr.len() == 2 && drops_arr.iter().all(|d| d["status"] == "Pending") {
            break;
        }
        assert!(
            tokio::time::Instant::now() < replenish_deadline,
            "DemoBootstrapper failed to replenish back to 2 active slots within 10s: {body}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // 5. Linux VmHWM check while live production binary is running
    if cfg!(target_os = "linux")
        && let Some(pid) = api_proc.pid()
    {
        let status_text = std::fs::read_to_string(format!("/proc/{pid}/status"))
            .expect("read Linux /proc/<pid>/status");
        let vm_hwm_bytes =
            parse_proc_status_vm_hwm_bytes(&status_text).expect("VmHWM present on Linux");
        assert!(
            vm_hwm_bytes > 0 && vm_hwm_bytes <= MAX_API_VMHWM_BYTES,
            "VmHWM {vm_hwm_bytes} exceeds 2.5 GiB envelope ({MAX_API_VMHWM_BYTES})"
        );
    }

    // 6. Stop binary cleanly and run full SM-4 byte-scan across SQLite, blobs, HTTP/SSE, and JSON logs
    let (stdout_logs, stderr_logs) = api_proc.stop_and_collect();
    assert!(
        !stdout_logs.trim().is_empty(),
        "production kagidrop-api must emit structured JSON stdout logs"
    );
    for line in stdout_logs.lines().filter(|l| !l.trim().is_empty()) {
        let parsed: Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("invalid JSON log line ({e}): {line}"));
        assert!(parsed.is_object());
    }

    // Inspect SQLite tables (`drops`, `telemetry_counters`)
    let repo = SqliteDropRepository::connect(&db_url).await.unwrap();
    let drop_rows = sqlx::query(
        "SELECT drop_id, status, payment_hash, hold_invoice, seller_token_hash, manifest_json,
                preview_object_key, ciphertext_object_key, settled_preimage_hex
         FROM drops",
    )
    .fetch_all(repo.pool())
    .await
    .unwrap();
    assert!(drop_rows.len() >= 18, "expected 15 interactive + >=3 demo drops");
    for row in &drop_rows {
        let status: String = row.get("status");
        let preimage: Option<String> = row.get("settled_preimage_hex");
        if status == "Settled" {
            assert!(preimage.as_ref().is_some_and(|p| p.len() == 64));
        } else {
            assert!(
                preimage.is_none(),
                "SM-4 violation: non-Settled drop ({status}) persisted settled_preimage_hex"
            );
        }
        let manifest_json: String = row.get("manifest_json");
        let hold_invoice: String = row.get("hold_invoice");
        let seller_token_hash: String = row.get("seller_token_hash");
        for haystack in [manifest_json.as_bytes(), hold_invoice.as_bytes(), seller_token_hash.as_bytes()] {
            for s in &sentinels {
                assert!(!contains_subslice(haystack, s.as_bytes()), "sentinel leaked into SQLite");
            }
            for salt in salts.iter().chain(std::iter::once(&cancelled_demo_salt)) {
                assert!(!contains_subslice(haystack, salt.as_bytes()), "salt leaked into SQLite");
            }
            for tok in &seller_tokens {
                assert!(!contains_subslice(haystack, tok.as_bytes()), "seller_token leaked into SQLite");
            }
            assert!(
                !contains_subslice(haystack, PRODUCTION_NON_EXAMPLE_PRIVKEY_HEX.as_bytes()),
                "privkey leaked into SQLite"
            );
        }
    }

    let tel_row = sqlx::query(
        "SELECT cumulative_lsp_fees_base, settled_drops_count, auto_refunds_count, last_rebalance_status
         FROM telemetry_counters WHERE id = 1",
    )
    .fetch_one(repo.pool())
    .await
    .unwrap();
    let fees_db: String = tel_row.get("cumulative_lsp_fees_base");
    let settled_db: i64 = tel_row.get("settled_drops_count");
    let refunds_db: i64 = tel_row.get("auto_refunds_count");
    let rebal_status_db: String = tel_row.get("last_rebalance_status");
    assert_eq!(fees_db, (15u64 * per_drop_fee).to_string());
    assert_eq!(settled_db, 15);
    assert_eq!(refunds_db, 1);
    for tok in &seller_tokens {
        assert!(!rebal_status_db.contains(tok));
    }

    // Scan every file in LOCAL_STORAGE_DIR
    let mut blob_files = Vec::new();
    collect_files_recursive(&blobs_dir, &mut blob_files);
    assert!(!blob_files.is_empty(), "expected persisted encrypted/preview blobs");
    for blob_path in blob_files {
        let raw = std::fs::read(&blob_path).expect("read blob file");
        for s in &sentinels {
            assert!(
                !contains_subslice(&raw, s.as_bytes()),
                "SM-4 violation: plaintext sentinel found in {}",
                blob_path.display()
            );
        }
        for salt in salts.iter().chain(std::iter::once(&cancelled_demo_salt)) {
            assert!(!contains_subslice(&raw, salt.as_bytes()), "salt leaked in blob");
        }
        for tok in &seller_tokens {
            assert!(!contains_subslice(&raw, tok.as_bytes()), "seller_token leaked in blob");
        }
        for pre in &settled_preimages {
            assert!(!contains_subslice(&raw, pre.as_bytes()), "preimage leaked in blob");
        }
        assert!(
            !contains_subslice(&raw, PRODUCTION_NON_EXAMPLE_PRIVKEY_HEX.as_bytes()),
            "privkey leaked in blob"
        );
    }

    // Scan HTTP metadata, pre-settlement SSE, stdout logs, and stderr logs
    let all_text_surfaces: Vec<&str> = captured_public_http_bodies
        .iter()
        .map(String::as_str)
        .chain(captured_pre_settle_sse.iter().map(String::as_str))
        .chain([stdout_logs.as_str(), stderr_logs.as_str()])
        .collect();

    for surface in all_text_surfaces {
        for s in &sentinels {
            assert!(!surface.contains(s), "SM-4 leak: plaintext sentinel in output/logs");
        }
        for salt in salts.iter().chain(std::iter::once(&cancelled_demo_salt)) {
            assert!(!surface.contains(salt), "SM-4 leak: #s salt in output/logs");
        }
        for tok in &seller_tokens {
            assert!(!surface.contains(tok), "SM-4 leak: seller_token in output/logs");
        }
        for pre in &settled_preimages {
            assert!(!surface.contains(pre), "SM-4 leak: preimage K in output/logs");
        }
        assert!(
            !surface.contains(PRODUCTION_NON_EXAMPLE_PRIVKEY_HEX),
            "SM-4 leak: WORKER_ED25519_PRIVKEY in output/logs"
        );
    }

    // Explicit Zeroizing wrap check for test key hygiene
    let _zeroized_key = Zeroizing::new(PRODUCTION_NON_EXAMPLE_PRIVKEY_HEX.to_string());
}
