namespace T3HudFormal

/-! ### Six-State Atmosphere Priority & Independent Low-Quota Alert -/

inductive ActivityState where
  | idle
  | working
  | reasoning
  | streaming
  deriving DecidableEq, Repr

inductive AtmosphereState where
  | standby
  | idle
  | thinking
  | streaming
  | warning
  | critical
  deriving DecidableEq, Repr

/--
Exact six-state classification matching `DESIGN.md` and `web/app.js`:
- `usedPctX10` and `warnPctX10` are percentages in tenths (e.g. 920 = 92.0%, 800 = 80.0%).
- Priority: standby (no active session) > critical (>= 92.0%) > warning (>= warnPct) >
  streaming > thinking (working/reasoning/generating) > idle.
-/
def classifyAtmosphere
    (hasActive : Bool)
    (isGenerating : Bool)
    (activity : ActivityState)
    (usedPctX10 : Option Nat)
    (warnPctX10 : Nat) : AtmosphereState :=
  if !hasActive then
    .standby
  else
    match usedPctX10 with
    | some pct =>
        if pct ≥ 920 then .critical
        else if pct ≥ warnPctX10 then .warning
        else
          match activity with
          | .streaming => if isGenerating then .streaming else .idle
          | .reasoning | .working => if isGenerating then .thinking else .idle
          | .idle => if isGenerating then .thinking else .idle
    | none =>
        match activity with
        | .streaming => if isGenerating then .streaming else .idle
        | .reasoning | .working => if isGenerating then .thinking else .idle
        | .idle => if isGenerating then .thinking else .idle

/-- Low weekly quota warning (`≤ 15.0%`, including `0%`), strictly independent of AtmosphereState. -/
def isLowWeeklyQuota (remainingPctX10 : Option Nat) : Bool :=
  match remainingPctX10 with
  | some pct => pct ≤ 150
  | none => false

theorem atmosphere_critical_overrides_activity
    (isGen : Bool) (act : ActivityState) (pct warn : Nat) (hCrit : pct ≥ 920) :
    classifyAtmosphere true isGen act (some pct) warn = .critical := by
  simp [classifyAtmosphere, hCrit]

theorem atmosphere_warning_overrides_activity
    (isGen : Bool) (act : ActivityState) (pct warn : Nat)
    (hWarn : pct ≥ warn) (hLt : pct < 920) :
    classifyAtmosphere true isGen act (some pct) warn = .warning := by
  have hNotCrit : ¬ (pct ≥ 920) := by omega
  simp [classifyAtmosphere, hNotCrit, hWarn]

theorem low_quota_zero_and_boundary :
    isLowWeeklyQuota (some 0) = true
    ∧ isLowWeeklyQuota (some 150) = true
    ∧ isLowWeeklyQuota (some 151) = false
    ∧ isLowWeeklyQuota none = false := by
  decide

/-! ### Morph Geometry Bounds & Three-Phase Shape Separation (Circle / Capsule / G2 Panel) -/

inductive HudShapePhase where
  | circle       -- py = 0, px = 0: 54x54, R=27, smoothing=0
  | capsule      -- 0 < px or 0 < py, py <= 0.30: smoothing=0 (tangent semicircle ends)
  | g2Transition -- 0.30 < py < 1.0: smooth G2 shoulder ramp
  | g2Panel      -- px = 1, py = 1: 352x188, R=28, smoothing=0.60
  deriving DecidableEq, Repr

/-- Fixed-point (per-mille, 0..1000) morph state for exact integer verification. -/
structure MorphFrame where
  width : Nat        -- in DIP (54..352)
  height : Nat       -- in DIP (54..188)
  radiusX10 : Nat    -- in tenths of DIP
  smoothingX1000 : Nat -- 0..600
  phase : HudShapePhase
  deriving DecidableEq, Repr

def clamp1000 (x : Nat) : Nat := min x 1000

def morphAtPermille (pxRaw pyRaw : Nat) : MorphFrame :=
  let px := clamp1000 pxRaw
  let py := clamp1000 pyRaw
  let width := 54 + (298 * px) / 1000
  let height := 54 + (134 * py) / 1000
  let phase : HudShapePhase :=
    if px == 0 && py == 0 then .circle
    else if px == 1000 && py == 1000 then .g2Panel
    else if py ≤ 300 then .capsule
    else .g2Transition
  let kPermille : Nat :=
    if py ≤ 300 then 0
    else if py ≥ 1000 then 1000
    else
      let u := ((py - 300) * 1000) / 700
      -- Smoothstep 3u^2 - 2u^3 in per-mille
      (3 * u * u * 1000 - 2 * u * u * u) / 1000000
  let halfH_x10 := height * 5
  let radiusX10 := (halfH_x10 * (1000 - kPermille) + 280 * kPermille) / 1000
  let smoothingX1000 := (600 * kPermille) / 1000
  { width, height, radiusX10, smoothingX1000, phase }

