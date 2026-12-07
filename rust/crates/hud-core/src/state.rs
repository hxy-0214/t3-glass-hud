//! Six-state atmosphere classification, independent low-quota alert,
//! and exact OKLab-blended six-state color palettes from `DESIGN.md`.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityState {
    Idle,
    Working,
    Reasoning,
    Streaming,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AtmosphereState {
    Standby,
    Idle,
    Thinking,
    Streaming,
    Warning,
    Critical,
}

/// Mirrors `T3HudFormal.classifyAtmosphere` (percentages in tenths: 920 = 92.0%).
pub fn classify_atmosphere(
    has_active: bool,
    is_generating: bool,
    activity: ActivityState,
    used_pct_x10: Option<u32>,
    warn_pct_x10: u32,
) -> AtmosphereState {
    if !has_active {
        return AtmosphereState::Standby;
    }
    if let Some(pct) = used_pct_x10 {
        if pct >= 920 {
            return AtmosphereState::Critical;
        }
        if pct >= warn_pct_x10 {
            return AtmosphereState::Warning;
        }
    }
    if !is_generating {
        return AtmosphereState::Idle;
    }
    match activity {
        ActivityState::Streaming => AtmosphereState::Streaming,
        ActivityState::Reasoning | ActivityState::Working | ActivityState::Idle => {
            AtmosphereState::Thinking
        }
    }
}

