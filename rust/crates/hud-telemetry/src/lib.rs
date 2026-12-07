pub mod caption;
pub mod connect;
pub mod local;
pub mod sqlite;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use hud_core::source::{
    resolve_source, ExplicitTarget, ProjectionEvent, ProjectionGate, RemoteCatalogState,
    SourcePolicy, SourceResolution,
};
use hud_core::state::{classify_atmosphere, ActivityState, AtmosphereState};
use hud_core::stream::{LiveTextWindow, StreamKey};

use crate::connect::ConnectClient;
use crate::local::{
    codex_home, now_epoch_ms, runtime_root, spawn_dir_watcher, t3_home, HudSettings,
    LocalTelemetryReader, WeeklySnapshot,
};

#[derive(Debug, Clone)]
pub struct HudSnapshot {
    pub seq: u64,
    pub selection_gen: u64,
    pub updated_at_ms: u64,
    pub local_publish_us: u64,
    pub source_label: String,
    pub connect_state: Option<String>,
    pub atmosphere: AtmosphereState,
    pub model_display: String,
    pub effort: Option<String>,
    pub used_tokens: Option<u64>,
    pub max_tokens: Option<u64>,
    pub used_pct_x10: Option<u32>,
    pub cached_pct_x10: Option<u32>,
    pub is_generating: bool,
    pub is_live_rate: bool,
    pub activity_state: ActivityState,
    pub tok_per_sec_x10: Option<u64>,
    pub peak_tps_x10: Option<u64>,
    pub avg_tps_x10: Option<u64>,
    pub total_output_tokens: Option<u64>,
    pub spark_history: Vec<f64>,
    pub weekly: WeeklySnapshot,
    pub warn_usage_pct: u32,
}

impl Default for HudSnapshot {
    fn default() -> Self {
        Self {
            seq: 0,
            selection_gen: 0,
            updated_at_ms: 0,
            local_publish_us: 0,
            source_label: "standby".into(),
            connect_state: None,
            atmosphere: AtmosphereState::Standby,
            model_display: "等待当前对话".into(),
            effort: None,
            used_tokens: None,
            max_tokens: None,
            used_pct_x10: None,
            cached_pct_x10: None,
            is_generating: false,
            is_live_rate: false,
            activity_state: ActivityState::Idle,
            tok_per_sec_x10: None,
            peak_tps_x10: None,
            avg_tps_x10: None,
            total_output_tokens: None,
            spark_history: Vec::new(),
            weekly: WeeklySnapshot::default(),
            warn_usage_pct: 80,
        }
    }
}

/// Fast UTF-8 / CJK-aware token estimator for streaming delta chunks (~0.5 us/chunk, 0 MB static vocab!).
pub fn estimate_stream_tokens(delta: &str) -> u64 {
    if delta.is_empty() {
        return 0;
    }
    let mut cjk = 0usize;
    let mut ascii_bytes = 0usize;
    let mut other = 0usize;
    for ch in delta.chars() {
        let u = ch as u32;
        if (0x4E00..=0x9FFF).contains(&u)
            || (0x3400..=0x4DBF).contains(&u)
            || (0x3000..=0x303F).contains(&u)
            || (0xFF00..=0xFFEF).contains(&u)
        {
            cjk += 1;
        } else if ch.is_ascii() {
            ascii_bytes += 1;
        } else {
            other += 1;
        }
    }
    // Empirically matches o200k_base density (~0.65 tok/CJK char, ~0.25 tok/ASCII byte)
    let est = (cjk as f64 * 0.65) + (ascii_bytes as f64 * 0.25) + (other as f64 * 0.5);
    est.round().max(1.0) as u64
}

struct EngineSignal {
    caption: String,
    explicit: Option<ExplicitTarget>,
    selection_gen: u64,
    dirty: bool,
    latest: Arc<HudSnapshot>,
}

/// Atomically verifies that the active selection generation has not moved past `req_gen`
/// and replaces the UI-visible snapshot under the exact same mutex.
fn try_commit_snapshot(sig: &mut EngineSignal, req_gen: u64, mut snap: HudSnapshot) -> bool {
    if sig.selection_gen != req_gen {
        return false;
    }
    snap.selection_gen = req_gen;
    sig.latest = Arc::new(snap);
    true
}

