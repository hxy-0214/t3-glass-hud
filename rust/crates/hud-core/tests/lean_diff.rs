//! Differential tests binding Rust `hud-core` directly against the machine-checked
//! Lean 4 oracle vectors in `formal/vectors/contract_vectors.json`.

use hud_core::geometry::{
    corner_geometry, evaluate_morph, monotone_sparkline, morph_at_permille, HudShapePhase,
};
use hud_core::source::{
    resolve_source, ExplicitTarget, ProjectionEvent, ProjectionGate, RemoteCatalogState,
    SourcePolicy, SourceResolution,
};
use hud_core::state::{
    classify_atmosphere, is_low_weekly_quota, resolve_palette, ActivityState, AtmosphereState,
};
use hud_core::stream::{compute_rate_stats, LiveTextWindow, RateSample, StreamKey};
use serde::Deserialize;
use std::path::PathBuf;

#[derive(Deserialize)]
struct ContractVectors {
    schema_version: u32,
    lean_version: String,
    source_cases: Vec<SourceCase>,
    stream_cases: Vec<StreamCase>,
    atmosphere_cases: Vec<AtmosphereCase>,
    morph_cases: Vec<MorphCase>,
}

#[derive(Deserialize)]
struct SourceCase {
    name: String,
    policy: SourcePolicy,
    local_env: Option<String>,
    peer_env: Option<String>,
    explicit: Option<ExplicitTarget>,
    local_matches: Vec<String>,
    remote_state: RemoteCatalogState,
    expected: SourceResolution,
}

#[derive(Deserialize)]
struct StreamEventVec {
    stamp_ms: u64,
    now_ms: u64,
    started_ms: Option<u64>,
    text: String,
}

#[derive(Deserialize)]
struct StreamCase {
    name: String,
    events: Vec<StreamEventVec>,
    expected_deltas: Vec<Option<String>>,
}

#[derive(Deserialize)]
struct AtmosphereCase {
    name: String,
    has_active: bool,
    is_generating: bool,
    activity: ActivityState,
    used_pct_x10: Option<u32>,
    warn_pct_x10: u32,
    expected: AtmosphereState,
}

#[derive(Deserialize)]
struct MorphCase {
    name: String,
    px: u32,
    py: u32,
    width: u32,
    height: u32,
    radius_x10: u32,
    smoothing_x1000: u32,
    phase: HudShapePhase,
}

fn load_vectors() -> ContractVectors {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let path = manifest_dir
        .join("..")
        .join("..")
        .join("..")
        .join("formal")
        .join("vectors")
        .join("contract_vectors.json");
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read Lean oracle vectors at {}: {e}", path.display()));
    let parsed: ContractVectors = serde_json::from_str(&raw).expect("invalid contract_vectors.json");
    assert_eq!(parsed.schema_version, 1);
    assert!(!parsed.lean_version.is_empty());
    parsed
}

#[test]
fn lean_differential_source_isolation() {
    let vectors = load_vectors();
    assert!(!vectors.source_cases.is_empty());
    for tc in &vectors.source_cases {
        let got = resolve_source(
            tc.policy,
            tc.local_env.as_deref(),
            tc.peer_env.as_deref(),
            tc.explicit.as_ref(),
            &tc.local_matches,
            &tc.remote_state,
        );
        assert_eq!(got, tc.expected, "Lean differential mismatch in source case '{}'", tc.name);
    }
}

#[test]
fn lean_differential_stream_window_all_permutations() {
    let vectors = load_vectors();
    assert!(!vectors.stream_cases.is_empty());
    let key = StreamKey {
        thread_id: "T".into(),
        run_id: "run".into(),
        model_id: "M".into(),
        item_id: "item".into(),
    };
    for tc in &vectors.stream_cases {
        let mut win = LiveTextWindow::new();
        let got: Vec<Option<String>> = tc
            .events
            .iter()
            .map(|ev| {
                win.observe(&key, &ev.text, ev.stamp_ms, ev.now_ms, ev.started_ms)
                    .map(|e| e.delta_text)
            })
            .collect();
        assert_eq!(
            got, tc.expected_deltas,
            "Lean differential mismatch in stream case '{}'",
            tc.name
        );
    }
}

#[test]
fn lean_differential_atmosphere_and_low_quota() {
    let vectors = load_vectors();
    for tc in &vectors.atmosphere_cases {
        let got = classify_atmosphere(
            tc.has_active,
            tc.is_generating,
            tc.activity,
            tc.used_pct_x10,
            tc.warn_pct_x10,
        );
        assert_eq!(
            got, tc.expected,
            "Lean differential mismatch in atmosphere case '{}'",
            tc.name
        );
        // Palette must always resolve with finite RGBA channels
        let pal = resolve_palette(got, tc.used_pct_x10.unwrap_or(0) as f32 / 10.0, tc.warn_pct_x10 as f32 / 10.0);
        for c in pal.edge {
            assert!(c.r.is_finite() && c.g.is_finite() && c.b.is_finite());
        }
    }
    assert!(is_low_weekly_quota(Some(0)));
    assert!(is_low_weekly_quota(Some(150)));
    assert!(!is_low_weekly_quota(Some(151)));
    assert!(!is_low_weekly_quota(None));
}

