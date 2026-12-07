//! Sub-millisecond local T3 telemetry reader:
//! - Long-lived read-only SQLite WAL connection via Windows built-in `winsqlite3.dll`
//! - `ReadDirectoryChangesW` event watcher on `~/.t3/userdata` (wakes on WAL writes in <1 ms)
//! - Incremental newline-aligned JSONL tailer for Codex sessions
//! - Atomic `settings.json` persistence and background `agy /usage` weekly quota reader

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hud_core::state::ActivityState;
use hud_core::stream::{compute_rate_stats, RateSample, RateStats};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadDirectoryChangesW, FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY,
    FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_EXISTING,
};

use crate::caption::{
    caption_thread_ids, effort_for_model, extract_effort, model_base, model_display_name,
    parse_iso_str_ms, parse_iso_timestamp_ms, split_model_effort_suffix, t3_caption,
};
use crate::sqlite::SqliteConn;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn user_home() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn runtime_root() -> PathBuf {
    user_home().join(".t3-glass-hud")
}

pub fn t3_home() -> PathBuf {
    std::env::var_os("T3CODE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| user_home().join(".t3"))
}

pub fn codex_home() -> PathBuf {
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| user_home().join(".codex"))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HudSettings {
    #[serde(default = "default_free_right")]
    pub free_right: i32,
    #[serde(default = "default_free_bottom")]
    pub free_bottom: i32,
    #[serde(default)]
    pub free_monitor: String,
    #[serde(default = "default_warn_usage_pct")]
    pub warn_usage_pct: u32,
    #[serde(default)]
    pub custom_context_limits: HashMap<String, u64>,
}

fn default_free_right() -> i32 {
    28
}
fn default_free_bottom() -> i32 {
    64
}
fn default_warn_usage_pct() -> u32 {
    80
}

impl Default for HudSettings {
    fn default() -> Self {
        Self {
            free_right: 28,
            free_bottom: 64,
            free_monitor: String::new(),
            warn_usage_pct: 80,
            custom_context_limits: HashMap::new(),
        }
    }
}

impl HudSettings {
    pub fn load(runtime: &Path) -> Self {
        let path = runtime.join("settings.json");
        let Ok(raw) = fs::read_to_string(&path) else {
            return Self::default();
        };
        let mut s: Self = serde_json::from_str(&raw).unwrap_or_default();
        s.warn_usage_pct = s.warn_usage_pct.clamp(50, 98);
        s.free_right = s.free_right.max(0);
        s.free_bottom = s.free_bottom.max(0);
        s
    }

    pub fn save(&self, runtime: &Path) -> Result<(), String> {
        fs::create_dir_all(runtime).map_err(|e| e.to_string())?;
        let path = runtime.join("settings.json");
        let tmp = runtime.join("settings.json.tmp");
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(&tmp, json.as_bytes()).map_err(|e| e.to_string())?;
        fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct LocalActiveReading {
    pub thread_id: String,
    pub title: String,
    pub provider: String,
    pub instance: String,
    pub model_display: Option<String>,
    pub model_id: Option<String>,
    pub worker_model: Option<String>,
    pub effort: Option<String>,
    pub is_generating: bool,
    pub activity_state: ActivityState,
    pub used_tokens: Option<u64>,
    pub max_tokens: Option<u64>,
    pub used_pct_x10: Option<u32>,
    pub cached_pct_x10: Option<u32>,
    pub stats: RateStats,
    pub speed_mode: String,
    pub total_output_tokens: Option<u64>,
    pub total_scope: String,
    pub stream_item: Option<(String, String, u64, Option<u64>)>, // (item_id, text, updated_ms, started_ms)
    pub run_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuotaEntry {
    pub id: String,
    pub label: String,
    pub remaining_pct_x10: u32,
    pub reset_epoch_ms: Option<u64>,
    pub reset_human: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WeeklySnapshot {
    pub codex: Option<QuotaEntry>,
    pub codex_hint: String,
    pub antigravity_groups: Vec<QuotaEntry>,
    pub antigravity_state: String,
    pub antigravity_source: String,
}

struct JsonlTailer {
    path: PathBuf,
    offset: u64,
    last_len: u64,
}

impl JsonlTailer {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            offset: 0,
            last_len: 0,
        }
    }

    fn poll_new_lines(&mut self) -> (Vec<Value>, bool) {
        let Ok(meta) = fs::metadata(&self.path) else {
            return (Vec::new(), false);
        };
        let size = meta.len();
        if size == self.last_len && self.offset == size {
            return (Vec::new(), false);
        }
        let mut reset = size < self.offset;
        if reset {
            self.offset = 0;
        }
        let Ok(mut f) = File::open(&self.path) else {
            return (Vec::new(), false);
        };
        const MAX_WINDOW: u64 = 8 * 1024 * 1024;
        if size.saturating_sub(self.offset) > MAX_WINDOW {
            let start = size - MAX_WINDOW - 1;
            let _ = f.seek(SeekFrom::Start(start));
            let mut reader = BufReader::new(&mut f);
            let mut discard = String::new();
            let _ = reader.read_line(&mut discard);
            self.offset = reader.stream_position().unwrap_or(start);
            reset = true;
        }
        if f.seek(SeekFrom::Start(self.offset)).is_err() {
            return (Vec::new(), reset);
        }
        let mut reader = BufReader::new(f);
        let mut out = Vec::new();
        let mut line = String::new();
        loop {
            line.clear();
            let Ok(n) = reader.read_line(&mut line) else {
                break;
            };
            if n == 0 || !line.ends_with('\n') {
                break;
            }
            self.offset += n as u64;
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                if v.is_object() {
                    out.push(v);
                }
            }
        }
        self.last_len = size;
        (out, reset)
    }
}

#[derive(Default)]
struct CodexProbeCache {
    tailer: Option<JsonlTailer>,
    model: Option<String>,
    model_at_ms: Option<u64>,
    effort: Option<String>,
    effort_at_ms: Option<u64>,
    used_tokens: Option<u64>,
    max_tokens: Option<u64>,
    context_at_ms: Option<u64>,
    cached_pct_x10: Option<u32>,
    total_output_tokens: u64,
    reported_total: Option<u64>,
    step_start_ms: Option<u64>,
    samples: Vec<RateSample>,
    rate_limits: Option<(u64, Value)>,
}

impl CodexProbeCache {
    fn inspect(&mut self, native_id: &str, codex_dir: &Path) {
        if self
            .tailer
            .as_ref()
            .is_none_or(|t| !t.path.to_string_lossy().contains(native_id))
        {
            if let Some(found) = find_codex_session_file(codex_dir, native_id) {
                *self = Self::default();
                self.tailer = Some(JsonlTailer::new(found));
            } else {
                return;
            }
        }
        let Some(tailer) = self.tailer.as_mut() else {
            return;
        };
        let (rows, reset) = tailer.poll_new_lines();
        if reset {
            self.samples.clear();
            self.step_start_ms = None;
            self.reported_total = None;
            self.total_output_tokens = 0;
        }
        for row in rows {
            let ts = parse_iso_timestamp_ms(row.get("timestamp"));
            let rtype = row.get("type").and_then(Value::as_str).unwrap_or("");
            let payload = row.get("payload").unwrap_or(&Value::Null);
            match rtype {
                "turn_context" => {
                    if let Some(m) = payload.get("model").and_then(Value::as_str) {
                        self.model = Some(m.to_owned());
                        self.model_at_ms = ts;
                    }
                    if let Some(e) = payload
                        .get("effort")
                        .or_else(|| payload.get("reasoning_effort"))
                        .and_then(|v| extract_effort(Some(v)))
                    {
                        self.effort = Some(e.to_owned());
                        self.effort_at_ms = ts;
                    }
                    self.step_start_ms = ts;
                }
                "event_msg" => {
                    let et = payload.get("type").and_then(Value::as_str).unwrap_or("");
                    if et == "token_count" {
                        if let Some(rl) = payload.get("rate_limits") {
                            if rl.is_object() {
                                self.rate_limits = Some((ts.unwrap_or_else(now_epoch_ms), rl.clone()));
                            }
                        }
                        if let Some(info) = payload.get("info") {
                            if let Some(cw) = info.get("model_context_window").and_then(Value::as_u64)
                            {
                                self.max_tokens = Some(cw);
                            }
                            if let Some(last) = info.get("last_token_usage") {
                                let inp = last.get("input_tokens").and_then(Value::as_u64).unwrap_or(0);
                                let out = last.get("output_tokens").and_then(Value::as_u64).unwrap_or(0);
                                let cached = last
                                    .get("cached_input_tokens")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(0);
                                let tot = last
                                    .get("total_tokens")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(inp + out);
                                self.used_tokens = Some(tot);
                                self.context_at_ms = ts;
                                if inp > 0 {
                                    self.cached_pct_x10 =
                                        Some(((cached * 1000) / inp).min(1000) as u32);
                                }
                                let total_out = info
                                    .get("total_token_usage")
                                    .and_then(|u| u.get("output_tokens"))
                                    .and_then(Value::as_u64);
                                self.record_step(out, ts, total_out);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn record_step(&mut self, out_tok: u64, ts: Option<u64>, total: Option<u64>) {
        if let Some(t) = total {
            let prev = self.reported_total;
            self.reported_total = Some(t);
            self.total_output_tokens = t;
            if let Some(p) = prev {
                if t.saturating_sub(p) != out_tok {
                    if p != t {
                        self.step_start_ms = ts;
                    }
                    return;
                }
            }
        } else {
            self.total_output_tokens = self.total_output_tokens.saturating_add(out_tok);
            if self.reported_total.is_some() {
                self.reported_total = Some(self.total_output_tokens);
            }
        }
        let Some(end_ms) = ts else {
            self.step_start_ms = None;
            return;
        };
        if let Some(start_ms) = self.step_start_ms {
            if end_ms > start_ms && out_tok > 0 {
                let model = self
                    .model
                    .as_deref()
                    .map(model_base)
                    .unwrap_or("")
                    .to_owned();
                self.samples.push(RateSample {
                    model_id: model,
                    tokens: out_tok,
                    duration_ms: end_ms - start_ms,
                    ended_at_ms: end_ms,
                });
                if self.samples.len() > 128 {
                    let drop_n = self.samples.len() - 128;
                    self.samples.drain(..drop_n);
                }
            }
        }
        self.step_start_ms = Some(end_ms);
    }
}

fn find_codex_session_file(codex_dir: &Path, native_id: &str) -> Option<PathBuf> {
    let sessions = codex_dir.join("sessions");
    if !sessions.is_dir() {
        return None;
    }
    // Walk newest year/month/day folders first for instant lookup
    let mut years: Vec<_> = fs::read_dir(&sessions).ok()?.flatten().collect();
    years.sort_by_key(|e| std::cmp::Reverse(e.file_name()));
    for y in years.into_iter().take(2) {
        let mut months: Vec<_> = fs::read_dir(y.path()).into_iter().flatten().flatten().collect();
        months.sort_by_key(|e| std::cmp::Reverse(e.file_name()));
        for m in months.into_iter().take(3) {
            let mut days: Vec<_> = fs::read_dir(m.path()).into_iter().flatten().flatten().collect();
            days.sort_by_key(|e| std::cmp::Reverse(e.file_name()));
            for d in days.into_iter().take(14) {
                if let Ok(files) = fs::read_dir(d.path()) {
                    for f in files.flatten() {
                        let name = f.file_name();
                        let s = name.to_string_lossy();
                        if s.ends_with(".jsonl") && s.contains(native_id) {
                            return Some(f.path());
                        }
                    }
                }
            }
        }
    }
    None
}

/// Persistent read-only local SQLite WAL + JSONL + cache telemetry reader.
pub struct LocalTelemetryReader {
    state_db_path: PathBuf,
    caches_dir: PathBuf,
    codex_dir: PathBuf,
    conn: Option<SqliteConn>,
    pub last_db_error: Option<String>,
    catalog: HashMap<String, String>,
    next_catalog_scan: Instant,
    codex_probes: HashMap<String, CodexProbeCache>,
    agy_weekly: Arc<Mutex<AgyWeeklyCache>>,
}

#[derive(Default)]
struct AgyWeeklyCache {
    loading: bool,
    retry_at: Option<Instant>,
    checked_ms: u64,
    rows: Vec<QuotaEntry>,
    last_ok: bool,
}

impl LocalTelemetryReader {
    pub fn new(t3_dir: PathBuf, codex_dir: PathBuf) -> Self {
        let state_db_path = t3_dir.join("userdata").join("statev2.sqlite");
        let caches_dir = t3_dir.join("caches");
        let (conn, last_db_error) = if state_db_path.is_file() {
            match SqliteConn::open_readonly(&state_db_path) {
                Ok(c) => (Some(c), None),
                Err(e) => (None, Some(e)),
            }
        } else {
            (None, Some(format!("statev2.sqlite not found at {}", state_db_path.display())))
        };
        Self {
            state_db_path,
            caches_dir,
            codex_dir,
            conn,
            last_db_error,
            catalog: HashMap::new(),
            next_catalog_scan: Instant::now() - Duration::from_secs(60),
            codex_probes: HashMap::new(),
            agy_weekly: Arc::new(Mutex::new(AgyWeeklyCache::default())),
        }
    }

    pub fn state_db_dir(&self) -> PathBuf {
        self.state_db_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf()
    }

    pub fn local_env_id(&self) -> Option<String> {
        let path = self.state_db_path.with_file_name("environment-id");
        fs::read_to_string(path)
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    }

    fn ensure_conn(&mut self) -> Option<&SqliteConn> {
        if self.conn.is_none() && self.state_db_path.is_file() {
            match SqliteConn::open_readonly(&self.state_db_path) {
                Ok(c) => {
                    self.conn = Some(c);
                    self.last_db_error = None;
                }
                Err(e) => {
                    self.last_db_error = Some(e);
                }
            }
        }
        self.conn.as_ref()
    }

    fn refresh_catalog(&mut self) {
        let now = Instant::now();
        if now < self.next_catalog_scan {
            return;
        }
        self.next_catalog_scan = now + Duration::from_secs(10);
        if let Ok(entries) = fs::read_dir(&self.caches_dir) {
            for e in entries.flatten() {
                let p = e.path();
                if p.extension().and_then(|x| x.to_str()) != Some("json") {
                    continue;
                }
                if let Ok(raw) = fs::read_to_string(&p) {
                    if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                        if let Some(arr) = v.get("models").and_then(Value::as_array) {
                            for item in arr {
                                if let (Some(slug), Some(name)) = (
                                    item.get("slug").and_then(Value::as_str),
                                    item.get("name").and_then(Value::as_str),
                                ) {
                                    self.catalog.insert(slug.to_owned(), name.to_owned());
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// Match a window caption to local thread IDs using the persistent SQLite connection (microseconds).
    pub fn caption_threads(&mut self, caption: &str) -> HashSet<String> {
        if t3_caption(caption).is_empty() {
            return HashSet::new();
        }
        let Some(conn) = self.ensure_conn() else {
            return HashSet::new();
        };
        let sql = "SELECT t.thread_id, trim(t.title), COALESCE(trim(p.title), '') \
                   FROM orchestration_v2_projection_threads AS t \
                   LEFT JOIN projection_projects AS p ON p.project_id = t.project_id \
                   WHERE t.deleted_at IS NULL AND t.archived_at IS NULL \
                     AND trim(t.title) != '' AND instr(?1, trim(t.title)) > 0";
        let Ok(mut stmt) = conn.prepare(sql) else {
            self.conn = None;
            return HashSet::new();
        };
        if stmt.bind_text(1, caption).is_err() {
            return HashSet::new();
        }
        let mut candidates = Vec::new();
        while let Ok(true) = stmt.step() {
            if let (Some(tid), Some(title)) = (stmt.col_text(0), stmt.col_text(1)) {
                let proj = stmt.col_text(2).unwrap_or_default();
                candidates.push((tid, title, proj));
            }
        }
        caption_thread_ids(caption, &candidates)
    }

    /// Read full local telemetry for a concrete `thread_id` (or unique caption match) in <1 ms.
    pub fn read_thread(
        &mut self,
        caption: &str,
        explicit_thread_id: Option<&str>,
        settings: &HudSettings,
    ) -> Option<LocalActiveReading> {
        self.refresh_catalog();
        let thread_id = match explicit_thread_id {
            Some(tid) => tid.to_owned(),
            None => {
                let matches = self.caption_threads(caption);
                if matches.len() != 1 {
                    return None;
                }
                matches.into_iter().next()?
            }
        };

        let conn = self.ensure_conn()?;
        // Select raw payload_json ONCE per table instead of calling json_extract 14x inside SQLite!
        let sql = "SELECT t.title, t.provider_instance_id, t.default_provider, t.payload_json, \
                          t.active_provider_thread_id, pt.driver, pt.payload_json, \
                          r.status, r.provider_instance_id, r.run_id, r.payload_json \
                   FROM orchestration_v2_projection_threads AS t \
                   LEFT JOIN orchestration_v2_projection_provider_threads AS pt \
                        ON pt.provider_thread_id = t.active_provider_thread_id \
                   LEFT JOIN orchestration_v2_projection_runs AS r ON r.run_id = ( \
                        SELECT run_id FROM orchestration_v2_projection_runs \
                        WHERE thread_id = t.thread_id ORDER BY ordinal DESC LIMIT 1) \
                   WHERE t.thread_id = ?1 AND t.deleted_at IS NULL AND t.archived_at IS NULL";
        let mut stmt = conn.prepare(sql).ok()?;
        stmt.bind_text(1, &thread_id).ok()?;
        if !stmt.step().ok()? {
            return None;
        }
        let title = stmt.col_text(0).unwrap_or_default();
        let t_inst = stmt.col_text(1);
        let t_def = stmt.col_text(2);
        let t_payload: Value = stmt
            .col_text(3)
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Value::Null);
        let pt_id = stmt.col_text(4);
        let pt_driver = stmt.col_text(5);
        let pt_payload: Value = stmt
            .col_text(6)
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Value::Null);
        let mut r_status = stmt.col_text(7);
        let r_inst = stmt.col_text(8);
        let r_id = stmt.col_text(9);
        let r_payload: Value = stmt
            .col_text(10)
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Value::Null);
        drop(stmt);

        let instance = t_inst.or_else(|| t_def.clone()).unwrap_or_default();
        let driver = pt_driver
            .or(t_def)
            .unwrap_or_else(|| instance.clone());

        let t_model = t_payload
            .pointer("/modelSelection/model")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let t_opts = t_payload.pointer("/modelSelection/options");

        let native_id = pt_payload
            .pointer("/nativeThreadRef/nativeId")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| {
                thread_id
                    .strip_prefix("import:")
                    .and_then(|r| r.split_once(':'))
                    .map(|(_, id)| id.to_owned())
            });

        let mut used = pt_payload
            .pointer("/contextUsage/usedTokens")
            .and_then(Value::as_u64);
        let mut maximum = pt_payload
            .pointer("/contextUsage/maxTokens")
            .and_then(Value::as_u64);
        let mut context_at_ms = parse_iso_timestamp_ms(pt_payload.pointer("/contextUsage/updatedAt"));

        let run_pt = r_payload
            .pointer("/providerThreadId")
            .and_then(Value::as_str);
        let mut run_model = r_payload
            .pointer("/modelSelection/model")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let mut run_opts = r_payload.pointer("/modelSelection/options");
        let mut exec_model = r_payload
            .pointer("/executedModel")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let mut rep_model = r_payload
            .pointer("/reportedModelSelection/model")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let run_start_ms = parse_iso_timestamp_ms(
            r_payload
                .pointer("/startedAt")
                .or_else(|| r_payload.pointer("/requestedAt")),
        );

        let pt_mismatch = run_pt.is_some() && run_pt != pt_id.as_deref();
        let inst_mismatch = r_inst.as_deref().is_some_and(|ri| !ri.is_empty() && ri != instance);
        if pt_mismatch || inst_mismatch {
            run_model = None;
            run_opts = None;
            exec_model = None;
            rep_model = None;
            r_status = None;
        }
        let running = r_status.as_deref() == Some("running") && !inst_mismatch;

        // Latest turn_item for streaming/reasoning state
        let mut activity_state = if running {
            ActivityState::Working
        } else {
            ActivityState::Idle
        };
        let mut stream_item = None;
        if running {
            if let (Some(rid), Some(ptid)) = (r_id.as_deref(), pt_id.as_deref()) {
                let q = "SELECT turn_item_id, updated_at, payload_json, type, status \
                         FROM orchestration_v2_projection_turn_items \
                         WHERE run_id=?1 AND thread_id=?2 AND provider_thread_id=?3 \
                         ORDER BY ordinal DESC LIMIT 1";
                if let Ok(mut s) = conn.prepare(q) {
                    let _ = s.bind_text(1, rid);
                    let _ = s.bind_text(2, &thread_id);
                    let _ = s.bind_text(3, ptid);
                    if let Ok(true) = s.step() {
                        let item_id = s.col_text(0).unwrap_or_default();
                        let updated_ms = s
                            .col_text(1)
                            .and_then(|x| parse_iso_str_ms(&x))
                            .unwrap_or_else(now_epoch_ms);
                        let pjson: Value = s
                            .col_text(2)
                            .and_then(|x| serde_json::from_str(&x).ok())
                            .unwrap_or(Value::Null);
                        let itype = s.col_text(3).unwrap_or_default();
                        let istat = s.col_text(4).unwrap_or_default();
                        let streaming_flag = pjson
                            .get("streaming")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        if istat == "running" {
                            if itype == "reasoning" {
                                activity_state = ActivityState::Reasoning;
                            } else if itype == "assistant_message" && streaming_flag {
                                activity_state = ActivityState::Streaming;
                            }
                            if (itype == "assistant_message" || itype == "reasoning") && streaming_flag
                            {
                                if let Some(txt) = pjson.get("text").and_then(Value::as_str) {
                                    let started_ms = parse_iso_timestamp_ms(pjson.get("startedAt"));
                                    stream_item =
                                        Some((item_id, txt.to_owned(), updated_ms, started_ms));
                                }
                            }
                        }
                    }
                }
            }
        }

        // Codex latest turn usage & Antigravity reported turns
        let mut agy_turns: Vec<RateSample> = Vec::new();
        let mut agy_total_out: Option<u64> = None;
        if let Some(ptid) = pt_id.as_deref() {
            if driver == "codex" {
                let q = "SELECT payload_json FROM orchestration_v2_projection_provider_turns \
                         WHERE provider_thread_id=?1 AND thread_id=?2 ORDER BY ordinal DESC LIMIT 4";
                if let Ok(mut s) = conn.prepare(q) {
                    let _ = s.bind_text(1, ptid);
                    let _ = s.bind_text(2, &thread_id);
                    while let Ok(true) = s.step() {
                        if let Some(pj) = s.col_text(0).and_then(|x| serde_json::from_str::<Value>(&x).ok()) {
                            if let Some(u) = pj.pointer("/tokenUsage/usedTokens").and_then(Value::as_u64) {
                                used = Some(u);
                                if let Some(m) = pj.pointer("/tokenUsage/maxTokens").and_then(Value::as_u64) {
                                    maximum = Some(m);
                                }
                                context_at_ms = parse_iso_timestamp_ms(pj.pointer("/tokenUsage/updatedAt"));
                                break;
                            }
                        }
                    }
                }
            } else if driver == "antigravity" {
                let q = "SELECT r.payload_json, t.payload_json, t.started_at, t.completed_at \
                         FROM orchestration_v2_projection_provider_turns t \
                         JOIN orchestration_v2_projection_nodes n ON n.node_id=t.node_id AND n.thread_id=t.thread_id \
                         JOIN orchestration_v2_projection_runs r ON r.run_id=n.run_id AND r.thread_id=t.thread_id \
                         WHERE t.thread_id=?1 AND t.provider_thread_id=?2 AND t.status='completed' \
                         ORDER BY t.ordinal";
                if let Ok(mut s) = conn.prepare(q) {
                    let _ = s.bind_text(1, &thread_id);
                    let _ = s.bind_text(2, ptid);
                    let mut sum_out = 0u64;
                    let mut any = false;
                    while let Ok(true) = s.step() {
                        let rp: Value = s
                            .col_text(0)
                            .and_then(|x| serde_json::from_str(&x).ok())
                            .unwrap_or(Value::Null);
                        let tp: Value = s
                            .col_text(1)
                            .and_then(|x| serde_json::from_str(&x).ok())
                            .unwrap_or(Value::Null);
                        if tp.pointer("/turnTokenUsage/usageStatus").and_then(Value::as_str) != Some("complete")
                            || tp.pointer("/turnTokenUsage/usageScope").and_then(Value::as_str) != Some("main_agent")
                        {
                            continue;
                        }
                        let Some(out) = tp.pointer("/turnTokenUsage/outputTokens").and_then(Value::as_u64) else {
                            continue;
                        };
                        any = true;
                        sum_out = sum_out.saturating_add(out);
                        let m = rp
                            .pointer("/executedModel")
                            .or_else(|| rp.pointer("/reportedModelSelection/model"))
                            .or_else(|| rp.pointer("/modelSelection/model"))
                            .and_then(Value::as_str)
                            .map(model_base)
                            .unwrap_or("")
                            .to_owned();
                        let st = s.col_text(2).and_then(|x| parse_iso_str_ms(&x));
                        let en = s.col_text(3).and_then(|x| parse_iso_str_ms(&x));
                        if let (Some(st), Some(en)) = (st, en) {
                            if en > st {
                                agy_turns.push(RateSample {
                                    model_id: m,
                                    tokens: out,
                                    duration_ms: en - st,
                                    ended_at_ms: en,
                                });
                            }
                        }
                    }
                    if any {
                        agy_total_out = Some(sum_out);
                    }
                }
            }
        }

        // Codex incremental JSONL probe
        let mut probe_model = None;
        let mut probe_effort = None;
        let mut probe_effort_at = None;
        let mut probe_model_at = None;
        let mut cached_pct_x10 = None;
        let mut probe_stats = compute_rate_stats(&[], "");
        let mut probe_total_out = None;

        if driver == "codex" {
            if let Some(nid) = native_id.as_deref() {
                let codex_dir = self.codex_dir.clone();
                let entry = self.codex_probes.entry(nid.to_owned()).or_default();
                entry.inspect(nid, &codex_dir);
                let native_newer = entry.context_at_ms.is_some_and(|na| {
                    context_at_ms.is_none_or(|ca| na > ca)
                });
                if let Some(pu) = entry.used_tokens {
                    if used.is_none() || native_newer {
                        used = Some(pu);
                        if let Some(pm) = entry.max_tokens {
                            maximum = Some(pm);
                        }
                    }
                }
                probe_model = entry.model.clone();
                probe_model_at = entry.model_at_ms;
                probe_effort = entry.effort.clone();
                probe_effort_at = entry.effort_at_ms;
                cached_pct_x10 = entry.cached_pct_x10;
                if entry.total_output_tokens > 0 {
                    probe_total_out = Some(entry.total_output_tokens);
                }
                if let Some(pm) = probe_model.as_deref() {
                    probe_stats = compute_rate_stats(&entry.samples, model_base(pm));
                }
            }
        }

        let user_switched = t_model.is_some() && run_model.is_some() && t_model != run_model && !running;
        let mut worker_model = None;
        let raw_model: Option<String> = if user_switched {
            t_model.clone()
        } else if let Some(em) = exec_model.clone().or_else(|| rep_model.clone()) {
            Some(em)
        } else {
            let base = run_model.clone().or_else(|| t_model.clone());
            let awaiting = running
                && run_start_ms.is_some()
                && probe_model_at.is_some_and(|ma| ma < run_start_ms.unwrap());
            if probe_model.as_deref() == Some("gemini-flash-worker-agy")
                && base
                    .as_deref()
                    .is_some_and(|b| b.starts_with("gemini-pro-orchestrator"))
                && !awaiting
            {
                worker_model = probe_model.clone();
                base
            } else if !awaiting && probe_model.is_some() {
                probe_model.clone()
            } else {
                base.or_else(|| probe_model.clone())
            }
        };

        let display_model = model_display_name(raw_model.as_deref(), &self.catalog);
        let run_is_current = !user_switched
            && (running
                || t_model.is_none()
                || raw_model
                    .as_deref()
                    .zip(t_model.as_deref())
                    .is_some_and(|(r, t)| model_base(r) == model_base(t)));
        let thread_sel = [(t_model.as_deref(), t_opts)];
        let run_sels = [
            (run_model.as_deref(), run_opts),
            (exec_model.as_deref(), None),
            (rep_model.as_deref(), None),
        ];
        let mut all_sels: Vec<(Option<&str>, Option<&Value>)> = Vec::with_capacity(4);
        if running {
            if run_is_current {
                all_sels.extend_from_slice(&run_sels);
            }
            all_sels.extend_from_slice(&thread_sel);
        } else {
            all_sels.extend_from_slice(&thread_sel);
            if run_is_current {
                all_sels.extend_from_slice(&run_sels);
            }
        }
        let mut effort = effort_for_model(raw_model.as_deref(), &all_sels).map(str::to_owned);
        if effort.is_none()
            && run_is_current
            && raw_model
                .as_deref()
                .zip(probe_model.as_deref())
                .is_some_and(|(r, p)| model_base(r) == model_base(p))
        {
            let in_run = |stamp: Option<u64>| {
                r_id.is_none()
                    || stamp
                        .zip(run_start_ms)
                        .is_some_and(|(s, rs)| s >= rs)
            };
            if in_run(probe_effort_at) {
                effort = probe_effort;
            }
            if effort.is_none() && in_run(probe_model_at) {
                effort = probe_model
                    .as_deref()
                    .and_then(|m| split_model_effort_suffix(m).1)
                    .map(str::to_owned);
            }
        }

        // Custom context limits override
        let custom_max = settings
            .custom_context_limits
            .get(&thread_id)
            .or_else(|| raw_model.as_ref().and_then(|m| settings.custom_context_limits.get(m)))
            .or_else(|| {
                display_model
                    .as_ref()
                    .and_then(|d| settings.custom_context_limits.get(d))
            })
            .copied();
        if let Some(cm) = custom_max {
            maximum = Some(cm);
        }

        let used_pct_x10 = match (used, maximum) {
            (Some(u), Some(m)) if m > 0 => Some((((u as f64) * 1000.0 / (m as f64)).round() as u32).min(1000)),
            _ => None,
        };

        let (stats, speed_mode, total_out, total_scope) = if agy_total_out.is_some() {
            let st = compute_rate_stats(
                &agy_turns,
                raw_model.as_deref().map(model_base).unwrap_or(""),
            );
            let mode = if st.last_rate_tenths.is_some() {
                "last_turn"
            } else {
                "waiting"
            };
            (st, mode.to_owned(), agy_total_out, "reported_turns".to_owned())
        } else {
            let mode = if probe_stats.last_rate_tenths.is_some() {
                "last_step"
            } else {
                "waiting"
            };
            (
                probe_stats,
                mode.to_owned(),
                probe_total_out,
                "provider_session".to_owned(),
            )
        };

        Some(LocalActiveReading {
            thread_id,
            title,
            provider: driver,
            instance,
            model_display: display_model,
            model_id: raw_model,
            worker_model,
            effort,
            is_generating: running,
            activity_state,
            used_tokens: used,
            max_tokens: maximum,
            used_pct_x10,
            cached_pct_x10,
            stats,
            speed_mode,
            total_output_tokens: total_out,
            total_scope,
            stream_item,
            run_id: r_id,
        })
    }

    pub fn weekly_snapshot(&mut self) -> WeeklySnapshot {
        let now_ms = now_epoch_ms();
        let codex = self.read_codex_weekly(now_ms);
        let agy = self.poll_agy_weekly(now_ms);
        WeeklySnapshot {
            codex_hint: if codex.is_some() {
                String::new()
            } else {
                "未上报周额度".to_owned()
            },
            codex,
            antigravity_groups: agy.0,
            antigravity_state: agy.1,
            antigravity_source: "Antigravity CLI".to_owned(),
        }
    }

    pub fn parse_codex_weekly_json(v: &Value, now_ms: u64) -> Option<(u64, QuotaEntry)> {
        let checked = parse_iso_timestamp_ms(v.pointer("/usageLimits/checkedAt")).unwrap_or(0);
        let arr = v.pointer("/usageLimits/windows").and_then(Value::as_array)?;
        for w in arr {
            let mins = w.get("windowDurationMins").and_then(Value::as_u64);
            let kind = w.get("kind").and_then(Value::as_str).unwrap_or("").trim();
            let label = w.get("label").and_then(Value::as_str).unwrap_or("").trim();
            let is_weekly = kind.eq_ignore_ascii_case("weekly")
                || label.eq_ignore_ascii_case("weekly")
                || mins.is_some_and(|m| (6 * 1440..=8 * 1440).contains(&m));
            if !is_weekly {
                continue;
            }
            if let Some(used) = w.get("usedPercent").and_then(Value::as_f64) {
                if (0.0..=100.0).contains(&used) {
                    let reset = parse_iso_timestamp_ms(w.get("resetsAt"));
                    if reset.is_none_or(|r| r > now_ms) {
                        let rem = ((100.0 - used) * 10.0).round().clamp(0.0, 1000.0) as u32;
                        return Some((
                            checked,
                            QuotaEntry {
                                id: "codex-weekly".into(),
                                label: "Codex".into(),
                                remaining_pct_x10: rem,
                                reset_epoch_ms: reset,
                                reset_human: human_reset_delta(reset, now_ms),
                            },
                        ));
                    }
                }
            }
        }
        None
    }

    fn read_codex_weekly(&self, now_ms: u64) -> Option<QuotaEntry> {
        let mut best: Option<(u64, QuotaEntry)> = None;
        let cache_file = self.caches_dir.join("codex.json");
        if let Ok(raw) = fs::read_to_string(&cache_file) {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                best = Self::parse_codex_weekly_json(&v, now_ms);
            }
        }
        for probe in self.codex_probes.values() {
            if let Some((ts, rl)) = &probe.rate_limits {
                if best.as_ref().is_some_and(|(b, _)| *b >= *ts) {
                    continue;
                }
                for key in ["secondary", "primary"] {
                    let Some(w) = rl.get(key) else { continue };
                    let mins = w.get("window_minutes").and_then(Value::as_u64);
                    if !mins.is_some_and(|m| (6 * 1440..=8 * 1440).contains(&m)) {
                        continue;
                    }
                    if let Some(used) = w.get("used_percent").and_then(Value::as_f64) {
                        if (0.0..=100.0).contains(&used) {
                            let reset = parse_iso_timestamp_ms(w.get("resets_at"));
                            if reset.is_none_or(|r| r > now_ms) {
                                let rem = ((100.0 - used) * 10.0).round().clamp(0.0, 1000.0) as u32;
                                best = Some((
                                    *ts,
                                    QuotaEntry {
                                        id: "codex-weekly".into(),
                                        label: "Codex".into(),
                                        remaining_pct_x10: rem,
                                        reset_epoch_ms: reset,
                                        reset_human: human_reset_delta(reset, now_ms),
                                    },
                                ));
                                break;
                            }
                        }
                    }
                }
            }
        }
        best.map(|(_, q)| q)
    }

    fn poll_agy_weekly(&self, now_ms: u64) -> (Vec<QuotaEntry>, String) {
        let mut guard = self.agy_weekly.lock().unwrap();
        let should_spawn = !guard.loading
            && guard.retry_at.is_none_or(|t| Instant::now() >= t);
        if should_spawn {
            guard.loading = true;
            let shared = Arc::clone(&self.agy_weekly);
            std::thread::Builder::new()
                .name("agy-weekly".into())
                .spawn(move || {
                    let rows = fetch_agy_weekly_cli();
                    let mut g = shared.lock().unwrap();
                    g.last_ok = !rows.is_empty();
                    if !rows.is_empty() {
                        g.rows = rows;
                        g.checked_ms = now_epoch_ms();
                    }
                    g.retry_at = Some(
                        Instant::now() + Duration::from_secs(if g.last_ok { 300 } else { 60 }),
                    );
                    g.loading = false;
                })
                .ok();
        }
        let fresh: Vec<QuotaEntry> = guard
            .rows
            .iter()
            .filter(|r| {
                r.reset_epoch_ms.is_none_or(|rt| rt > now_ms)
                    && now_ms.saturating_sub(guard.checked_ms) < 900_000
            })
            .cloned()
            .collect();
        let state = if !fresh.is_empty() {
            if guard.last_ok { "ready" } else { "cached" }
        } else if guard.loading {
            "loading"
        } else {
            "unavailable"
        };
        (fresh, state.to_owned())
    }
}

fn fetch_agy_weekly_cli() -> Vec<QuotaEntry> {
    let exe = user_home().join(".local").join("bin").join("agy.exe");
    let prog = if exe.is_file() {
        exe.into_os_string()
    } else {
        std::ffi::OsString::from("agy")
    };
    let output = Command::new(prog)
        .args(["-p", "/usage", "--output-format", "json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    let Ok(out) = output else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let cleaned = text.trim_start_matches('\u{feff}');
    let Ok(v) = serde_json::from_str::<Value>(cleaned) else {
        return Vec::new();
    };
    if v.get("status").and_then(Value::as_str) != Some("SUCCESS") {
        return Vec::new();
    }
    let now_ms = now_epoch_ms();
    let mut rows = Vec::new();
    if let Some(groups) = v.pointer("/command/data/groups").and_then(Value::as_array) {
        for g in groups {
            let gname = g.get("name").and_then(Value::as_str).unwrap_or("");
            if let Some(buckets) = g.get("buckets").and_then(Value::as_array) {
                for b in buckets {
                    if b.get("window").and_then(Value::as_str) != Some("weekly") {
                        continue;
                    }
                    let Some(frac) = b.get("remaining_fraction").and_then(Value::as_f64) else {
                        continue;
                    };
                    if !(0.0..=1.0).contains(&frac) {
                        continue;
                    }
                    let reset = parse_iso_timestamp_ms(b.get("reset_time"));
                    if reset.is_some_and(|r| r <= now_ms) {
                        continue;
                    }
                    let id = b
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or(gname)
                        .to_owned();
                    let label = match id.as_str() {
                        "gemini-weekly" => "Gemini".to_owned(),
                        "3p-weekly" => "Claude/GPT".to_owned(),
                        _ => {
                            if gname.is_empty() {
                                id.clone()
                            } else {
                                gname.to_owned()
                            }
                        }
                    };
                    rows.push(QuotaEntry {
                        id,
                        label,
                        remaining_pct_x10: (frac * 1000.0).round().clamp(0.0, 1000.0) as u32,
                        reset_epoch_ms: reset,
                        reset_human: human_reset_delta(reset, now_ms),
                    });
                }
            }
        }
    }
    rows
}

fn human_reset_delta(reset_ms: Option<u64>, now_ms: u64) -> String {
    let Some(r) = reset_ms else {
        return String::new();
    };
    if r <= now_ms {
        return "即将重置".into();
    }
    let diff = (r - now_ms) / 1000;
    let days = diff / 86_400;
    let hours = (diff % 86_400) / 3600;
    let mins = ((diff % 3600) / 60).max(1);
    if days > 0 {
        format!("{days}天 {hours}小时后重置")
    } else if hours > 0 {
        format!("{hours}小时 {mins}分后重置")
    } else {
        format!("{mins}分钟后重置")
    }
}

/// Spawns a native Windows `ReadDirectoryChangesW` watcher thread on `dir`.
/// Fires `on_change` immediately whenever `statev2.sqlite-wal` or cache files change (<1 ms wakeup).
pub fn spawn_dir_watcher<F>(dir: PathBuf, stop: Arc<AtomicBool>, on_change: F)
where
    F: Fn() + Send + 'static,
{
    let _ = std::thread::Builder::new()
        .name("t3-wal-watcher".into())
        .spawn(move || {
            let wide: Vec<u16> = dir
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let handle: HANDLE = unsafe {
                CreateFileW(
                    PCWSTR(wide.as_ptr()),
                    FILE_LIST_DIRECTORY.0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_BACKUP_SEMANTICS,
                    None,
                )
                .unwrap_or(INVALID_HANDLE_VALUE)
            };
            if handle == INVALID_HANDLE_VALUE || handle.is_invalid() {
                return;
            }
            let mut buf = vec![0u8; 16 * 1024];
            while !stop.load(Ordering::Relaxed) {
                let mut bytes = 0u32;
                let ok = unsafe {
                    ReadDirectoryChangesW(
                        handle,
                        buf.as_mut_ptr() as *mut _,
                        buf.len() as u32,
                        false,
                        FILE_NOTIFY_CHANGE_LAST_WRITE | FILE_NOTIFY_CHANGE_SIZE,
                        Some(&mut bytes),
                        None,
                        None,
                    )
                };
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                if ok.is_ok() {
                    on_change();
                } else {
                    std::thread::sleep(Duration::from_millis(200));
                }
            }
            unsafe {
                let _ = CloseHandle(handle);
            }
        });
}