#[derive(Debug, Clone)]
pub struct StatusDiagnosis {
    pub local_env_id: Option<String>,
    pub peer_env_id: Option<String>,
    pub policy: SourcePolicy,
    pub db_error: Option<String>,
    pub local_matches: Vec<String>,
    pub remote_state: String,
    pub resolution: SourceResolution,
    pub active_summary: Option<String>,
    pub weekly: WeeklySnapshot,
}

/// Runs the exact same `resolve_source` decision pipeline as `TelemetryEngine` for CLI diagnostics.
pub fn diagnose_status(caption: &str, explicit: Option<&ExplicitTarget>) -> StatusDiagnosis {
    let runtime = runtime_root();
    let settings = HudSettings::load(&runtime);
    let mut local = LocalTelemetryReader::new(t3_home(), codex_home());
    let local_env_id = local.local_env_id();
    let weekly = local.weekly_snapshot();
    let local_matches: Vec<String> = if caption.is_empty() {
        Vec::new()
    } else {
        local.caption_threads(caption).into_iter().collect()
    };

    let connect_path = runtime.join("t3-connect.json");
    let mut remote = ConnectClient::from_file(&connect_path).ok();
    let policy = remote
        .as_ref()
        .map(|r| r.file.policy())
        .unwrap_or(SourcePolicy::Local);
    let peer_env_id = remote.as_ref().map(|r| r.file.environment_id.clone());

    let (remote_state, remote_desc) = if let Some(ref mut rc) = remote {
        if policy != SourcePolicy::Local && (!caption.is_empty() || explicit.is_some()) {
            match rc.matching_threads(caption) {
                Ok(ms) => {
                    let desc = format!("Online (matches={})", ms.len());
                    (RemoteCatalogState::Online { matches: ms }, desc)
                }
                Err(e) => {
                    if rc.catalog_loaded {
                        let ms = rc.cached_matches(caption);
                        let desc = format!("OfflineCached (matches={}, err={e})", ms.len());
                        (RemoteCatalogState::OfflineCached { matches: ms }, desc)
                    } else {
                        (
                            RemoteCatalogState::OfflineCold,
                            format!("OfflineCold (err={e})"),
                        )
                    }
                }
            }
        } else {
            (
                RemoteCatalogState::Online { matches: Vec::new() },
                "Idle/NotQueried".into(),
            )
        }
    } else {
        (
            RemoteCatalogState::Online { matches: Vec::new() },
            "NotPaired".into(),
        )
    };

    let resolution = resolve_source(
        policy,
        local_env_id.as_deref(),
        peer_env_id.as_deref(),
        explicit,
        &local_matches,
        &remote_state,
    );

    let active_summary = match &resolution {
        SourceResolution::Local { thread_id }
        | SourceResolution::LocalPeerOffline { thread_id } => {
            local.read_thread(caption, Some(thread_id), &settings).map(|r| {
                format!(
                    "local id={} model={:?} effort={:?} used={:?}/{:?} generating={}",
                    r.thread_id,
                    r.model_display,
                    r.effort,
                    r.used_tokens,
                    r.max_tokens,
                    r.is_generating
                )
            })
        }
        SourceResolution::Remote { thread_id } => remote
            .as_mut()
            .and_then(|rc| rc.fetch_metrics(thread_id).ok())
            .map(|r| {
                format!(
                    "remote id={} model={:?} effort={:?} used={:?}/{:?} cached={:?} tps={:?} peak={:?} avg={:?} total={:?} generating={}",
                    r.thread_id,
                    r.model_display,
                    r.effort,
                    r.used_tokens,
                    r.max_tokens,
                    r.cached_pct_x10,
                    r.stats.last_rate_tenths,
                    r.stats.peak_rate_tenths,
                    r.stats.avg_rate_tenths,
                    r.total_output_tokens,
                    r.is_generating
                )
            }),
        _ => None,
    };

    StatusDiagnosis {
        local_env_id,
        peer_env_id,
        policy,
        db_error: local.last_db_error.clone(),
        local_matches,
        remote_state: remote_desc,
        resolution,
        active_summary,
        weekly,
    }
}

/// Unified event-driven telemetry engine (local WAL watcher + remote T3 Connect + Lean contracts).
pub struct TelemetryEngine {
    signal: Arc<(Mutex<EngineSignal>, Condvar)>,
    stop: Arc<AtomicBool>,
}

