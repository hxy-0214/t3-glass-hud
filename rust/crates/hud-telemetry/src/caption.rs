//! Caption matching, model display resolution, effort extraction, and ISO-8601 timestamp parsing.
//! Exact parity with `telemetry.py`.

use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub fn t3_caption(caption: &str) -> String {
    let trimmed = caption.trim();
    let stripped = strip_t3_web_suffix(trimmed);
    if is_t3_home_title(stripped) {
        String::new()
    } else {
        stripped.to_owned()
    }
}

fn is_t3_product_title(s: &str) -> bool {
    let lower = s.trim().to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix("t3 code") else {
        return false;
    };
    let rest = rest.trim_start();
    let rest = if let Some(after_paren) = rest.strip_prefix('(') {
        if let Some(idx) = after_paren.find(')') {
            let chan = &after_paren[..idx];
            if !matches!(chan, "stable" | "beta" | "nightly") {
                return false;
            }
            after_paren[idx + 1..].trim_start()
        } else {
            return false;
        }
    } else {
        rest
    };
    if rest.is_empty() {
        return true;
    }
    let ver = rest.strip_prefix('v').unwrap_or(rest);
    ver.chars()
        .next()
        .is_some_and(|c| c.is_ascii_digit())
        && ver
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+' | '_'))
}

fn is_t3_home_title(s: &str) -> bool {
    is_t3_product_title(s)
}

fn strip_t3_web_suffix(s: &str) -> &str {
    for sep in [" - ", " — ", " – ", " · ", "-", "—", "–", "·"] {
        if let Some(pos) = s.rfind(sep) {
            let rhs = s[pos + sep.len()..].trim();
            if is_t3_product_title(rhs) {
                return s[..pos].trim_end();
            }
        }
    }
    s
}

fn accessible_spoken(cap: &str) -> Option<&str> {
    // Matches `^[^:：/]+(?::\s+|：\s*)(.+)$`
    for (idx, ch) in cap.char_indices() {
        if ch == '/' {
            return None;
        }
        if ch == ':' || ch == '：' {
            if idx == 0 {
                return None;
            }
            let after = &cap[idx + ch.len_utf8()..];
            let trimmed = after.trim_start();
            if trimmed.len() < after.len() && !trimmed.is_empty() {
                return Some(trimmed);
            }
            return None;
        }
    }
    None
}

/// Match desktop and accessible captions without choosing between duplicate threads.
pub fn caption_thread_ids(caption: &str, candidates: &[(String, String, String)]) -> HashSet<String> {
    let bare = t3_caption(caption);
    if bare.is_empty() {
        return HashSet::new();
    }
    let mut caps = vec![bare.as_str()];
    let raw = caption.trim();
    if raw != bare {
        caps.push(raw);
    }
    let mut matches = HashSet::new();
    for cap in caps {
        let spoken = accessible_spoken(cap);
        for (tid, title, project) in candidates {
            if title == cap {
                matches.insert(tid.clone());
                continue;
            }
            if !project.is_empty() {
                let slash = format!("{project} / {title}");
                let dash = format!("{title} - {project}");
                let dot = format!("{project} · {title}");
                if cap == slash || cap == dash || cap == dot || spoken == Some(dash.as_str()) {
                    matches.insert(tid.clone());
                }
            }
        }
    }
    matches
}

pub fn effort_label(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "minimal" => Some("Min"),
        "low" => Some("Low"),
        "medium" => Some("Med"),
        "high" => Some("High"),
        "xhigh" => Some("xHigh"),
        "max" => Some("Max"),
        "ultra" => Some("Ultra"),
        _ => None,
    }
}

pub fn split_model_effort_suffix(slug: &str) -> (Option<&str>, Option<&'static str>) {
    let trimmed = slug.trim();
    for (suffix, label) in [
        ("-minimal", "Min"),
        ("-low", "Low"),
        ("-medium", "Med"),
        ("-high", "High"),
        ("-xhigh", "xHigh"),
        ("-max", "Max"),
        ("-ultra", "Ultra"),
    ] {
        if trimmed.len() > suffix.len()
            && trimmed[trimmed.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
        {
            return (Some(&trimmed[..trimmed.len() - suffix.len()]), Some(label));
        }
    }
    (None, None)
}

pub fn model_base(slug: &str) -> &str {
    split_model_effort_suffix(slug).0.unwrap_or(slug)
}

pub fn known_model_name(slug: &str) -> Option<&'static str> {
    match slug {
        "gemini-flash-worker-agy" => Some("Flash"),
        "gemini-pro-orchestrator" => Some("Orchestrator (Carbon)"),
        "gemini-pro-orchestrator-neon" => Some("Orchestrator (Neon)"),
        "gemini-pro-orchestrator-argon" => Some("Orchestrator (Argon)"),
        "gemini-4-carbon" => Some("Gemini 4 Carbon"),
        "gemini-4-neon" => Some("Gemini 4 Neon"),
        "gemini-4-argon" => Some("Gemini 4 Argon"),
        "gemini-4-hydrogen" => Some("Gemini 4 Hydrogen"),
        "gemini-3.8-flash" => Some("Gemini 3.8 Flash"),
        "claude-opus-5-5" => Some("Claude Opus 5.5"),
        "claude-sonnet-5-5" => Some("Claude Sonnet 5.5"),
        "gpt-oss-120b-medium" => Some("GPT-OSS 120B (Medium)"),
        "gpt-6.2-astra" => Some("GPT-6.2-Astra"),
        "gpt-6.2-sol" => Some("GPT-6.2-Sol"),
        "gpt-6.1-terra" => Some("GPT-6.1 Terra"),
        "gpt-6.1-sol" => Some("GPT-6.1-Sol"),
        "gpt-6-astra" => Some("GPT-6-Astra"),
        "gpt-6-sol" => Some("GPT-6-Sol"),
        "gpt-6-luna" => Some("GPT-6-Luna"),
        "gpt-5.6-sol" => Some("GPT-5.6-Sol"),
        "gpt-5.6-terra" => Some("GPT-5.6-Terra"),
        "gpt-5.6-luna" => Some("GPT-5.6-Luna"),
        _ => None,
    }
}