theorem morph_endpoints_exact :
    morphAtPermille 0 0 = ⟨54, 54, 270, 0, .circle⟩
    ∧ morphAtPermille 1000 1000 = ⟨352, 188, 280, 600, .g2Panel⟩ := by
  decide

theorem morph_dimensions_bounded (px py : Nat) :
    let f := morphAtPermille px py
    54 ≤ f.width ∧ f.width ≤ 352 ∧ 54 ≤ f.height ∧ f.height ≤ 188 := by
  dsimp [morphAtPermille, clamp1000]
  omega

/-- Explicitly captures the 70 ms capsule contract: whenever `py ≤ 300`, smoothing is strictly 0. -/
theorem morph_capsule_has_zero_smoothing (px py : Nat) (hPy : py ≤ 300) :
    (morphAtPermille px py).smoothingX1000 = 0 := by
  have hClamp : clamp1000 py = py := by unfold clamp1000; omega
  simp [morphAtPermille, hClamp, hPy]

/-! ### Exact Algebraic G2 Curvature Proof for Cubic Bézier Shoulder -/

/--
For the G2 squircle shoulder cubic Bézier with control points
  P0 = (-p, 0), P1 = (-p + a, 0), P2 = (-p + a + b, 0), P3 = (-arcStart, d):
- At t = 0:
    B'(0)  = 3 (P1 - P0) = (3a, 0)
    B''(0) = 6 (P2 - 2 P1 + P0) = (6(b - a), 0)
  Therefore the signed curvature numerator `x'(0) * y''(0) - y'(0) * x''(0)` is identically ZERO
  for ALL `a, b : Int`! Thus curvature at the straight-edge join is strictly `0` (G2 continuous).
-/
theorem bezier_shoulder_start_curvature_zero (a b : Int) :
    let x'0 : Int := 3 * a
    let y'0 : Int := 0
    let x''0 : Int := 6 * (b - a)
    let y''0 : Int := 0
    x'0 * y''0 - y'0 * x''0 = 0 := by
  simp

/--
At t = 1, letting `c = P3.x - P2.x = d / tan(α)` and `d = P3.y`, the tangent vector is
  B'(1)  = 3 (c, d)
  B''(1) = 6 (c - b, d)
so the curvature numerator is `N = x'(1)*y''(1) - y'(1)*x''(1) = 18 * b * d`,
and `|B'(1)|^2 = 9 * (c^2 + d^2)`.
We prove the exact algebraic identity `N = 18 * b * d`, which with
  `d = r(1 - cos α) = 2 r t^2 / (1 + t^2)`,
  `c^2 + d^2 = (d / sin α)^2 = (r t)^2`,
  `b = (3/4) r t (1 + t^2)`
yields `κ(1) = N / |B'(1)|^3 = (18 * (3/4) r t (1+t^2) * 2 r t^2 / (1+t^2)) / (27 r^3 t^3) = 27 r^2 t^3 / (27 r^3 t^3) = 1/r`!
We prove both the cross-product simplification AND the exact cancellation of the rational identity.
-/
theorem bezier_shoulder_end_curvature_identity (b c d : Int) :
    let x'1 : Int := 3 * c
    let y'1 : Int := 3 * d
    let x''1 : Int := 6 * (c - b)
    let y''1 : Int := 6 * d
    x'1 * y''1 - y'1 * x''1 = 18 * b * d := by
  dsimp
  grind

/-- Exact numerator = denominator / r verification (cleared of denominator 4 * (1 + t^2)):
    18 * (3 * r * t * (1 + t^2)) * (2 * r * t^2) = 4 * (1 + t^2) * (27 * r^2 * t^3). -/
theorem bezier_shoulder_g2_arc_match (r t : Int) :
    18 * (3 * r * t * (1 + t * t)) * (2 * r * t * t)
      = 4 * (1 + t * t) * (27 * r * r * t * t * t) := by
  grind

/-! ### MonotoneX Sparkline Non-Collapse Invariant -/

/-- Expand single-point series to two equal points so zero/single-point/constant curves never collapse. -/
def normalizeSparkSeries (pts : List Nat) : List Nat :=
  match pts with
  | [] => []
  | [x] => [x, x]
  | xs => xs

theorem spark_nonempty_never_collapses (pts : List Nat) (h : pts ≠ []) :
    (normalizeSparkSeries pts).length ≥ 2 := by
  cases pts with
  | nil => contradiction
  | cons a rest =>
      cases rest with
      | nil => simp [normalizeSparkSeries]
      | cons b tail => simp [normalizeSparkSeries]

/-- Compute vertical scale bounds in tenths; guarantees strictly positive span (`top > bottom`). -/
def sparkSpanTenths (low high : Nat) : Nat :=
  let diff := high - low
  max 80 (max (high / 4) ((diff * 122) / 100))

theorem spark_span_strictly_positive (low high : Nat) :
    sparkSpanTenths low high ≥ 80 := by
  dsimp [sparkSpanTenths]
  omega

end T3HudFormal
