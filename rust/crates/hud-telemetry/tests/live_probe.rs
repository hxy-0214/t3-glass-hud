use hud_telemetry::caption::{caption_thread_ids, effort_for_model, model_display_name, t3_caption};
use hud_telemetry::connect::{dpapi_protect, dpapi_unprotect, ConnectClient};
use hud_telemetry::local::{codex_home, runtime_root, t3_home, HudSettings, LocalTelemetryReader};
use hud_telemetry::sqlite::lib_version;
use std::collections::HashMap;
use std::time::Instant;

#[test]
fn caption_and_model_parity() {
    assert_eq!(t3_caption("T3 Code (Nightly) v0.1.14"), "");
    assert_eq!(t3_caption("t3-glass-hud / Rust迁移 - T3 Code (Nightly)"), "t3-glass-hud / Rust迁移");
    let cands = vec![("tid1".into(), "Rust迁移".into(), "t3-glass-hud".into())];
    assert!(caption_thread_ids("t3-glass-hud / Rust迁移", &cands).contains("tid1"));
    assert!(caption_thread_ids("Antigravity: Rust迁移 - t3-glass-hud", &cands).contains("tid1"));

    let cat = HashMap::new();
    assert_eq!(model_display_name(Some("gpt-6.2-astra"), &cat).as_deref(), Some("GPT-6.2-Astra"));
    assert_eq!(model_display_name(Some("gemini-4-neon-high"), &cat).as_deref(), Some("Gemini 4 Neon"));
    assert_eq!(effort_for_model(Some("gemini-4-neon-high"), &[(Some("gemini-4-neon-high"), None)]), Some("High"));
}

#[test]
fn dpapi_roundtrip_exact() {
    let ent = b"t3-glass-hud:https://example.invalid:00000000-0000-4000-8000-000000000001";
    let plain = b"{\"token\":\"secret-read-only\"}";
    let cipher = dpapi_protect(plain, ent).expect("dpapi_protect");
    let decoded = dpapi_unprotect(&cipher, ent).expect("dpapi_unprotect");
    assert_eq!(decoded, plain);
}

#[test]
fn codex_weekly_label_and_live_cache_parity() {
    let fixture = serde_json::json!({
        "usageLimits": {
            "windows": [{ "label": "weekly", "usedPercent": 16 }]
        }
    });
    let (_, entry) = LocalTelemetryReader::parse_codex_weekly_json(&fixture, 0)
        .expect("label='weekly' with usedPercent=16 must parse as 84%");
    assert_eq!(entry.remaining_pct_x10, 840);

    // Live machine cache check
    let mut reader = LocalTelemetryReader::new(t3_home(), codex_home());
    let weekly = reader.weekly_snapshot();
    println!("Live Codex weekly quota = {:?}", weekly.codex);
    if t3_home().join("caches").join("codex.json").is_file() {
        assert!(
            weekly.codex.is_some(),
            "live caches/codex.json exists so Codex weekly quota must not be None"
        );
    }
}

#[test]
fn live_local_sqlite_submillisecond_benchmark() {
    let ver = lib_version().expect("winsqlite3.dll version");
    println!("winsqlite3.dll version = {ver}");

    let mut reader = LocalTelemetryReader::new(t3_home(), codex_home());
    let settings = HudSettings::load(&runtime_root());
    // Warm up prepared/page cache
    let _ = reader.caption_threads("t3-glass-hud");
    let mut times_us = Vec::new();
    for _ in 0..50 {
        let t0 = Instant::now();
        let _ = reader.caption_threads("t3-glass-hud");
        let _ = reader.read_thread("t3-glass-hud", None, &settings);
        times_us.push(t0.elapsed().as_micros());
    }
    times_us.sort_unstable();
    let p50 = times_us[times_us.len() / 2];
    let p95 = times_us[(times_us.len() * 95) / 100];
    println!("Local SQLite WAL read 50x: p50={p50}us p95={p95}us");
    assert!(p95 < 5_000, "local WAL read p95 should be well under 5ms, got {p95}us");

    // Verify existing t3-connect.json DPAPI + PKCS8 key loads seamlessly in pure Rust
    let connect_file = runtime_root().join("t3-connect.json");
    if connect_file.is_file() {
        let client = ConnectClient::from_file(&connect_file)
            .expect("Rust ConnectClient must decrypt existing Python DPAPI t3-connect.json!");
        println!(
            "Decrypted existing t3-connect.json seamlessly: origin={} env={} host={}:{}",
            client.file.origin,
            client.file.environment_id,
            client.host(),
            client.port()
        );
    }
}