pub fn model_display_name(slug: Option<&str>, catalog: &HashMap<String, String>) -> Option<String> {
    let s = slug?.trim();
    if s.is_empty() {
        return None;
    }
    let base = model_base(s);
    catalog
        .get(s)
        .cloned()
        .or_else(|| known_model_name(s).map(str::to_owned))
        .or_else(|| catalog.get(base).cloned())
        .or_else(|| known_model_name(base).map(str::to_owned))
        .or_else(|| Some(s.to_owned()))
}

pub fn extract_effort(options: Option<&Value>) -> Option<&'static str> {
    let val = options?;
    if let Some(s) = val.as_str() {
        return effort_label(s);
    }
    if let Some(arr) = val.as_array() {
        for entry in arr {
            let id = entry.get("id").and_then(Value::as_str).unwrap_or("");
            if matches!(
                id.to_ascii_lowercase().as_str(),
                "thought_level" | "reasoningeffort" | "effort" | "reasoning_effort"
            ) {
                if let Some(v) = entry.get("value").and_then(Value::as_str) {
                    if let Some(lbl) = effort_label(v) {
                        return Some(lbl);
                    }
                }
            }
        }
    }
    None
}

pub fn effort_for_model(
    model: Option<&str>,
    selections: &[(Option<&str>, Option<&Value>)],
) -> Option<&'static str> {
    let base = model.map(model_base)?;
    for (slug, opts) in selections {
        let Some(s) = slug else { continue };
        if model_base(s) == base {
            if let Some(e) = extract_effort(*opts).or_else(|| split_model_effort_suffix(s).1) {
                return Some(e);
            }
        }
    }
    None
}

/// Parse ISO-8601 UTC/offset timestamps or numeric epoch into UTC epoch milliseconds.
pub fn parse_iso_timestamp_ms(val: Option<&Value>) -> Option<u64> {
    let v = val?;
    if let Some(n) = v.as_f64() {
        if !n.is_finite() || n < 0.0 {
            return None;
        }
        return Some(if n > 1e12 { n as u64 } else { (n * 1000.0) as u64 });
    }
    let s = v.as_str()?.trim();
    parse_iso_str_ms(s)
}

pub fn parse_iso_str_ms(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || (b[10] != b'T' && b[10] != b' ') {
        return None;
    }
    let year: i64 = s[0..4].parse().ok()?;
    let month: u32 = s[5..7].parse().ok()?;
    let day: u32 = s[8..10].parse().ok()?;
    let hour: i64 = s[11..13].parse().ok()?;
    let min: i64 = s[14..16].parse().ok()?;
    let sec: i64 = s[17..19].parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let mut rest = &s[19..];
    let mut frac_ms: i64 = 0;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits: String = after_dot.chars().take_while(|c| c.is_ascii_digit()).collect();
        rest = &after_dot[digits.len()..];
        if !digits.is_empty() {
            let padded = format!("{digits:0<3}");
            frac_ms = padded[..3].parse().unwrap_or(0);
        }
    }
    let tz_offset_sec: i64 = if rest.is_empty() || rest == "Z" || rest == "z" {
        0
    } else if (rest.starts_with('+') || rest.starts_with('-')) && rest.len() >= 6 {
        let sign = if rest.starts_with('+') { 1 } else { -1 };
        let th: i64 = rest[1..3].parse().ok()?;
        let tm: i64 = rest[4..6].parse().ok()?;
        sign * (th * 3600 + tm * 60)
    } else {
        return None;
    };

    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + hour * 3600 + min * 60 + sec - tz_offset_sec;
    if secs < 0 {
        return None;
    }
    Some((secs as u64) * 1000 + frac_ms as u64)
}

/// Howard Hinnant's civil-to-days algorithm (exact proleptic Gregorian).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400) as u64;
    let m = m as u64;
    let d = d as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + (doe as i64) - 719_468
}