impl TelemetryEngine {
    pub fn start<F>(on_update: F) -> Self
    where
        F: Fn() + Send + Sync + 'static,
    {
        let signal = Arc::new((
            Mutex::new(EngineSignal {
                caption: String::new(),
                explicit: None,
                selection_gen: 0,
                dirty: true,
                latest: Arc::new(HudSnapshot::default()),
            }),
            Condvar::new(),
        ));
        let stop = Arc::new(AtomicBool::new(false));
        let on_update = Arc::new(on_update);

        let reader_dir = t3_home().join("userdata");
        let sig_watch = Arc::clone(&signal);
        spawn_dir_watcher(reader_dir, Arc::clone(&stop), move || {
            let (lock, cvar) = &*sig_watch;
            if let Ok(mut g) = lock.lock() {
                g.dirty = true;
                cvar.notify_one();
            }
        });

        let sig_bg = Arc::clone(&signal);
        let stop_bg = Arc::clone(&stop);
        let wake_ui = Arc::clone(&on_update);

        let _ = std::thread::Builder::new()
            .name("t3-telemetry-engine".into())
            .spawn(move || {
                let runtime = runtime_root();
                let mut local = LocalTelemetryReader::new(t3_home(), codex_home());
                let local_env = local.local_env_id();
                let connect_path = runtime.join("t3-connect.json");
                let mut connect_mtime = std::fs::metadata(&connect_path)
                    .and_then(|m| m.modified())
                    .ok();
                let mut remote = ConnectClient::from_file(&connect_path).ok();
                let mut live_win = LiveTextWindow::new();
                let mut gate: ProjectionGate<HudSnapshot> = ProjectionGate::new("", "");
                let mut seq: u64 = 0;
                let mut live_history: Vec<f64> = Vec::new();
                let mut last_scope = String::new();
                let mut last_remote_poll = Instant::now() - Duration::from_secs(10);

                while !stop_bg.load(Ordering::Relaxed) {
                    let (caption, explicit, req_gen) = {
                        let (lock, cvar) = &*sig_bg;
                        let mut g = lock.lock().unwrap();
                        if !g.dirty {
                            let (guard, _) =
                                cvar.wait_timeout(g, Duration::from_millis(500)).unwrap();
                            g = guard;
                        }
                        g.dirty = false;
                        (g.caption.clone(), g.explicit.clone(), g.selection_gen)
                    };

                    // Hot-reload t3-connect.json if user runs connect / connect-source / disconnect
                    let cur_mtime = std::fs::metadata(&connect_path)
                        .and_then(|m| m.modified())
                        .ok();
                    if cur_mtime != connect_mtime {
                        connect_mtime = cur_mtime;
                        remote = ConnectClient::from_file(&connect_path).ok();
                        last_remote_poll = Instant::now() - Duration::from_secs(10);
                    }

                    let t0 = Instant::now();
                    let settings = HudSettings::load(&runtime);
                    let weekly = local.weekly_snapshot();

                    let local_matches: Vec<String> = if caption.is_empty() {
                        Vec::new()
                    } else {
                        local.caption_threads(&caption).into_iter().collect()
                    };

                    let policy = remote
                        .as_ref()
                        .map(|r| r.file.policy())
                        .unwrap_or(SourcePolicy::Local);
                    let peer_env = remote.as_ref().map(|r| r.file.environment_id.clone());

                    let remote_state = if let Some(ref mut rc) = remote {
                        if policy != SourcePolicy::Local && !caption.is_empty() {
                            if last_remote_poll.elapsed() >= Duration::from_millis(1200)
                                || !rc.catalog_loaded
                            {
                                last_remote_poll = Instant::now();
                                match rc.matching_threads(&caption) {
                                    Ok(ms) => {
                                        // Refresh cached mtime in case refresh_token() re-sealed t3-connect.json
                                        connect_mtime = std::fs::metadata(&connect_path)
                                            .and_then(|m| m.modified())
                                            .ok();
                                        RemoteCatalogState::Online { matches: ms }
                                    }
                                    Err(_) => {
                                        if rc.catalog_loaded {
                                            RemoteCatalogState::OfflineCached {
                                                matches: rc.cached_matches(&caption),
                                            }
                                        } else {
                                            RemoteCatalogState::OfflineCold
                                        }
                                    }
                                }
                            } else {
                                RemoteCatalogState::Online {
                                    matches: rc.cached_matches(&caption),
                                }
                            }
                        } else {
                            RemoteCatalogState::Online { matches: Vec::new() }
                        }
                    } else {
                        RemoteCatalogState::Online { matches: Vec::new() }
                    };

                    let resolution = resolve_source(
                        policy,
                        local_env.as_deref(),
                        peer_env.as_deref(),
                        explicit.as_ref(),
                        &local_matches,
                        &remote_state,
                    );

                    let mut snap = HudSnapshot {
                        warn_usage_pct: settings.warn_usage_pct,
                        weekly,
                        ..HudSnapshot::default()
                    };

                    match resolution {
                        SourceResolution::Local { thread_id }
                        | SourceResolution::LocalPeerOffline { thread_id } => {
                            let env_key = local_env.as_deref().unwrap_or("local");
                            if gate.selection.env_id != env_key
                                || gate.selection.thread_id != thread_id
                            {
                                gate.switch(env_key, &thread_id);
                                live_win.clear();
                                live_history.clear();
                            }
                            if let Some(r) = local.read_thread(&caption, Some(&thread_id), &settings) {
                                let scope_key = format!(
                                    "{}:{}",
                                    r.thread_id,
                                    r.model_id.as_deref().unwrap_or("")
                                );
                                if scope_key != last_scope {
                                    last_scope = scope_key;
                                    live_history.clear();
                                }
                                let mut tps = r.stats.last_rate_tenths;
                                let mut is_live = false;
                                if let Some((item_id, text, stamp_ms, started_ms)) = &r.stream_item {
                                    let sk = StreamKey {
                                        thread_id: r.thread_id.clone(),
                                        run_id: r.run_id.clone().unwrap_or_default(),
                                        model_id: r.model_id.clone().unwrap_or_default(),
                                        item_id: item_id.clone(),
                                    };
                                    if let Some(emit) = live_win.observe(
                                        &sk,
                                        text,
                                        *stamp_ms,
                                        now_epoch_ms(),
                                        *started_ms,
                                    ) {
                                        let toks = estimate_stream_tokens(&emit.delta_text);
                                        let rate_x10 = hud_core::stream::rate_tenths(
                                            toks,
                                            emit.duration_ms,
                                        );
                                        tps = Some(rate_x10);
                                        is_live = true;
                                        live_history.push(rate_x10 as f64 / 10.0);
                                        if live_history.len() > 24 {
                                            live_history.remove(0);
                                        }
                                    }
                                } else {
                                    live_win.clear();
                                }
                                let mut spark: Vec<f64> = r
                                    .stats
                                    .history_tenths
                                    .iter()
                                    .map(|&x| x as f64 / 10.0)
                                    .collect();
                                if is_live && !live_history.is_empty() {
                                    spark = live_history.clone();
                                }
                                let worker = if r.worker_model.as_deref()
                                    == Some("gemini-flash-worker-agy")
                                {
                                    " · Flash"
                                } else {
                                    ""
                                };
                                snap.source_label = "local".into();
                                snap.model_display = format!(
                                    "{}{}",
                                    r.model_display
                                        .clone()
                                        .unwrap_or_else(|| r.provider.clone()),
                                    worker
                                );
                                snap.effort = r.effort;
                                snap.used_tokens = r.used_tokens;
                                snap.max_tokens = r.max_tokens;
                                snap.used_pct_x10 = r.used_pct_x10;
                                snap.cached_pct_x10 = r.cached_pct_x10;
                                snap.is_generating = r.is_generating;
                                snap.is_live_rate = is_live;
                                snap.activity_state = r.activity_state;
                                snap.tok_per_sec_x10 = tps;
                                snap.peak_tps_x10 = r.stats.peak_rate_tenths;
                                snap.avg_tps_x10 = r.stats.avg_rate_tenths;
                                snap.total_output_tokens = r.total_output_tokens;
                                snap.spark_history = spark;
                                snap.atmosphere = classify_atmosphere(
                                    true,
                                    r.is_generating,
                                    r.activity_state,
                                    r.used_pct_x10,
                                    settings.warn_usage_pct * 10,
                                );
                            }
                        }
                        SourceResolution::Remote { thread_id } => {
                            let env_key = peer_env.as_deref().unwrap_or("remote").to_owned();
                            if gate.selection.env_id != env_key
                                || gate.selection.thread_id != thread_id
                            {
                                gate.switch(&env_key, &thread_id);
                                live_win.clear();
                                live_history.clear();
                            }
                            if let Some(ref mut rc) = remote {
                                if let Ok(r) = rc.fetch_metrics(&thread_id) {
                                    let scope_key = format!(
                                        "{}:{}",
                                        r.thread_id,
                                        r.model_id.as_deref().unwrap_or("")
                                    );
                                    if scope_key != last_scope {
                                        last_scope = scope_key;
                                        live_history.clear();
                                    }
                                    let mut tps = r.stats.last_rate_tenths;
                                    let mut is_live = false;
                                    if let Some((item_id, text, stamp_ms, started_ms)) = &r.stream_item {
                                        let sk = StreamKey {
                                            thread_id: r.thread_id.clone(),
                                            run_id: r.run_id.clone().unwrap_or_default(),
                                            model_id: r.model_id.clone().unwrap_or_default(),
                                            item_id: item_id.clone(),
                                        };
                                        if let Some(emit) = live_win.observe(
                                            &sk,
                                            text,
                                            *stamp_ms,
                                            now_epoch_ms(),
                                            *started_ms,
                                        ) {
                                            let toks = estimate_stream_tokens(&emit.delta_text);
                                            let rate_x10 = hud_core::stream::rate_tenths(
                                                toks,
                                                emit.duration_ms,
                                            );
                                            tps = Some(rate_x10);
                                            is_live = true;
                                            live_history.push(rate_x10 as f64 / 10.0);
                                            if live_history.len() > 24 {
                                                live_history.remove(0);
                                            }
                                        }
                                    } else {
                                        live_win.clear();
                                    }
                                    let mut spark: Vec<f64> = r
                                        .stats
                                        .history_tenths
                                        .iter()
                                        .map(|&x| x as f64 / 10.0)
                                        .collect();
                                    if is_live && !live_history.is_empty() {
                                        spark = live_history.clone();
                                    }
                                    snap.source_label = "remote".into();
                                    snap.model_display = r
                                        .model_display
                                        .or(r.provider)
                                        .unwrap_or_else(|| "远端会话".into());
                                    snap.effort = r.effort;
                                    snap.used_tokens = r.used_tokens;
                                    snap.max_tokens = r.max_tokens;
                                    snap.used_pct_x10 = r.used_pct_x10;
                                    snap.cached_pct_x10 = r.cached_pct_x10;
                                    snap.is_generating = r.is_generating;
                                    snap.is_live_rate = is_live;
                                    snap.activity_state = r.activity_state;
                                    snap.tok_per_sec_x10 = tps;
                                    snap.peak_tps_x10 = r.stats.peak_rate_tenths;
                                    snap.avg_tps_x10 = r.stats.avg_rate_tenths;
                                    snap.total_output_tokens = r.total_output_tokens;
                                    snap.spark_history = spark;
                                    snap.atmosphere = classify_atmosphere(
                                        true,
                                        r.is_generating,
                                        r.activity_state,
                                        r.used_pct_x10,
                                        settings.warn_usage_pct * 10,
                                    );
                                } else {
                                    snap.connect_state = Some("offline".into());
                                    snap.model_display = "远端连接不可用".into();
                                }
                            }
                        }
                        SourceResolution::Ambiguous => {
                            if !gate.selection.env_id.is_empty() || !gate.selection.thread_id.is_empty() {
                                gate.switch("", "");
                                live_win.clear();
                                live_history.clear();
                            }
                            snap.connect_state = Some("ambiguous".into());
                            snap.model_display = "会话同名，请指定来源".into();
                        }
                        SourceResolution::UnverifiedSource => {
                            if !gate.selection.env_id.is_empty() || !gate.selection.thread_id.is_empty() {
                                gate.switch("", "");
                                live_win.clear();
                                live_history.clear();
                            }
                            snap.connect_state = Some("unverified".into());
                            snap.model_display = "来源待确认（远端离线）".into();
                        }
                        SourceResolution::Offline => {
                            if !gate.selection.env_id.is_empty() || !gate.selection.thread_id.is_empty() {
                                gate.switch("", "");
                                live_win.clear();
                                live_history.clear();
                            }
                            snap.connect_state = Some("offline".into());
                            snap.model_display = "远端连接不可用".into();
                        }
                        SourceResolution::Missing => {
                            if !gate.selection.env_id.is_empty() || !gate.selection.thread_id.is_empty() {
                                gate.switch("", "");
                                live_win.clear();
                                live_history.clear();
                            }
                            snap.model_display = "等待当前对话".into();
                        }
                    }

                    seq = seq.wrapping_add(1);
                    snap.seq = seq;
                    snap.updated_at_ms = now_epoch_ms();
                    snap.local_publish_us = t0.elapsed().as_micros() as u64;

                    let cur_gen = gate.selection.generation;
                    let cur_env = gate.selection.env_id.clone();
                    let cur_tid = gate.selection.thread_id.clone();
                    let accepted = gate.publish(ProjectionEvent {
                        generation: cur_gen,
                        env_id: cur_env,
                        thread_id: cur_tid,
                        seq,
                        payload: snap.clone(),
                    });
                    if accepted {
                        // Single-mutex atomic check-and-commit: eliminates A->B mid-flight stale overwrite race
                        let committed = {
                            let (lock, _) = &*sig_bg;
                            lock.lock()
                                .map(|mut g| try_commit_snapshot(&mut g, req_gen, snap))
                                .unwrap_or(false)
                        };
                        if committed {
                            wake_ui();
                        }
                    }
                }
            });

        Self { signal, stop }
    }