#[test]
fn lean_differential_morph_frames() {
    let vectors = load_vectors();
    for tc in &vectors.morph_cases {
        let got = morph_at_permille(tc.px, tc.py);
        assert_eq!(got.width, tc.width, "width mismatch in '{}'", tc.name);
        assert_eq!(got.height, tc.height, "height mismatch in '{}'", tc.name);
        assert_eq!(got.radius_x10, tc.radius_x10, "radius mismatch in '{}'", tc.name);
        assert_eq!(
            got.smoothing_x1000, tc.smoothing_x1000,
            "smoothing mismatch in '{}'",
            tc.name
        );
        assert_eq!(got.phase, tc.phase, "phase mismatch in '{}'", tc.name);
    }
}

#[test]
fn projection_gate_aba_and_replay_idempotency() {
    let mut gate = ProjectionGate::new("local", "A");
    assert!(gate.publish(ProjectionEvent {
        generation: 0,
        env_id: "local".into(),
        thread_id: "A".into(),
        seq: 10,
        payload: "v10",
    }));
    // Replay of seq 10 or older seq 9 is strictly ignored
    assert!(!gate.publish(ProjectionEvent {
        generation: 0,
        env_id: "local".into(),
        thread_id: "A".into(),
        seq: 10,
        payload: "v10-dup",
    }));
    assert_eq!(gate.published, Some("v10"));

    // Switch A -> B -> A
    gate.switch("peer", "B");
    gate.switch("local", "A");
    assert_eq!(gate.selection.generation, 2);
    // Late response from first A (generation 0) MUST be discarded
    assert!(!gate.publish(ProjectionEvent {
        generation: 0,
        env_id: "local".into(),
        thread_id: "A".into(),
        seq: 99,
        payload: "stale-A",
    }));
    assert_eq!(gate.published, None);
}

#[test]
fn g2_squircle_endpoint_curvatures_exact() {
    let g = corner_geometry(352.0, 188.0, 28.0, 0.60);
    // Straight-edge join curvature at t=0 is strictly 0
    let x_d0 = 3.0 * g.a;
    let y_d0 = 0.0_f64;
    let x_dd0 = 6.0 * (g.b - g.a);
    let y_dd0 = 0.0_f64;
    let k0 = (x_d0 * y_dd0 - y_d0 * x_dd0) / (x_d0 * x_d0 + y_d0 * y_d0).powf(1.5);
    assert!(k0.abs() < 1e-12, "start curvature must be 0, got {k0}");

    // Arc join curvature at t=1 must match 1/r = 1/28
    let c = (-g.arc_start) - (-g.p + g.a + g.b);
    let x_d1 = 3.0 * c;
    let y_d1 = 3.0 * g.d;
    let x_dd1 = 6.0 * (c - g.b);
    let y_dd1 = 6.0 * g.d;
    let k1 = (x_d1 * y_dd1 - y_d1 * x_dd1) / (x_d1 * x_d1 + y_d1 * y_d1).powf(1.5);
    let expected = 1.0 / 28.0;
    assert!(
        (k1 - expected).abs() < 1e-12,
        "end curvature must match 1/r ({expected}), got {k1}"
    );
}

#[test]
fn monotonex_zero_single_constant_never_collapse() {
    for series in [&[0.0][..], &[42.5][..], &[18.0, 18.0, 18.0][..], &[0.0, 0.0][..]] {
        let (segs, _) = monotone_sparkline(series, 2.0, 204.0, 3.0, 24.0, None).unwrap();
        assert!(!segs.is_empty());
        assert!((segs.first().unwrap().p0.x - 2.0).abs() < 1e-4);
        assert!((segs.last().unwrap().p3.x - 204.0).abs() < 1e-4);
        for s in &segs {
            assert!(s.p0.y.is_finite() && s.c1.y.is_finite() && s.c2.y.is_finite() && s.p3.y.is_finite());
        }
    }
}

#[test]
fn rate_stats_zero_vs_missing_and_model_isolation() {
    let empty = compute_rate_stats(&[], "gpt-6.2-astra");
    assert_eq!(empty.last_rate_tenths, None);
    let zero_step = compute_rate_stats(
        &[
            RateSample {
                model_id: "other-model".into(),
                tokens: 999,
                duration_ms: 1000,
                ended_at_ms: 1000,
            },
            RateSample {
                model_id: "gpt-6.2-astra".into(),
                tokens: 0,
                duration_ms: 1000,
                ended_at_ms: 2000,
            },
        ],
        "gpt-6.2-astra",
    );
    assert_eq!(zero_step.sample_count, 1);
    assert_eq!(zero_step.last_rate_tenths, Some(0));
    assert_eq!(zero_step.avg_rate_tenths, Some(0));
}

#[test]
fn spring_morph_endpoints_and_midpoint_reversal() {
    let start = evaluate_morph(0.0, 0.0, true, 0.0);
    assert!((start.width - 54.0).abs() < 1e-6 && (start.height - 54.0).abs() < 1e-6);
    let end = evaluate_morph(0.0, 0.0, true, 330.0);
    assert!((end.width - 352.0).abs() < 1e-6 && (end.height - 188.0).abs() < 1e-6);
    assert!((end.smoothing - 0.60).abs() < 1e-6);
    // Midpoint reversal starts continuously from current pose
    let mid = evaluate_morph(0.0, 0.0, true, 132.0);
    let rev0 = evaluate_morph(mid.px, mid.py, false, 0.0);
    assert!((rev0.width - mid.width).abs() < 1e-6 && (rev0.height - mid.height).abs() < 1e-6);
    let rev_end = evaluate_morph(mid.px, mid.py, false, 250.0);
    assert!((rev_end.width - 54.0).abs() < 1e-6 && (rev_end.height - 54.0).abs() < 1e-6);
}
