//! G2 continuous squircle geometry, damped spring morph, and MonotoneX sparkline.
//! Mirrors `formal/T3HudFormal/StateAndMorph.lean`, `DESIGN.md`, `web/app.js`, and `host/T3GlassHud.cs`.

use serde::{Deserialize, Serialize};
use std::f64::consts::{FRAC_PI_2, FRAC_PI_4};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HudShapePhase {
    Circle,
    Capsule,
    G2Transition,
    G2Panel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MorphFramePermille {
    pub width: u32,
    pub height: u32,
    pub radius_x10: u32,
    pub smoothing_x1000: u32,
    pub phase: HudShapePhase,
}

/// Exact integer mirror of `T3HudFormal.morphAtPermille`.
pub fn morph_at_permille(px_raw: u32, py_raw: u32) -> MorphFramePermille {
    let px = px_raw.min(1000);
    let py = py_raw.min(1000);
    let width = 54 + (298 * px) / 1000;
    let height = 54 + (134 * py) / 1000;
    let phase = if px == 0 && py == 0 {
        HudShapePhase::Circle
    } else if px == 1000 && py == 1000 {
        HudShapePhase::G2Panel
    } else if py <= 300 {
        HudShapePhase::Capsule
    } else {
        HudShapePhase::G2Transition
    };
    let k_permille: u64 = if py <= 300 {
        0
    } else if py >= 1000 {
        1000
    } else {
        let u = ((py - 300) as u64 * 1000) / 700;
        (3 * u * u * 1000 - 2 * u * u * u) / 1_000_000
    };
    let half_h_x10 = (height as u64) * 5;
    let radius_x10 = ((half_h_x10 * (1000 - k_permille) + 280 * k_permille) / 1000) as u32;
    let smoothing_x1000 = ((600 * k_permille) / 1000) as u32;
    MorphFramePermille {
        width,
        height,
        radius_x10,
        smoothing_x1000,
        phase,
    }
}

/// Exact damped spring response matching `web/app.js` and `host/T3GlassHud.cs`.
pub fn damped_spring(ms: f64, duration_ms: f64, omega: f64) -> f64 {
    let damping = 0.92;
    let decay = omega * damping;
    let freq = omega * (1.0 - damping * damping).sqrt();
    let response = |t: f64| {
        1.0 - (-decay * t).exp() * ((freq * t).cos() + (decay / freq) * (freq * t).sin())
    };
    let clamped = (ms / duration_ms).clamp(0.0, 1.0) * (duration_ms / 1000.0);
    let end = response(duration_ms / 1000.0);
    (response(clamped) / end).clamp(0.0, 1.0)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MorphPose {
    pub width: f64,
    pub height: f64,
    pub radius: f64,
    pub smoothing: f64,
    pub px: f64,
    pub py: f64,
}

fn smoothstep64(v: f64) -> f64 {
    let t = v.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Evaluates the continuous morph pose from `(start_x, start_y)` toward `expanding` at `elapsed_ms`.
pub fn evaluate_morph(start_x: f64, start_y: f64, expanding: bool, elapsed_ms: f64) -> MorphPose {
    let target = if expanding { 1.0 } else { 0.0 };
    let length = if expanding { 330.0 } else { 250.0 };
    let sx = damped_spring(elapsed_ms, length, if expanding { 18.5 } else { 16.5 });
    let sy = if expanding {
        damped_spring(elapsed_ms - 54.0, 276.0, 16.5)
    } else {
        damped_spring(elapsed_ms, 230.0, 16.5)
    };
    let px = (start_x + (target - start_x) * sx).clamp(0.0, 1.0);
    let py = (start_y + (target - start_y) * sy).clamp(0.0, 1.0);
    let width = 54.0 + 298.0 * px;
    let height = 54.0 + 134.0 * py;
    let k = smoothstep64((py - 0.30) / 0.70);
    let radius = height * 0.5 * (1.0 - k) + 28.0 * k;
    let smoothing = 0.60 * k;
    MorphPose {
        width,
        height,
        radius,
        smoothing,
        px,
        py,
    }
}

/// Exact G2 continuous squircle corner parameters (shared by D2D clip path, Win32 HRGN +2 DIP margin,
/// and HLSL shader SDF / contour uniforms).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CornerGeometry {
    pub r: f64,
    pub p: f64,
    pub alpha: f64,
    pub beta: f64,
    pub d: f64,
    pub arc_start: f64,
    pub a: f64,
    pub b: f64,
}

pub fn corner_geometry(width: f64, height: f64, radius: f64, smoothing: f64) -> CornerGeometry {
    let budget = width.min(height) * 0.5;
    let r = radius.min(budget);
    let p = (r * (1.0 + smoothing)).min(budget);
    let effective = if r > 0.0 {
        smoothing.min((p / r - 1.0).max(0.0))
    } else {
        0.0
    };
    let alpha = FRAC_PI_4 * effective;
    let beta = FRAC_PI_2 * (1.0 - effective);
    let d = r * (1.0 - alpha.cos());
    let c = if alpha > 1e-6 { d / alpha.tan() } else { 0.0 };
    let arc_start = r * (1.0 - alpha.sin());
    let t = (alpha * 0.5).tan();
    let ab = (p - arc_start - c).max(0.0);
    let b = ab.min(0.75 * r * t * (1.0 + t * t));
    let a = (ab - b).max(0.0);
    CornerGeometry {
        r,
        p,
        alpha,
        beta,
        d,
        arc_start,
        a,
        b,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point2 {
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CornerSegments {
    pub start: Point2,
    pub ctrl1: Point2,
    pub ctrl2: Point2,
    pub arc_start: Point2,
    pub arc_end: Point2,
    pub ctrl3: Point2,
    pub ctrl4: Point2,
    pub end: Point2,
    pub has_shoulder: bool,
}

/// Builds the 4 clockwise G2 squircle corners for rectangle `(x, y, width, height)`.
pub fn squircle_corners(
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    g: CornerGeometry,
) -> [CornerSegments; 4] {
    let right = x + width;
    let bottom = y + height;
    let origins = [(right, y), (right, bottom), (x, bottom), (x, y)];
    let turns = [(1.0, 0.0), (0.0, 1.0), (-1.0, 0.0), (0.0, -1.0)];
    let has_shoulder = g.alpha > 1e-6;

    std::array::from_fn(|i| {
        let (ox, oy) = origins[i];
        let (cos, sin) = turns[i];
        let at = |u: f64, v: f64| Point2 {
            x: (ox + cos * u - sin * v) as f32,
            y: (oy + sin * u + cos * v) as f32,
        };
        CornerSegments {
            start: at(-g.p, 0.0),
            ctrl1: at(-g.p + g.a, 0.0),
            ctrl2: at(-g.p + g.a + g.b, 0.0),
            arc_start: at(-g.arc_start, g.d),
            arc_end: at(-g.d, g.arc_start),
            ctrl3: at(0.0, g.p - g.a - g.b),
            ctrl4: at(0.0, g.p - g.a),
            end: at(0.0, g.p),
            has_shoulder,
        }
    })
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CubicSegment {
    pub p0: Point2,
    pub c1: Point2,
    pub c2: Point2,
    pub p3: Point2,
}

/// Computes MonotoneX (Fritsch-Carlson) cubic Bézier spline segments for sparkline values.
/// Single-point and constant-value series expand across the full width (never collapsing to a dot).
pub fn monotone_sparkline(
    values: &[f64],
    x_min: f64,
    x_max: f64,
    y_top: f64,
    y_bottom: f64,
    prev_bounds: Option<(f64, f64)>,
) -> Option<(Vec<CubicSegment>, (f64, f64))> {
    if values.is_empty() {
        return None;
    }
    let pts: Vec<f64> = if values.len() == 1 {
        vec![values[0], values[0]]
    } else {
        values.to_vec()
    };
    let low = pts.iter().copied().fold(f64::INFINITY, f64::min);
    let high = pts.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let span = 8.0_f64.max(high * 0.25).max((high - low) * 1.22);
    let center = (high + low) * 0.5;
    let target = (center - span * 0.5, center + span * 0.5);
    let smoothed = match prev_bounds {
        Some((b0, b1)) => (b0 * 0.68 + target.0 * 0.32, b1 * 0.68 + target.1 * 0.32),
        None => target,
    };
    let bottom = (low - span * 0.08).min(smoothed.0);
    let top = (high + span * 0.08).max(smoothed.1);
    let range = (top - bottom).max(1e-6);

    let n = pts.len();
    let xy: Vec<(f64, f64)> = pts
        .iter()
        .enumerate()
        .map(|(i, &v)| {
            let x = x_min + (x_max - x_min) * (i as f64) / ((n - 1) as f64);
            let y = y_bottom - (y_bottom - y_top) * (v - bottom) / range;
            (x, y)
        })
        .collect();

    let slopes: Vec<f64> = (0..n - 1)
        .map(|i| (xy[i + 1].1 - xy[i].1) / (xy[i + 1].0 - xy[i].0))
        .collect();
    let mut tangents = vec![0.0; n];
    tangents[0] = slopes[0];
    tangents[n - 1] = slopes[n - 2];
    for i in 1..n - 1 {
        if slopes[i - 1] * slopes[i] > 0.0 {
            tangents[i] = 0.5 * (slopes[i - 1] + slopes[i]);
        }
    }
    for (i, &s) in slopes.iter().enumerate() {
        if s == 0.0 {
            tangents[i] = 0.0;
            tangents[i + 1] = 0.0;
        } else {
            let len = (tangents[i] / s).hypot(tangents[i + 1] / s);
            if len > 3.0 {
                let scale = 3.0 / len;
                tangents[i] *= scale;
                tangents[i + 1] *= scale;
            }
        }
    }

    let segments = (0..n - 1)
        .map(|i| {
            let (x0, y0) = xy[i];
            let (x1, y1) = xy[i + 1];
            let dx = (x1 - x0) / 3.0;
            CubicSegment {
                p0: Point2 {
                    x: x0 as f32,
                    y: y0 as f32,
                },
                c1: Point2 {
                    x: (x0 + dx) as f32,
                    y: (y0 + dx * tangents[i]) as f32,
                },
                c2: Point2 {
                    x: (x1 - dx) as f32,
                    y: (y1 - dx * tangents[i + 1]) as f32,
                },
                p3: Point2 {
                    x: x1 as f32,
                    y: y1 as f32,
                },
            }
        })
        .collect();

    Some((segments, smoothed))
}