    pub fn set_caption(&self, caption: String) {
        let (lock, cvar) = &*self.signal;
        if let Ok(mut g) = lock.lock() {
            if g.caption != caption {
                g.caption = caption;
                g.selection_gen = g.selection_gen.wrapping_add(1);
                g.dirty = true;
                cvar.notify_one();
            }
        }
    }

    pub fn set_explicit(&self, target: Option<ExplicitTarget>) {
        let (lock, cvar) = &*self.signal;
        if let Ok(mut g) = lock.lock() {
            if g.explicit != target {
                g.explicit = target;
                g.selection_gen = g.selection_gen.wrapping_add(1);
                g.dirty = true;
                cvar.notify_one();
            }
        }
    }

    pub fn notify_config_changed(&self) {
        let (lock, cvar) = &*self.signal;
        if let Ok(mut g) = lock.lock() {
            g.selection_gen = g.selection_gen.wrapping_add(1);
            g.dirty = true;
            cvar.notify_one();
        }
    }

    pub fn latest(&self) -> Arc<HudSnapshot> {
        let (lock, _) = &*self.signal;
        lock.lock().unwrap().latest.clone()
    }
}

impl Drop for TelemetryEngine {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let (_, cvar) = &*self.signal;
        cvar.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_commit_rejects_stale_generation_after_switch() {
        let mut sig = EngineSignal {
            caption: "Thread A".into(),
            explicit: None,
            selection_gen: 1,
            dirty: false,
            latest: Arc::new(HudSnapshot::default()),
        };
        let req_gen_a = sig.selection_gen;
        // Main thread switches to Thread B before Thread A commits
        sig.caption = "Thread B".into();
        sig.selection_gen = sig.selection_gen.wrapping_add(1);

        let mut snap_a = HudSnapshot::default();
        snap_a.model_display = "Stale A".into();
        assert!(!try_commit_snapshot(&mut sig, req_gen_a, snap_a));
        assert_eq!(sig.latest.model_display, "等待当前对话");

        let mut snap_b = HudSnapshot::default();
        snap_b.model_display = "Fresh B".into();
        assert!(try_commit_snapshot(&mut sig, 2, snap_b));
        assert_eq!(sig.latest.model_display, "Fresh B");
        assert_eq!(sig.latest.selection_gen, 2);
    }

