//! Monotonic streaming text window and exact same-model rate aggregation.
//! Mirrors the machine-checked Lean 4 contract in `formal/T3HudFormal/StreamWindow.lean`.

use serde::{Deserialize, Serialize};

pub const MAX_GAP_MS: u64 = 8_000;
pub const MIN_WINDOW_MS: u64 = 250;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StreamKey {
    pub thread_id: String,
    pub run_id: String,
    pub model_id: String,
    pub item_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowEmit {
    pub item_id: String,
    pub ended_at_ms: u64,
    pub duration_ms: u64,
    pub delta_text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveTextWindow {
    key: Option<StreamKey>,
    committed_prefix: String,
    watermark_ms: u64,
    last_emit: Option<WindowEmit>,
}

impl LiveTextWindow {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.key = None;
        self.committed_prefix.clear();
        self.watermark_ms = 0;
        self.last_emit = None;
    }

    pub fn watermark_ms(&self) -> u64 {
        self.watermark_ms
    }

    pub fn committed_prefix(&self) -> &str {
        &self.committed_prefix
    }

    /// Observe a streaming text update with exact millisecond timestamps.
    /// Guaranteed by Lean 4 contract:
    /// - Late/replayed events (`stamp_ms < watermark_ms`) never rewind `committed_prefix` or `watermark_ms`.
    /// - Truncated/non-prefix arrivals on the active key never rewind baseline.
    /// - Every committed character is emitted at most once (eliminating P1 #2 double-count).
    pub fn observe(
        &mut self,
        key: &StreamKey,
        text: &str,
        stamp_ms: u64,
        now_ms: u64,
        started_ms: Option<u64>,
    ) -> Option<WindowEmit> {
        if stamp_ms > now_ms || now_ms - stamp_ms > MAX_GAP_MS {
            self.clear();
            return None;
        }

        if self.key.as_ref() == Some(key) {
            if stamp_ms < self.watermark_ms {
                return None;
            }
            if text == self.committed_prefix {
                return if now_ms.saturating_sub(self.watermark_ms) <= MAX_GAP_MS {
                    self.last_emit.clone()
                } else {
                    None
                };
            }
            let dt = stamp_ms - self.watermark_ms;
            if let Some(delta) = text.strip_prefix(&self.committed_prefix) {
                if dt > 0 && dt <= MAX_GAP_MS {
                    if dt < MIN_WINDOW_MS {
                        return self.last_emit.clone();
                    }
                    let emit = WindowEmit {
                        item_id: key.item_id.clone(),
                        ended_at_ms: stamp_ms,
                        duration_ms: dt,
                        delta_text: delta.to_owned(),
                    };
                    self.committed_prefix = text.to_owned();
                    self.watermark_ms = stamp_ms;
                    self.last_emit = Some(emit.clone());
                    return Some(emit);
                } else {
                    // dt == 0 or dt > MAX_GAP_MS: advance baseline without bogus rate.
                    self.committed_prefix = text.to_owned();
                    self.watermark_ms = stamp_ms;
                    self.last_emit = None;
                    return None;
                }
            }
            // Non-prefix arrival on active key: never rewind!
            return None;
        }

        // New stream key.
        self.key = Some(key.clone());
        self.committed_prefix = text.to_owned();
        self.watermark_ms = stamp_ms;
        if let Some(st) = started_ms {
            if stamp_ms >= st {
                let dt = stamp_ms - st;
                if (MIN_WINDOW_MS..=MAX_GAP_MS).contains(&dt) && !text.is_empty() {
                    let emit = WindowEmit {
                        item_id: key.item_id.clone(),
                        ended_at_ms: stamp_ms,
                        duration_ms: dt,
                        delta_text: text.to_owned(),
                    };
                    self.last_emit = Some(emit.clone());
                    return Some(emit);
                }
            }
        }
        self.last_emit = None;
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RateSample {
    pub model_id: String,
    pub tokens: u64,
    pub duration_ms: u64,
    pub ended_at_ms: u64,
}

/// Exact tenths-of-tok/s matching `T3HudFormal.rateTenths`.
pub fn rate_tenths(tokens: u64, duration_ms: u64) -> u64 {
    if duration_ms == 0 {
        0
    } else {
        (tokens.saturating_mul(10_000) + duration_ms / 2) / duration_ms
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RateStats {
    pub sample_count: usize,
    pub last_rate_tenths: Option<u64>,
    pub avg_rate_tenths: Option<u64>,
    pub peak_rate_tenths: Option<u64>,
    pub last_tokens: Option<u64>,
    pub last_duration_ms: Option<u64>,
    pub last_ended_at_ms: Option<u64>,
    pub total_tokens: u64,
    pub total_duration_ms: u64,
    pub history_tenths: Vec<u64>,
}

pub fn compute_rate_stats(samples: &[RateSample], model_id: &str) -> RateStats {
    let filtered: Vec<&RateSample> = samples
        .iter()
        .filter(|s| s.model_id == model_id && s.duration_ms > 0)
        .collect();
    let Some(last) = filtered.last() else {
        return RateStats {
            sample_count: 0,
            last_rate_tenths: None,
            avg_rate_tenths: None,
            peak_rate_tenths: None,
            last_tokens: None,
            last_duration_ms: None,
            last_ended_at_ms: None,
            total_tokens: 0,
            total_duration_ms: 0,
            history_tenths: Vec::new(),
        };
    };
    let total_tokens: u64 = filtered.iter().map(|s| s.tokens).sum();
    let total_duration_ms: u64 = filtered.iter().map(|s| s.duration_ms).sum();
    let rates: Vec<u64> = filtered
        .iter()
        .map(|s| rate_tenths(s.tokens, s.duration_ms))
        .collect();
    let peak = rates.iter().copied().max().unwrap_or(0);
    let tail_start = rates.len().saturating_sub(16);
    RateStats {
        sample_count: filtered.len(),
        last_rate_tenths: Some(rate_tenths(last.tokens, last.duration_ms)),
        avg_rate_tenths: Some(rate_tenths(total_tokens, total_duration_ms)),
        peak_rate_tenths: Some(peak),
        last_tokens: Some(last.tokens),
        last_duration_ms: Some(last.duration_ms),
        last_ended_at_ms: Some(last.ended_at_ms),
        total_tokens,
        total_duration_ms,
        history_tenths: rates[tail_start..].to_vec(),
    }
}
