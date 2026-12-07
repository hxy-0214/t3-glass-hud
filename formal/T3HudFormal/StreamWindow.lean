namespace T3HudFormal

/-- Constants matching `stream_rate.py` in exact integer milliseconds. -/
def maxGapMs : Nat := 8000
def minWindowMs : Nat := 250

/-- Key identifying one streaming item inside one run & model. -/
structure StreamKey where
  threadId : String
  runId : String
  modelId : String
  itemId : String
  deriving DecidableEq, Repr

/-- Emitted delta window consumed by the tokenizer/rate estimator. -/
structure WindowEmit where
  itemId : String
  endedAtMs : Nat
  durationMs : Nat
  deltaChars : List Char
  deriving DecidableEq, Repr

/-- State of the monotonic streaming text window. -/
structure LiveWindowState where
  key : Option StreamKey
  committedPrefix : List Char
  watermarkMs : Nat
  lastEmit : Option WindowEmit
  deriving DecidableEq, Repr

def LiveWindowState.empty : LiveWindowState :=
  { key := none, committedPrefix := [], watermarkMs := 0, lastEmit := none }

/-- Check if `xs` is a prefix of `ys` (computable, exact). -/
def isPrefixChars : List Char → List Char → Bool
  | [], _ => true
  | _ :: _, [] => false
  | x :: xs, y :: ys => (x == y) && isPrefixChars xs ys

theorem isPrefixChars_refl (xs : List Char) : isPrefixChars xs xs = true := by
  induction xs with
  | nil => rfl
  | cons x xs ih => simp [isPrefixChars, ih]

theorem isPrefixChars_len_le {xs ys : List Char} (h : isPrefixChars xs ys = true) :
    xs.length ≤ ys.length := by
  induction xs generalizing ys with
  | nil => simp
  | cons x xs ih =>
      cases ys with
      | nil => simp [isPrefixChars] at h
      | cons y ys =>
          simp [isPrefixChars] at h
          have := ih h.2
          simp only [List.length_cons]
          omega