    #[test]
    fn offline_peer_allows_local_fallback_and_explicit_local_target() {
        let local_matches = vec!["thread-L".to_owned()];
        // Paired auto + OfflineCold falls back to LocalPeerOffline (matches t3_connect.py)
        let res_fallback = resolve_source(
            SourcePolicy::Auto,
            Some("env-local"),
            Some("env-remote"),
            None,
            &local_matches,
            &RemoteCatalogState::OfflineCold,
        );
        assert_eq!(
            res_fallback,
            SourceResolution::LocalPeerOffline {
                thread_id: "thread-L".into()
            }
        );

        // Warm-cached remote collision still stays Ambiguous
        let res_collision = resolve_source(
            SourcePolicy::Auto,
            Some("env-local"),
            Some("env-remote"),
            None,
            &local_matches,
            &RemoteCatalogState::OfflineCached {
                matches: vec!["thread-R".into()],
            },
        );
        assert_eq!(res_collision, SourceResolution::Ambiguous);

        // Explicit local target resolves directly to Local even when peer is OfflineCold
        let explicit = ExplicitTarget {
            env_id: "env-local".into(),
            thread_id: "thread-L".into(),
        };
        let res_local = resolve_source(
            SourcePolicy::Auto,
            Some("env-local"),
            Some("env-remote"),
            Some(&explicit),
            &local_matches,
            &RemoteCatalogState::OfflineCold,
        );
        assert_eq!(
            res_local,
            SourceResolution::Local {
                thread_id: "thread-L".into()
            }
        );
    }
}