/// Mirrors `T3HudFormal.isLowWeeklyQuota`: `<= 15.0%` (including `0%`), independent of AtmosphereState.
pub fn is_low_weekly_quota(remaining_pct_x10: Option<u32>) -> bool {
    matches!(remaining_pct_x10, Some(pct) if pct <= 150)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Rgba {
    pub const fn hex(rgb: u32, a: f32) -> Self {
        Self {
            r: ((rgb >> 16) & 0xFF) as f32 / 255.0,
            g: ((rgb >> 8) & 0xFF) as f32 / 255.0,
            b: (rgb & 0xFF) as f32 / 255.0,
            a,
        }
    }

    pub const fn with_alpha(self, a: f32) -> Self {
        Self { a, ..self }
    }
}

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn rgb_to_oklab(c: Rgba) -> [f32; 3] {
    let r = srgb_to_linear(c.r);
    let g = srgb_to_linear(c.g);
    let b = srgb_to_linear(c.b);
    let l = (0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    [
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    ]
}

fn oklab_to_rgb(lab: [f32; 3], a: f32) -> Rgba {
    let l_ = lab[0] + 0.396_337_78 * lab[1] + 0.215_803_76 * lab[2];
    let m_ = lab[0] - 0.105_561_346 * lab[1] - 0.063_854_17 * lab[2];
    let s_ = lab[0] - 0.089_484_18 * lab[1] - 1.291_485_5 * lab[2];
    let l = l_ * l_ * l_;
    let m = m_ * m_ * m_;
    let s = s_ * s_ * s_;
    Rgba {
        r: linear_to_srgb(4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s),
        g: linear_to_srgb(-1.268_438 * l + 2.609_757_4 * m - 0.341_319_38 * s),
        b: linear_to_srgb(-0.004_196_086_3 * l - 0.703_418_6 * m + 1.707_614_7 * s),
        a,
    }
}

/// Matches CSS `color-mix(in oklab, a, b t)` used in `web/app.js`.
pub fn mix_oklab(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let t = t.clamp(0.0, 1.0);
    let la = rgb_to_oklab(a);
    let lb = rgb_to_oklab(b);
    oklab_to_rgb(
        [
            la[0] + (lb[0] - la[0]) * t,
            la[1] + (lb[1] - la[1]) * t,
            la[2] + (lb[2] - la[2]) * t,
        ],
        a.a + (b.a - a.a) * t,
    )
}

#[derive(Debug, Clone, Copy)]
pub struct EdgeMotionProfile {
    pub lap_ms: f32,
    pub breath_ms: f32,
    pub depth: f32,
    pub peak: f32,
    pub valleys: [f32; 2],
    pub echo: f32,
    pub caustic: f32,
}

#[derive(Debug, Clone, Copy)]
pub struct StatePalette {
    pub state: AtmosphereState,
    pub edge: [Rgba; 5],
    pub arc: [Rgba; 3],
    pub spark: [Rgba; 3],
    pub bar: [Rgba; 3],
    pub caustic: [Rgba; 3],
    pub motion: EdgeMotionProfile,
}

pub const LOW_QUOTA_BAR: [Rgba; 2] = [Rgba::hex(0xf97316, 1.0), Rgba::hex(0xf43f5e, 1.0)];

const CORAL_EDGE: [Rgba; 5] = [
    Rgba::hex(0xffe4e6, 1.0),
    Rgba::hex(0xfb7185, 1.0),
    Rgba::hex(0xf43f5e, 1.0),
    Rgba::hex(0xbe123c, 1.0),
    Rgba::hex(0xfda4af, 1.0),
];

const CRIT_ARC: [Rgba; 3] = [
    Rgba::hex(0xffe4e6, 1.0),
    Rgba::hex(0xfb7185, 1.0),
    Rgba::hex(0xf43f5e, 1.0),
];
const CRIT_SPARK: [Rgba; 3] = [
    Rgba::hex(0xfb923c, 1.0),
    Rgba::hex(0xfb7185, 1.0),
    Rgba::hex(0xfda4af, 1.0),
];
const CRIT_BAR: [Rgba; 3] = CRIT_SPARK;

fn smoothstep(v: f32) -> f32 {
    let t = v.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Computes the synchronized six-state gradient palette for all HUD gauges
/// (edge glow, context ring, sparkline, caustic, status dot, healthy weekly bars).
pub fn resolve_palette(state: AtmosphereState, usage_pct: f32, warn_threshold: f32) -> StatePalette {
    let thermal = matches!(state, AtmosphereState::Warning | AtmosphereState::Critical);
    let warm_start = (warn_threshold + 7.0).min(91.0);
    let warm = if thermal {
        smoothstep((usage_pct - warm_start) / (92.0 - warm_start).max(1.0))
    } else {
        0.0
    };

    let (base_edge, base_arc, base_spark, base_bar, mut motion) = match state {
        AtmosphereState::Standby => (
            [Rgba::hex(0xcbd5e1, 1.0); 5],
            [
                Rgba::hex(0xe2e8f0, 1.0),
                Rgba::hex(0xcbd5e1, 1.0),
                Rgba::hex(0x94a3b8, 1.0),
            ],
            [
                Rgba::hex(0x94a3b8, 1.0),
                Rgba::hex(0xcbd5e1, 1.0),
                Rgba::hex(0xe2e8f0, 1.0),
            ],
            [
                Rgba::hex(0x94a3b8, 1.0),
                Rgba::hex(0xcbd5e1, 1.0),
                Rgba::hex(0xe2e8f0, 1.0),
            ],
            EdgeMotionProfile {
                lap_ms: 0.0,
                breath_ms: 0.0,
                depth: 0.0,
                peak: 0.0,
                valleys: [0.0, 0.0],
                echo: 0.0,
                caustic: 0.10,
            },
        ),
        AtmosphereState::Idle => (
            [
                Rgba::hex(0xe0f2fe, 1.0),
                Rgba::hex(0x93c5fd, 1.0),
                Rgba::hex(0x38bdf8, 1.0),
                Rgba::hex(0x60a5fa, 1.0),
                Rgba::hex(0xbae6fd, 1.0),
            ],
            [
                Rgba::hex(0xf0f9ff, 1.0),
                Rgba::hex(0x93c5fd, 1.0),
                Rgba::hex(0x38bdf8, 1.0),
            ],
            [
                Rgba::hex(0x60a5fa, 1.0),
                Rgba::hex(0x7dd3fc, 1.0),
                Rgba::hex(0xbae6fd, 1.0),
            ],
            [
                Rgba::hex(0x60a5fa, 1.0),
                Rgba::hex(0x93c5fd, 1.0),
                Rgba::hex(0xbae6fd, 1.0),
            ],
            EdgeMotionProfile {
                lap_ms: 7200.0,
                breath_ms: 4400.0,
                depth: 0.56,
                peak: 0.46,
                valleys: [0.12, 0.08],
                echo: 0.37,
                caustic: 0.24,
            },
        ),
        AtmosphereState::Thinking => (
            [
                Rgba::hex(0xede9fe, 1.0),
                Rgba::hex(0xa78bfa, 1.0),
                Rgba::hex(0x60a5fa, 1.0),
                Rgba::hex(0x7363ed, 1.0),
                Rgba::hex(0xc4b5fd, 1.0),
            ],
            [
                Rgba::hex(0xf5f3ff, 1.0),
                Rgba::hex(0xc084fc, 1.0),
                Rgba::hex(0x38bdf8, 1.0),
            ],
            [
                Rgba::hex(0x38bdf8, 1.0),
                Rgba::hex(0x818cf8, 1.0),
                Rgba::hex(0xc084fc, 1.0),
            ],
            [
                Rgba::hex(0x38bdf8, 1.0),
                Rgba::hex(0x818cf8, 1.0),
                Rgba::hex(0xc4b5fd, 1.0),
            ],
            EdgeMotionProfile {
                lap_ms: 3800.0,
                breath_ms: 2600.0,
                depth: 1.0,
                peak: 0.94,
                valleys: [0.24, 0.20],
                echo: 0.76,
                caustic: 0.42,
            },
        ),
        AtmosphereState::Streaming => (
            [
                Rgba::hex(0xecfeff, 1.0),
                Rgba::hex(0x34d399, 1.0),
                Rgba::hex(0x38bdf8, 1.0),
                Rgba::hex(0x0d9488, 1.0),
                Rgba::hex(0x5eead4, 1.0),
            ],
            [
                Rgba::hex(0xecfeff, 1.0),
                Rgba::hex(0x5eead4, 1.0),
                Rgba::hex(0x38bdf8, 1.0),
            ],
            [
                Rgba::hex(0x38bdf8, 1.0),
                Rgba::hex(0x2dd4bf, 1.0),
                Rgba::hex(0x34d399, 1.0),
            ],
            [
                Rgba::hex(0x38bdf8, 1.0),
                Rgba::hex(0x2dd4bf, 1.0),
                Rgba::hex(0x6ee7b7, 1.0),
            ],
            EdgeMotionProfile {
                lap_ms: 2600.0,
                breath_ms: 2000.0,
                depth: 1.0,
                peak: 0.96,
                valleys: [0.22, 0.18],
                echo: 0.76,
                caustic: 0.62,
            },
        ),
        AtmosphereState::Warning | AtmosphereState::Critical => (
            [
                Rgba::hex(0xfef3c7, 1.0),
                Rgba::hex(0xfbbf24, 1.0),
                Rgba::hex(0xfb923c, 1.0),
                Rgba::hex(0xea580c, 1.0),
                Rgba::hex(0xfcd34d, 1.0),
            ],
            [
                Rgba::hex(0xfef9c3, 1.0),
                Rgba::hex(0xfbbf24, 1.0),
                Rgba::hex(0xf97316, 1.0),
            ],
            [
                Rgba::hex(0xf97316, 1.0),
                Rgba::hex(0xfbbf24, 1.0),
                Rgba::hex(0xfde68a, 1.0),
            ],
            [
                Rgba::hex(0xf59e0b, 1.0),
                Rgba::hex(0xfbbf24, 1.0),
                Rgba::hex(0xfde68a, 1.0),
            ],
            EdgeMotionProfile {
                lap_ms: 3200.0,
                breath_ms: 2300.0,
                depth: 1.0,
                peak: 0.96,
                valleys: [0.24, 0.20],
                echo: 0.76,
                caustic: 0.56,
            },
        ),
    };

    let edge = if thermal {
        std::array::from_fn(|i| mix_oklab(base_edge[i], CORAL_EDGE[i], warm))
    } else {
        base_edge
    };
    let arc = if thermal {
        std::array::from_fn(|i| mix_oklab(base_arc[i], CRIT_ARC[i], warm))
    } else {
        base_arc
    };
    let spark = if thermal {
        std::array::from_fn(|i| mix_oklab(base_spark[i], CRIT_SPARK[i], warm))
    } else {
        base_spark
    };
    let bar = if thermal {
        std::array::from_fn(|i| mix_oklab(base_bar[i], CRIT_BAR[i], warm))
    } else {
        base_bar
    };
    motion.caustic += 0.08 * warm;

    let caustic = if state == AtmosphereState::Standby {
        arc
    } else if state == AtmosphereState::Thinking {
        [Rgba::hex(0xf5d0fe, 1.0), edge[1], edge[2]]
    } else {
        [edge[0], edge[1], edge[2]]
    };

    StatePalette {
        state,
        edge,
        arc,
        spark,
        bar,
        caustic,
        motion,
    }
}