/--
Monotonic streaming observation transition (eliminates P1 #2 replay double-count).
Key invariants:
1. Out-of-order / late events (`stampMs < s.watermarkMs`) for the active key NEVER rewind
   `committedPrefix` or `watermarkMs`, and emit `none`.
2. Even for an in-order event whose text is NOT an extension of `committedPrefix`
   (e.g. stale truncated snapshot), we NEVER shrink `committedPrefix`.
3. Every emitted `deltaChars` equals the exact newly committed suffix `text.drop s.committedPrefix.length`,
   advancing `committedPrefix := text` and `watermarkMs := stampMs` atomically.
-/
def observeStream
    (s : LiveWindowState)
    (key : StreamKey)
    (text : List Char)
    (stampMs : Nat)
    (nowMs : Nat)
    (startedMs : Option Nat) : LiveWindowState × Option WindowEmit :=
  if stampMs > nowMs || nowMs - stampMs > maxGapMs then
    (LiveWindowState.empty, none)
  else if s.key == some key then
    -- Same item: enforce strict monotonicity of watermark and committed prefix.
    if stampMs < s.watermarkMs then
      (s, none)
    else if text == s.committedPrefix then
      -- Identical text; preserve cached window only if still fresh.
      if nowMs - s.watermarkMs ≤ maxGapMs then (s, s.lastEmit) else (s, none)
    else
      let dt := stampMs - s.watermarkMs
      if isPrefixChars s.committedPrefix text && dt > 0 && dt ≤ maxGapMs then
        if dt < minWindowMs then
          -- Wait until >= 250ms accumulated; do NOT advance committedPrefix yet so no chars are lost.
          (s, s.lastEmit)
        else
          let delta := text.drop s.committedPrefix.length
          let emit : WindowEmit := {
            itemId := key.itemId
            endedAtMs := stampMs
            durationMs := dt
            deltaChars := delta
          }
          ({ key := some key, committedPrefix := text, watermarkMs := stampMs, lastEmit := some emit },
           some emit)
      else if isPrefixChars s.committedPrefix text then
        -- Either dt == 0 or dt > maxGapMs: advance baseline without emitting a bogus rate.
        ({ key := some key, committedPrefix := text, watermarkMs := stampMs, lastEmit := none }, none)
      else
        -- Truncated / non-prefix arrival on same key: ignore rather than rewinding baseline!
        (s, none)
  else
    -- New stream item: if startedMs is valid and >= 250ms elapsed, immediately emit initial delta.
    match startedMs with
    | some st =>
        if stampMs ≥ st && stampMs - st ≥ minWindowMs && stampMs - st ≤ maxGapMs && !text.isEmpty then
          let emit : WindowEmit := {
            itemId := key.itemId
            endedAtMs := stampMs
            durationMs := stampMs - st
            deltaChars := text
          }
          ({ key := some key, committedPrefix := text, watermarkMs := stampMs, lastEmit := some emit },
           some emit)
        else
          ({ key := some key, committedPrefix := text, watermarkMs := stampMs, lastEmit := none }, none)
    | none =>
        ({ key := some key, committedPrefix := text, watermarkMs := stampMs, lastEmit := none }, none)

/-- P1 #2 Safety Theorem: out-of-order / late sample on the active key NEVER rewinds state
    and emits nothing. -/
theorem out_of_order_never_rewinds
    (s : LiveWindowState) (key : StreamKey) (text : List Char)
    (stampMs nowMs : Nat) (startedMs : Option Nat)
    (hFresh : stampMs ≤ nowMs ∧ nowMs - stampMs ≤ maxGapMs)
    (hSame : s.key = some key)
    (hLate : stampMs < s.watermarkMs) :
    observeStream s key text stampMs nowMs startedMs = (s, none) := by
  unfold observeStream
  have h1 : (stampMs > nowMs) = false := by
    cases h : decide (stampMs > nowMs) <;> simp_all <;> omega
  have h2 : (nowMs - stampMs > maxGapMs) = false := by
    cases h : decide (nowMs - stampMs > maxGapMs) <;> simp_all <;> omega
  simp [h1, h2, hSame, hLate]

/-- Watermark monotonicity: within a fresh observation on the active key, watermarkMs never decreases. -/
theorem watermark_monotonic
    (s : LiveWindowState) (key : StreamKey) (text : List Char)
    (stampMs nowMs : Nat) (startedMs : Option Nat)
    (hFresh : stampMs ≤ nowMs ∧ nowMs - stampMs ≤ maxGapMs)
    (hSame : s.key = some key) :
    s.watermarkMs ≤ (observeStream s key text stampMs nowMs startedMs).1.watermarkMs := by
  unfold observeStream
  have hCond : (decide (stampMs > nowMs) || decide (nowMs - stampMs > maxGapMs)) = false := by
    simp; omega
  rw [ite_eq_right (by simp [hCond]), ite_eq_left (by simp [hSame])]
  by_cases hLate : stampMs < s.watermarkMs
  · rw [ite_eq_left hLate]; exact Nat.le_refl _
  · rw [ite_eq_right hLate]
    by_cases hEq : (text == s.committedPrefix) = true
    · rw [ite_eq_left hEq]
      split <;> exact Nat.le_refl _
    · rw [ite_eq_right hEq]
      dsimp only
      split
      · split
        · exact Nat.le_refl _
        · dsimp; omega
      · split
        · dsimp; omega
        · exact Nat.le_refl _

/-- Prefix conservation: within a fresh observation on the active key, committedPrefix never shrinks
    and always remains a prefix of the new committedPrefix. -/
theorem committed_prefix_monotonic
    (s : LiveWindowState) (key : StreamKey) (text : List Char)
    (stampMs nowMs : Nat) (startedMs : Option Nat)
    (hFresh : stampMs ≤ nowMs ∧ nowMs - stampMs ≤ maxGapMs)
    (hSame : s.key = some key) :
    isPrefixChars s.committedPrefix (observeStream s key text stampMs nowMs startedMs).1.committedPrefix = true := by
  unfold observeStream
  have hCond : (decide (stampMs > nowMs) || decide (nowMs - stampMs > maxGapMs)) = false := by
    simp; omega
  rw [ite_eq_right (by simp [hCond]), ite_eq_left (by simp [hSame])]
  by_cases hLate : stampMs < s.watermarkMs
  · rw [ite_eq_left hLate]; exact isPrefixChars_refl _
  · rw [ite_eq_right hLate]
    by_cases hEq : (text == s.committedPrefix) = true
    · rw [ite_eq_left hEq]
      split <;> exact isPrefixChars_refl _
    · rw [ite_eq_right hEq]
      dsimp only
      split
      · split
        · exact isPrefixChars_refl _
        · rename_i hBranch _
          simp only [Bool.and_eq_true] at hBranch
          exact hBranch.1.1
      · split
        · assumption
        · exact isPrefixChars_refl _

/-- Exact delta conservation: whenever a fresh same-key transition produces a new delta (advancing
    committedPrefix), the emitted delta length equals the exact prefix length increase! -/
theorem emitted_delta_exact_conservation
    (s : LiveWindowState) (key : StreamKey) (text : List Char)
    (stampMs nowMs : Nat) (startedMs : Option Nat)
    (hFresh : stampMs ≤ nowMs ∧ nowMs - stampMs ≤ maxGapMs)
    (hSame : s.key = some key)
    (hGe : stampMs ≥ s.watermarkMs)
    (hNe : (text == s.committedPrefix) = false)
    (hPfx : isPrefixChars s.committedPrefix text = true)
    (hDtLo : stampMs - s.watermarkMs ≥ minWindowMs)
    (hDtHi : stampMs - s.watermarkMs ≤ maxGapMs) :
    let res := observeStream s key text stampMs nowMs startedMs
    match res.2 with
    | some emit => s.committedPrefix.length + emit.deltaChars.length = res.1.committedPrefix.length
    | none => False := by
  dsimp only
  unfold observeStream
  have hCond : (decide (stampMs > nowMs) || decide (nowMs - stampMs > maxGapMs)) = false := by
    simp; omega
  have hNotLate : ¬ (stampMs < s.watermarkMs) := by omega
  have hDtPos : stampMs - s.watermarkMs > 0 := by unfold minWindowMs at hDtLo; omega
  have hNotShort : ¬ (stampMs - s.watermarkMs < minWindowMs) := by omega
  have hBranch : (isPrefixChars s.committedPrefix text && decide (stampMs - s.watermarkMs > 0) && decide (stampMs - s.watermarkMs ≤ maxGapMs)) = true := by
    simp [hPfx, hDtPos, hDtHi]
  have hLen : s.committedPrefix.length ≤ text.length := isPrefixChars_len_le hPfx
  rw [ite_eq_right (by simp [hCond]), ite_eq_left (by simp [hSame]), ite_eq_right hNotLate,
      ite_eq_right (by simp [hNe])]
  dsimp only
  rw [ite_eq_left hBranch, ite_eq_right hNotShort]
  simp only [List.length_drop]
  omega

/-- Concrete verification of the P1 #2 counterexample trace:
    `(2000ms, "ab") → (1500ms, "a") → (2500ms, "abc")` emits ONLY `["ab", "c"]` (never `["ab", "bc"]`). -/
theorem p1_replay_counterexample_fixed :
    let k : StreamKey := ⟨"T", "run", "M", "item"⟩
    let (s1, e1) := observeStream LiveWindowState.empty k "ab".toList 2000 3000 (some 1000)
    let (s2, e2) := observeStream s1 k "a".toList 1500 3000 (some 1000)
    let (_, e3) := observeStream s2 k "abc".toList 2500 3000 (some 1000)
    (e1.map (·.deltaChars), e2, e3.map (·.deltaChars)) = (some "ab".toList, none, some "c".toList) := by
  native_decide

/-! ### Same-Model Rate Aggregation (Exact Zero vs Missing Distinction) -/

structure RateSample where
  modelId : String
  tokens : Nat
  durationMs : Nat
  endedAtMs : Nat
  deriving DecidableEq, Repr

/-- Rates represented in tenths of tok/s (rounded half-up) so integer arithmetic is exact. -/
def rateTenths (tokens durationMs : Nat) : Nat :=
  if durationMs == 0 then 0
  else (tokens * 10000 + durationMs / 2) / durationMs

structure RateStats where
  sampleCount : Nat
  lastRateTenths : Option Nat
  avgRateTenths : Option Nat
  peakRateTenths : Option Nat
  totalTokens : Nat
  totalDurationMs : Nat
  historyTenths : List Nat
  deriving DecidableEq, Repr

def computeRateStats (samples : List RateSample) (modelId : String) : RateStats :=
  let filtered := samples.filter (fun s => s.modelId == modelId && s.durationMs > 0)
  match filtered.reverse with
  | [] =>
      { sampleCount := 0, lastRateTenths := none, avgRateTenths := none,
        peakRateTenths := none, totalTokens := 0, totalDurationMs := 0, historyTenths := [] }
  | last :: _ =>
      let totTok := filtered.foldl (fun acc s => acc + s.tokens) 0
      let totDur := filtered.foldl (fun acc s => acc + s.durationMs) 0
      let rates := filtered.map (fun s => rateTenths s.tokens s.durationMs)
      let peak := rates.foldl max 0
      let tail16 := rates.drop (rates.length - 16)
      { sampleCount := filtered.length
        lastRateTenths := some (rateTenths last.tokens last.durationMs)
        avgRateTenths := some (rateTenths totTok totDur)
        peakRateTenths := some peak
        totalTokens := totTok
        totalDurationMs := totDur
        historyTenths := tail16 }

/-- Zero-token completed step is preserved as `some 0` (distinct from missing `none`). -/
theorem zero_token_distinct_from_missing (m : String) :
    (computeRateStats [⟨m, 0, 1000, 5000⟩] m).lastRateTenths = some 0
    ∧ (computeRateStats [] m).lastRateTenths = none := by
  simp [computeRateStats, rateTenths]

/-- Cross-model samples are strictly excluded from throughput aggregation. -/
theorem cross_model_excluded (m1 m2 : String) (hNe : m1 ≠ m2) :
    (computeRateStats [⟨m2, 500, 1000, 5000⟩] m1).sampleCount = 0 := by
  unfold computeRateStats
  have h : (m2 == m1) = false := beq_false_of_ne (Ne.symm hNe)
  simp [h]

end T3HudFormal
