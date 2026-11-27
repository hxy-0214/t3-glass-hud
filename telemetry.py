"""Local-only read-only telemetry engine for T3 Code context, tok/s, and quotas."""

from __future__ import annotations

import json
import math
import os
import re
import sqlite3
import tempfile
import threading
import time
from contextlib import closing
from dataclasses import dataclass, field
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

from stream_rate import LiveTextWindow, RateSample, rate_stats
from weekly_quota import AntigravityWeekly

# Windows Store Python virtualizes LocalAppData. The Win32 host and both
# Python distributions see the same files directly under the user profile.
RUNTIME_ROOT = Path.home() / ".t3-glass-hud"
_T3_HOME = Path(os.environ.get("T3CODE_HOME", str(Path.home() / ".t3")))
_CODEX_HOME = Path(os.environ.get("CODEX_HOME", str(Path.home() / ".codex")))
_VALID_CONV_ID_RE = re.compile(r"^[0-9a-zA-Z_-]{8,128}$")
_T3_PRODUCT_TITLE = r"T3 Code(?: \((?:Stable|Beta|Nightly)\))?(?:\s+v?\d+(?:\.\d+)*(?:-[\w.-]+)?(?:\+[\w.-]+)?)?"
_T3_HOME_TITLE = re.compile(_T3_PRODUCT_TITLE, re.I)
_T3_WEB_SUFFIX = re.compile(r"\s*[-—–·]\s*" + _T3_PRODUCT_TITLE + r"$", re.I)
_T3_ACCESSIBLE_CAPTION = re.compile(r"^[^:：/]+(?::\s+|：\s*)(.+)$")

def t3_caption(caption: str) -> str:
    caption = _T3_WEB_SUFFIX.sub("", caption.strip())
    return "" if _T3_HOME_TITLE.fullmatch(caption) else caption


def caption_thread_ids(caption: str, candidates) -> set[str]:
    """Match desktop and accessible captions without choosing between duplicates."""
    bare = t3_caption(caption)
    if not bare:
        return set()
    matches = set()
    for cap in {bare, caption.strip()}:
        accessible = _T3_ACCESSIBLE_CAPTION.fullmatch(cap)
        spoken = accessible[1].strip() if accessible else None
        matches.update(tid for tid, title, project in candidates if title == cap or (project and (
            cap in (f"{project} / {title}", f"{title} - {project}", f"{project} · {title}")
            or spoken == f"{title} - {project}"
        )))
    return matches


_KNOWN_MODEL_NAMES: dict[str, str] = {
    "gemini-flash-worker-agy": "Flash",
    "gemini-pro-orchestrator": "Orchestrator (Carbon)",
    "gemini-pro-orchestrator-neon": "Orchestrator (Neon)",
    "gemini-pro-orchestrator-argon": "Orchestrator (Argon)",
    "gemini-4-carbon": "Gemini 4 Carbon",
    "gemini-4-neon": "Gemini 4 Neon",
    "gemini-4-argon": "Gemini 4 Argon",
    "gemini-4-hydrogen": "Gemini 4 Hydrogen",
    "gemini-3.8-flash": "Gemini 3.8 Flash",
    "claude-opus-5-5": "Claude Opus 5.5",
    "claude-sonnet-5-5": "Claude Sonnet 5.5",
    "gpt-oss-120b-medium": "GPT-OSS 120B (Medium)",
    "gpt-6.2-astra": "GPT-6.2-Astra",
    "gpt-6.2-sol": "GPT-6.2-Sol",
    "gpt-6.1-terra": "GPT-6.1 Terra",
    "gpt-6.1-sol": "GPT-6.1-Sol",
    "gpt-6-astra": "GPT-6-Astra",
    "gpt-6-sol": "GPT-6-Sol",
    "gpt-6-luna": "GPT-6-Luna",
    "gpt-5.6-sol": "GPT-5.6-Sol",
    "gpt-5.6-terra": "GPT-5.6-Terra",
    "gpt-5.6-luna": "GPT-5.6-Luna",
}

_EFFORT_LABELS: dict[str, str] = {
    "minimal": "Min",
    "low": "Low",
    "medium": "Med",
    "high": "High",
    "xhigh": "xHigh",
    "max": "Max",
    "ultra": "Ultra",
}
_SUFFIX_EFFORT_RE = re.compile(r"^(?P<base>.+)-(?P<tier>minimal|low|medium|high|xhigh|max|ultra)$", re.I)


def _split_model_effort_suffix(slug: str | None) -> tuple[str | None, str | None]:
    if not slug or not isinstance(slug, str):
        return None, None
    m = _SUFFIX_EFFORT_RE.match(slug.strip())
    if not m:
        return None, None
    return m.group("base"), _EFFORT_LABELS.get(m.group("tier").lower())


def _model_base(slug: str | None) -> str | None:
    return _split_model_effort_suffix(slug)[0] or slug


def model_display_name(slug: str | None, catalog: dict[str, str] | None = None) -> str | None:
    if not slug:
        return None
    names = catalog or {}
    base = _model_base(slug)
    return names.get(slug) or _KNOWN_MODEL_NAMES.get(slug) or names.get(base) or _KNOWN_MODEL_NAMES.get(base) or slug


def _extract_effort(options: Any) -> str | None:
    if isinstance(options, str):
        raw = options.strip().lower()
        return _EFFORT_LABELS.get(raw)
    if isinstance(options, list):
        for entry in options:
            if not isinstance(entry, dict):
                continue
            eid = str(entry.get("id") or "").lower()
            if eid in ("thought_level", "reasoningeffort", "effort", "reasoning_effort"):
                val = str(entry.get("value") or "").strip().lower()
                if val in _EFFORT_LABELS:
                    return _EFFORT_LABELS[val]
    return None


def _effort_for_model(model: str | None, *selections: tuple[str | None, Any]) -> str | None:
    base = _model_base(model)
    for slug, options in selections:
        if base and _model_base(slug) == base:
            effort = _extract_effort(options) or _split_model_effort_suffix(slug)[1]
            if effort:
                return effort
    return None


DEFAULT_SETTINGS: dict[str, Any] = {
    "free_right": 28,
    "free_bottom": 64,
    "free_monitor": "",
    "warn_usage_pct": 80,
    "custom_context_limits": {},
}


def parse_iso_timestamp(value: Any) -> float | None:
    """Parse an ISO-8601 string or epoch number into UTC epoch seconds."""
    if value is None:
        return None
    if isinstance(value, (int, float)):
        v = float(value)
        return v / 1000.0 if v > 1e12 else v
    if not isinstance(value, str):
        return None
    raw = value.strip()
    if not raw:
        return None
    if raw.endswith("Z"):
        raw = raw[:-1] + "+00:00"
    try:
        dt = datetime.fromisoformat(raw)
        if dt.tzinfo is None:
            dt = dt.replace(tzinfo=timezone.utc)
        return dt.timestamp()
    except ValueError:
        return None


def _human_reset_delta(resets_at_ts: float | None, now_ts: float) -> str:
    if resets_at_ts is None:
        return ""
    diff = int(resets_at_ts - now_ts)
    if diff <= 0:
        return "即将重置"
    days, rem = divmod(diff, 86400)
    hours, rem = divmod(rem, 3600)
    mins = max(1, rem // 60)
    if days > 0:
        return f"{days}天 {hours}小时后重置"
    if hours > 0:
        return f"{hours}小时 {mins}分后重置"
    return f"{mins}分钟后重置"


def _human_window_label(label: str | None, window_mins: int | None, kind: str | None = None) -> str:
    raw = (label or "").strip().lower()
    if kind == "weekly" or raw == "weekly" or (window_mins is not None and 6 * 1440 <= window_mins <= 8 * 1440):
        return "每周"
    if window_mins is not None and 240 <= window_mins <= 360:
        return "5小时"
    if window_mins is not None and 50 <= window_mins <= 70:
        return "每小时"
    if window_mins is not None and window_mins >= 28 * 24 * 60:
        return "每月"
    if raw in ("primary", "default", ""):
        return "滚动配额"
    if raw == "secondary":
        return "次级配额"
    return label.strip() if label else "配额"


class SettingsManager:
    """Thread-safe atomic settings persistence in the HUD runtime directory."""

    def __init__(self, runtime_root: Path | None = None) -> None:
        self.runtime_root = Path(runtime_root) if runtime_root else RUNTIME_ROOT
        self.path = self.runtime_root / "settings.json"
        self._lock = threading.RLock()
        self._cache: dict[str, Any] = dict(DEFAULT_SETTINGS)
        self._stored: dict[str, Any] = {}
        self._mtime_ns: int = -1
        self._load_unlocked()

    def _sanitize(self, raw: dict[str, Any]) -> dict[str, Any]:
        out = dict(DEFAULT_SETTINGS)
        for key, lo, hi in (
            ("free_right", 0, 2**31 - 1),
            ("free_bottom", 0, 2**31 - 1),
            ("warn_usage_pct", 50, 98),
        ):
            value = raw.get(key)
            if type(value) in (int, float) and (isinstance(value, int) or math.isfinite(value)):
                out[key] = round(max(lo, min(hi, value)))
        monitor = raw.get("free_monitor")
        if isinstance(monitor, str):
            out["free_monitor"] = monitor
        limits = raw.get("custom_context_limits")
        if isinstance(limits, dict):
            clean_limits: dict[str, int] = {}
            for k, v in limits.items():
                if isinstance(k, str) and k.strip() and isinstance(v, (int, float)) and 4096 <= int(v) <= 10_000_000:
                    clean_limits[k.strip()] = int(v)
            out["custom_context_limits"] = clean_limits
        return out

    def _load_unlocked(self) -> None:
        if not self.path.is_file():
            return
        try:
            st = self.path.stat()
            if st.st_mtime_ns == self._mtime_ns:
                return
            data = json.loads(self.path.read_text("utf-8"))
            if isinstance(data, dict):
                self._cache = self._sanitize(data)
                self._stored = data
                self._mtime_ns = st.st_mtime_ns
        except (OSError, ValueError):
            pass

    def get(self) -> dict[str, Any]:
        with self._lock:
            self._load_unlocked()
            out = dict(self._cache)
            out["custom_context_limits"] = dict(self._cache.get("custom_context_limits", {}))
            return out

    def update(self, patch: dict[str, Any]) -> dict[str, Any]:
        if not isinstance(patch, dict):
            raise ValueError("Settings payload must be an object")
        with self._lock:
            self._load_unlocked()
            merged = dict(self._cache)
            merged["custom_context_limits"] = dict(self._cache.get("custom_context_limits", {}))
            for k in ("free_right", "free_bottom", "free_monitor", "warn_usage_pct"):
                if k in patch:
                    merged[k] = patch[k]
            if isinstance(patch.get("custom_context_limit"), dict):
                target = str(patch["custom_context_limit"].get("key") or "").strip()
                val = patch["custom_context_limit"].get("tokens")
                if target:
                    if val is None or val == 0:
                        merged["custom_context_limits"].pop(target, None)
                    elif isinstance(val, (int, float)) and 4096 <= int(val) <= 10_000_000:
                        merged["custom_context_limits"][target] = int(val)
            sanitized = self._sanitize(merged)
            stored = {**self._stored, **sanitized}
            for key in ("dock_mode", "offset_right", "offset_bottom"):
                stored.pop(key, None)
            self.runtime_root.mkdir(parents=True, exist_ok=True)
            with tempfile.NamedTemporaryFile(
                mode="w",
                encoding="utf-8",
                dir=self.runtime_root,
                delete=False,
                suffix=".tmp",
            ) as fh:
                json.dump(stored, fh, ensure_ascii=False, indent=2)
                tmp_path = Path(fh.name)
            os.replace(tmp_path, self.path)
            self._cache = sanitized
            self._stored = stored
            try:
                self._mtime_ns = self.path.stat().st_mtime_ns
            except OSError:
                self._mtime_ns = -1
            return self.get()


@dataclass
class IncrementalJsonlTailer:
    """Incrementally reads complete newline-terminated JSONL lines without file locking."""

    path: Path
    mtime_ns: int = 0
    size: int = 0
    parsed_offset: int = 0
    initialized: bool = False
    partial_history: bool = False

    def poll(self) -> tuple[list[dict[str, Any]], bool, float]:
        try:
            st = self.path.stat()
            if self.initialized and (st.st_mtime_ns, st.st_size) == (self.mtime_ns, self.size):
                return [], False, st.st_mtime
            reset = self.initialized and (st.st_size < self.parsed_offset or st.st_size == self.size)
            offset = 0 if reset else self.parsed_offset
            if reset:
                self.partial_history = False
            records = []
            with self.path.open("rb") as f:
                # A large historical transcript must not delay the first reading of this window.
                window = 8 * 1024 * 1024
                if st.st_size - offset > window:
                    f.seek(st.st_size - window - 1)
                    if f.read(1) != b"\n":
                        f.readline()
                    offset = f.tell()
                    reset = True
                    self.partial_history = True
                f.seek(offset)
                for raw in f:
                    if not raw.endswith(b"\n"):
                        break
                    offset += len(raw)
                    try:
                        row = json.loads(raw)
                    except (ValueError, UnicodeError):
                        continue
                    if isinstance(row, dict):
                        records.append(row)
        except OSError:
            return [], False, 0.0
        self.parsed_offset = offset
        self.mtime_ns, self.size = st.st_mtime_ns, st.st_size
        self.initialized = True
        return records, reset, st.st_mtime


@dataclass
class _CodexSessionState:
    tailer: IncrementalJsonlTailer
    step_start_ts: float | None = None
    has_usage_records: bool = False
    seen_responses: set[str | tuple] = field(default_factory=set)
    reported_total: int | None = None
    is_generating: bool = False
    model: str | None = None
    model_at: float | None = None
    effort: str | None = None
    effort_at: float | None = None
    model_context_window: int | None = None
    used_tokens: int | None = None
    context_at: float | None = None
    input_tokens: int = 0
    cached_tokens: int = 0
    output_tokens: int = 0
    reasoning_tokens: int = 0
    total_output_tokens: int = 0
    tps_samples: list[RateSample] = field(default_factory=list)
    rate_limits: dict[str, Any] | None = None
    rate_limits_ts: float | None = None

    def reset_metrics(self) -> None:
        self.step_start_ts = None
        self.has_usage_records = False
        self.seen_responses.clear()
        self.reported_total = None
        self.is_generating = False
        self.model = None
        self.model_at = None
        self.effort = None
        self.effort_at = None
        self.model_context_window = None
        self.used_tokens = None
        self.context_at = None
        self.input_tokens = 0
        self.cached_tokens = 0
        self.output_tokens = 0
        self.reasoning_tokens = 0
        self.total_output_tokens = 0
        self.tps_samples.clear()
        self.rate_limits = None
        self.rate_limits_ts = None

    def _record_step(self, out_tok, ts, total):
        if type(total) is int and total >= 0:
            previous = self.reported_total
            self.reported_total = self.total_output_tokens = total
            if previous is not None and total - previous != out_tok:
                if previous != total:
                    self.step_start_ts = ts
                return
        else:
            self.total_output_tokens += out_tok
            if self.reported_total is not None:
                self.reported_total = self.total_output_tokens
        if ts is None:
            self.step_start_ts = None
            return
        if self.step_start_ts is not None and ts > self.step_start_ts and out_tok > 0:
            self.tps_samples.append(RateSample(self.model, out_tok, ts - self.step_start_ts, ts))
            del self.tps_samples[:-128]
        self.step_start_ts = ts

    def _update_usage(self, usage: dict, ts: float | None) -> tuple[int, int]:
        input_tokens = int(usage.get("input_tokens") or 0)
        output_tokens = int(usage.get("output_tokens") or 0)
        total = int(usage.get("total_tokens") or (input_tokens + output_tokens))
        if total > 0 or usage.get("total_tokens") == 0:
            self.used_tokens = total
            self.context_at = ts
            self.input_tokens = input_tokens
            self.cached_tokens = int(usage.get("cached_input_tokens") or 0)
            self.output_tokens = output_tokens
            self.reasoning_tokens = int(usage.get("reasoning_output_tokens") or 0)
        return output_tokens, total

    def consume(self, records: list[dict[str, Any]]) -> None:
        for obj in records:
            ts = parse_iso_timestamp(obj.get("timestamp"))
            rec_type = obj.get("type")
            pl = obj.get("payload")
            if rec_type == "turn_context" and isinstance(pl, dict):
                if isinstance(pl.get("model"), str) and pl["model"].strip():
                    self.model = pl["model"].strip()
                    self.model_at = ts
                eff = pl.get("effort") or pl.get("reasoning_effort")
                self.effort = eff.strip() if isinstance(eff, str) else None
                self.effort_at = ts
            if rec_type == "token_usage_record" and isinstance(pl, dict):
                usage = pl.get("usage")
                if isinstance(usage, dict):
                    response = pl.get("response_id")
                    total = (pl.get("thread_token_usage") or {}).get("output_tokens")
                    if not response and total is None and ts is not None:
                        response = (ts, usage.get("input_tokens"), usage.get("output_tokens"))
                    if response and response in self.seen_responses:
                        continue
                    if response:
                        self.seen_responses.add(response)
                    out_tok, _ = self._update_usage(usage, ts)
                    self.has_usage_records = True
                    if type(usage.get("output_tokens")) is int and out_tok >= 0:
                        self._record_step(out_tok, ts, total)
                continue

            if not isinstance(pl, dict):
                continue
            pt = pl.get("type")

            if rec_type == "response_item":
                if pt in ("function_call_output", "custom_tool_call_output"):
                    if ts is not None:
                        self.step_start_ts = ts
                elif pt in ("reasoning", "message", "function_call", "custom_tool_call"):
                    self.is_generating = True
            elif rec_type == "event_msg":
                if pt == "thread_settings_applied":
                    cfg = pl.get("thread_settings")
                    if isinstance(cfg, dict):
                        if isinstance(cfg.get("model"), str) and cfg["model"].strip():
                            model = cfg["model"].strip()
                            if model != self.model:
                                self.effort = self.effort_at = None
                            self.model = model
                            self.model_at = ts
                        if "reasoning_effort" in cfg or "effort" in cfg:
                            eff = cfg.get("reasoning_effort") or cfg.get("effort")
                            self.effort = eff.strip() if isinstance(eff, str) else None
                            self.effort_at = ts
                elif pt in ("task_started", "user_message"):
                    if ts is not None and (pt == "task_started" or self.step_start_ts is None):
                        self.step_start_ts = ts
                    if pt == "task_started":
                        self.is_generating = True
                elif pt == "task_complete":
                    self.is_generating = False
                    self.step_start_ts = None
                elif pt == "token_count":
                    info = pl.get("info")
                    if isinstance(info, dict):
                        win = info.get("model_context_window")
                        if isinstance(win, (int, float)) and int(win) > 0:
                            self.model_context_window = int(win)
                        last = info.get("last_token_usage")
                        if isinstance(last, dict):
                            self._update_usage(last, ts)
                        total = (info.get("total_token_usage") or {}).get("output_tokens")
                        # The checkpoint can arrive after tools have finished. Its timestamp
                        # measures neither the end of the model response nor the next start.
                        if not self.has_usage_records and type(total) is int and total >= 0:
                            self.reported_total = self.total_output_tokens = total
                    rl = pl.get("rate_limits")
                    if isinstance(rl, dict):
                        self.rate_limits = rl
                        self.rate_limits_ts = ts


class CodexLogProbe:
    """Watches Codex session JSONL files incrementally for context, tok/s, and rate limits."""

    def __init__(self, sessions_root: Path | None = None) -> None:
        self.sessions_root = Path(sessions_root) if sessions_root else (_CODEX_HOME / "sessions")
        self._lock = threading.RLock()
        self._lookup: tuple[str, float, Path | None] | None = None
        self._states: dict[Path, _CodexSessionState] = {}

    def locate(self, native_id: str | None) -> Path | None:
        if not native_id or not _VALID_CONV_ID_RE.fullmatch(native_id):
            return None
        now = time.monotonic()
        with self._lock:
            if self._lookup and self._lookup[0] == native_id:
                _, checked, path = self._lookup
                if (path and path.is_file()) or (not path and now - checked < 10):
                    return path
            path = None
            index = self.sessions_root.parent / "state_5.sqlite"
            if index.is_file():
                try:
                    with closing(sqlite3.connect(index.as_uri() + "?mode=ro", uri=True, timeout=.15)) as db:
                        row = db.execute("SELECT rollout_path FROM threads WHERE id=?", (native_id,)).fetchone()
                    if row and row[0]:
                        candidate = Path(row[0])
                        if candidate.is_file() and candidate.name.endswith(native_id + ".jsonl"):
                            path = candidate
                except (OSError, sqlite3.Error):
                    pass
            if path is None:
                path = next(self.sessions_root.rglob("*" + native_id + ".jsonl"), None)
            self._lookup = (native_id, now, path)
            return path

    def _read_state(self, path: Path) -> _CodexSessionState:
        with self._lock:
            state = self._states.get(path)
            if state is None:
                state = _CodexSessionState(tailer=IncrementalJsonlTailer(path=path))
                self._states.clear()
                self._states[path] = state
            new_records, reset, _ = state.tailer.poll()
            if reset:
                state.reset_metrics()
            if new_records:
                state.consume(new_records)
            return state

    def inspect(self, native_id: str | None) -> dict[str, Any] | None:
        path = self.locate(native_id)
        if path is None:
            return None
        state = self._read_state(path)
        mtime_sec = state.tailer.mtime_ns / 1e9 if state.tailer.mtime_ns else 0.0
        generating = state.is_generating and (time.time() - mtime_sec) < 90.0
        return {
            "log_path": str(path),
            "model": state.model,
            "model_at": state.model_at,
            "effort": state.effort,
            "effort_at": state.effort_at,
            "used_tokens": state.used_tokens,
            "context_at": state.context_at,
            "max_tokens": state.model_context_window,
            "input_tokens": max(0, state.input_tokens - state.cached_tokens),
            "cached_tokens": state.cached_tokens,
            "cached_pct": round(100.0 * state.cached_tokens / state.input_tokens, 1) if state.input_tokens > 0 else 0.0,
            "output_tokens": state.output_tokens,
            "reasoning_tokens": state.reasoning_tokens,
            "total_output_tokens": (state.total_output_tokens if state.reported_total is not None
                                    or (state.has_usage_records and not state.tailer.partial_history) else None),
            **rate_stats(state.tps_samples, state.model),
            "is_generating": generating,
            "rate_limits": state.rate_limits,
            "rate_limits_ts": state.rate_limits_ts,
        }

def _default_brain_dirs() -> list[Path]:
    dirs: list[Path] = []
    seen: set[Path] = set()

    def add_if_dir(candidate: Path) -> None:
        if not candidate.is_dir():
            return
        try:
            resolved = candidate.resolve()
        except OSError:
            resolved = candidate
        if resolved not in seen:
            seen.add(resolved)
            dirs.append(candidate)

    agy_providers = _T3_HOME / "userdata" / "providers" / "antigravity"
    if agy_providers.is_dir():
        try:
            for profile_dir in sorted(agy_providers.iterdir()):
                if profile_dir.is_dir():
                    add_if_dir(profile_dir / "antigravity-acp" / "brain")
        except OSError:
            pass

    gemini_root = Path.home() / ".gemini"
    add_if_dir(gemini_root / "antigravity" / "brain")
    if gemini_root.is_dir():
        try:
            for child in sorted(gemini_root.iterdir()):
                if child.is_dir():
                    add_if_dir(child / "brain")
        except OSError:
            pass
    return dirs


class AntigravityLogProbe:
    """Watches Antigravity transcript_full.jsonl / transcript.jsonl incrementally."""

    def __init__(self, brain_dirs: list[Path] | None = None) -> None:
        self._explicit_brain_dirs = brain_dirs
        self._lock = threading.RLock()
        self._path_cache: dict[str, Path] = {}
        self._tailers: dict[str, IncrementalJsonlTailer] = {}
        self._steps: dict[int, dict[str, Any]] = {}
        self._total_output_tokens: int = 0
        self._counted_steps: dict[int, int] = {}
        self._last_stats: dict[str, Any] | None = None

    def _brain_dirs(self) -> list[Path]:
        if self._explicit_brain_dirs is not None:
            return [Path(p) for p in self._explicit_brain_dirs if Path(p).is_dir()]
        return _default_brain_dirs()

    def locate(self, native_id: str | None) -> Path | None:
        if not native_id or not _VALID_CONV_ID_RE.match(native_id):
            return None
        with self._lock:
            cached = self._path_cache.get(native_id)
        if cached is not None and cached.is_file():
            if cached.name == "transcript.jsonl":
                full_sibling = cached.with_name("transcript_full.jsonl")
                if full_sibling.is_file():
                    with self._lock:
                        self._path_cache[native_id] = full_sibling
                    return full_sibling
            return cached
        for brain in self._brain_dirs():
            logs_dir = brain / native_id / ".system_generated" / "logs"
            for fname in ("transcript_full.jsonl", "transcript.jsonl"):
                candidate = logs_dir / fname
                if candidate.is_file():
                    with self._lock:
                        self._path_cache[native_id] = candidate
                    return candidate
        return None

    def inspect(self, native_id: str | None) -> dict[str, Any] | None:
        log_path = self.locate(native_id)
        if log_path is None or not native_id:
            return None

        with self._lock:
            tailer = self._tailers.get(native_id)
            if tailer is None or tailer.path != log_path:
                tailer = IncrementalJsonlTailer(path=log_path)
                self._tailers.clear()
                self._steps.clear()
                self._total_output_tokens = 0
                self._counted_steps.clear()
                self._last_stats = None
                self._tailers[native_id] = tailer
            new_records, reset, mtime_sec = tailer.poll()
            if reset:
                self._steps.clear()
                self._total_output_tokens = 0
                self._counted_steps.clear()
                self._last_stats = None
            if not new_records and self._last_stats is not None:
                return {**self._last_stats, "is_generating": self._last_stats["is_generating"] and time.time() - mtime_sec < 90}
            for row in new_records:
                idx = row.get("step_index")
                if not isinstance(idx, int):
                    idx = next(reversed(self._steps), -1) + 1
                self._steps[idx] = {key: row[key] for key in (
                    "type", "source", "status", "model", "created_at", "input_tokens", "cache_read_tokens", "output_tokens"
                ) if key in row}
                self._steps[idx]["step_index"] = idx
                if row.get("type") == "PLANNER_RESPONSE" and type(row.get("output_tokens")) is int:
                    count = row["output_tokens"]
                    self._total_output_tokens += count - self._counted_steps.get(idx, 0)
                    self._counted_steps[idx] = count
            while len(self._steps) > 256:
                first = next(iter(self._steps))
                del self._steps[first]
            steps = sorted(self._steps.values(), key=lambda step: step["step_index"])

        last_input = 0
        last_cache_read = 0
        last_output = 0
        has_token_stats = False
        all_samples: list[RateSample] = []
        latest_model: str | None = None
        latest_model_at: float | None = None

        for pos, step in enumerate(steps):
            if step.get("type") != "PLANNER_RESPONSE":
                continue
            step_model = step.get("model")
            if isinstance(step_model, str) and step_model.strip():
                latest_model = step_model.strip()
                latest_model_at = parse_iso_timestamp(step.get("created_at"))
            step_model_clean: str | None = latest_model
            in_tok = int(step.get("input_tokens") or 0)
            cache_tok = int(step.get("cache_read_tokens") or 0)
            out_tok = int(step.get("output_tokens") or 0)
            if in_tok > 0 or cache_tok > 0 or out_tok > 0:
                last_input = in_tok
                last_cache_read = cache_tok
                last_output = out_tok
                has_token_stats = True

            if out_tok <= 0 or step.get("status") == "RUNNING":
                continue
            t0 = parse_iso_timestamp(step.get("created_at"))
            if t0 is None:
                continue
            t1: float | None = None
            j = pos + 1
            while j < len(steps) and steps[j].get("type") == "GENERIC" and steps[j].get("source") == "MODEL":
                cand_ts = parse_iso_timestamp(steps[j].get("created_at"))
                if cand_ts is not None:
                    t1 = cand_ts
                j += 1
            if t1 is not None and t1 > t0:
                all_samples.append(RateSample(step_model_clean, out_tok, t1 - t0, t1))

        is_generating = False
        awaiting_first_planner = False
        if steps:
            last_step = steps[-1]
            last_status = str(last_step.get("status") or "")
            last_type = str(last_step.get("type") or "")
            awaiting_first_planner = last_type == "USER_INPUT"
            if last_status == "RUNNING" or (
                last_type in ("USER_INPUT", "GENERIC", "ERROR_MESSAGE") and (time.time() - mtime_sec) < 90.0
            ):
                is_generating = True

        used_context = (last_input + last_cache_read + last_output) if has_token_stats else 0
        total_in = last_input + last_cache_read
        self._last_stats = {
            "log_path": str(log_path),
            "model": latest_model,
            "model_at": latest_model_at,
            "awaiting_first_planner": awaiting_first_planner,
            "used_tokens": used_context,
            "max_tokens": None,
            "input_tokens": last_input,
            "cached_tokens": last_cache_read,
            "cached_pct": round(100.0 * last_cache_read / total_in, 1) if total_in > 0 else 0.0,
            "output_tokens": last_output,
            "reasoning_tokens": 0,
            "total_output_tokens": self._total_output_tokens if self._counted_steps and not tailer.partial_history else None,
            **rate_stats(all_samples, latest_model),
            "is_generating": is_generating,
        }
        return dict(self._last_stats)


class T3TelemetryHub:
    """Aggregates read-only T3 Code statev2 threads, log probes, and provider quotas."""

    def __init__(
        self,
        *,
        state_db_path: Path | None = None,
        caches_dir: Path | None = None,
        codex_probe: CodexLogProbe | None = None,
        agy_probe: AntigravityLogProbe | None = None,
        settings: SettingsManager | None = None,
        weekly_source: AntigravityWeekly | None = None,
    ) -> None:
        self.state_db_path = Path(state_db_path) if state_db_path else (_T3_HOME / "userdata" / "statev2.sqlite")
        self.caches_dir = Path(caches_dir) if caches_dir else (_T3_HOME / "caches")
        self.codex_probe = codex_probe or CodexLogProbe()
        self.agy_probe = agy_probe or AntigravityLogProbe()
        self.settings = settings or SettingsManager()
        self._snapshot_lock = threading.Lock()
        self._window_seen = ("", 0.0)
        self._live_text = LiveTextWindow()
        self._catalog_cache: dict[str, str] = {}
        self._cache_files: dict[Path, tuple[int, dict]] = {}
        self._next_catalog_scan = 0.0
        self.weekly_source = weekly_source or AntigravityWeekly()

    def _cached_json(self, path):
        try:
            stamp = path.stat().st_mtime_ns
            cached = self._cache_files.get(path)
            if cached and cached[0] == stamp:
                return cached[1]
            data = json.loads(path.read_text("utf-8"))
        except (OSError, ValueError):
            return {}
        self._cache_files[path] = (stamp, data if isinstance(data, dict) else {})
        return self._cache_files[path][1]

    def _resolve_model_display(self, slug: str | None) -> str | None:
        if not slug:
            return None
        raw = str(slug).strip()
        if not raw:
            return None
        if time.monotonic() >= self._next_catalog_scan:
            self._next_catalog_scan = time.monotonic() + 10
            for path in self.caches_dir.glob("*.json"):
                for item in self._cached_json(path).get("models") or []:
                    if isinstance(item, dict) and item.get("slug") and item.get("name"):
                        self._catalog_cache[str(item["slug"])] = str(item["name"])
        return model_display_name(raw, self._catalog_cache)

    @staticmethod
    def _caption_threads(db, caption: str) -> set[str]:
        candidates = db.execute("""
            SELECT t.thread_id, trim(t.title), trim(p.title)
            FROM orchestration_v2_projection_threads AS t
            LEFT JOIN projection_projects AS p ON p.project_id = t.project_id
            WHERE t.deleted_at IS NULL AND t.archived_at IS NULL
              AND trim(t.title) != '' AND instr(?, trim(t.title)) > 0
        """, (caption,)).fetchall()
        return caption_thread_ids(caption, candidates)

    def caption_threads(self, caption: str) -> set[str]:
        if not t3_caption(caption) or not self.state_db_path.is_file():
            return set()
        with closing(sqlite3.connect(self.state_db_path.as_uri() + "?mode=ro", uri=True, timeout=.2)) as db:
            return self._caption_threads(db, caption)

    def _active_thread(self, caption: str, thread_id: str | None = None) -> dict[str, Any] | None:
        caption = caption.strip()
        if (not thread_id and not t3_caption(caption)) or not self.state_db_path.is_file():
            return None
        try:
            with closing(sqlite3.connect(self.state_db_path.as_uri() + "?mode=ro", uri=True, timeout=.2)) as db:
                if thread_id is None:
                    matches = self._caption_threads(db, caption)
                    if len(matches) != 1:
                        return None
                    thread_id, = matches
                row = db.execute("""
                    SELECT t.title, t.provider_instance_id, t.default_provider,
                           json_extract(t.payload_json,'$.modelSelection.model'),
                           json_extract(t.payload_json,'$.modelSelection.options'),
                           pt.driver,
                           json_extract(pt.payload_json,'$.nativeThreadRef.nativeId'),
                           json_extract(pt.payload_json,'$.contextUsage.usedTokens'),
                           json_extract(pt.payload_json,'$.contextUsage.maxTokens'),
                           r.status,
                           json_extract(r.payload_json,'$.executedModel'),
                           json_extract(r.payload_json,'$.reportedModelSelection.model'),
                           json_extract(r.payload_json,'$.modelSelection.model'),
                           json_extract(r.payload_json,'$.modelSelection.options'),
                           r.provider_instance_id, r.run_id, t.active_provider_thread_id,
                           COALESCE(json_extract(r.payload_json,'$.startedAt'), json_extract(r.payload_json,'$.requestedAt')),
                           json_extract(r.payload_json,'$.providerThreadId')
                    FROM orchestration_v2_projection_threads AS t
                    LEFT JOIN orchestration_v2_projection_provider_threads AS pt
                         ON pt.provider_thread_id=t.active_provider_thread_id
                    LEFT JOIN orchestration_v2_projection_runs AS r ON r.run_id=(
                        SELECT run_id FROM orchestration_v2_projection_runs WHERE thread_id=t.thread_id
                        ORDER BY ordinal DESC LIMIT 1)
                    WHERE t.thread_id=? AND t.deleted_at IS NULL AND t.archived_at IS NULL
                """, (thread_id,)).fetchone()
                if row is None:
                    return None
                (title, instance, default, model, thread_opts_raw, driver, native_id, used, maximum, status,
                 exec_model, rep_model, run_model, run_opts_raw, run_instance, run_id, provider_thread_id, started, run_provider_thread) = row
                instance = instance or default
                driver = driver or default or instance
                if ((run_provider_thread and run_provider_thread != provider_thread_id)
                        or (run_instance and run_instance != instance)):
                    run_model = rep_model = exec_model = run_opts_raw = status = None
                running = status == "running" and (not run_instance or run_instance == instance)
                session_model = None
                try:
                    s_row = db.execute(
                        "SELECT json_extract(payload_json,'$.model') FROM orchestration_v2_projection_provider_sessions WHERE thread_id=? ORDER BY updated_at DESC LIMIT 1",
                        (thread_id,),
                    ).fetchone()
                    if s_row and s_row[0]:
                        session_model = str(s_row[0])
                except sqlite3.OperationalError:
                    pass
                context_at = None
                if driver == "codex" and provider_thread_id:
                    sample = self._codex_turn_usage(db, thread_id, provider_thread_id)
                    if sample:
                        used, turn_max, stamp = sample
                        maximum = turn_max or maximum
                        context_at = parse_iso_timestamp(stamp)
                turns = None
                if driver == "antigravity" and provider_thread_id:
                    turns = self._reported_turns(db, thread_id, provider_thread_id)
                stream_row = None
                activity_state = "working" if running else "idle"
                if running and provider_thread_id:
                    # Inspect only the newest item. A tool or a completed message ends the stream.
                    try:
                        item = db.execute("""
                            SELECT turn_item_id, updated_at, json_extract(payload_json,'$.text'),
                                   json_extract(payload_json,'$.startedAt'), type, status,
                                   json_extract(payload_json,'$.streaming')
                            FROM orchestration_v2_projection_turn_items
                            WHERE run_id=? AND thread_id=? AND provider_thread_id=?
                            ORDER BY ordinal DESC LIMIT 1
                        """, (run_id, thread_id, provider_thread_id)).fetchone()
                        if item and item[5] == "running":
                            if item[4] == "reasoning":
                                activity_state = "reasoning"
                            elif item[4] == "assistant_message" and item[6] == 1:
                                activity_state = "streaming"
                            if item[4] in ("assistant_message", "reasoning") and item[6] == 1:
                                stream_row = item[:4]
                    except sqlite3.OperationalError:
                        pass  # Older T3 databases may lack streaming projections.
        except (sqlite3.Error, OSError):
            return None
        try:
            thread_options = json.loads(thread_opts_raw) if isinstance(thread_opts_raw, str) else thread_opts_raw
        except ValueError:
            thread_options = None
        try:
            run_options = json.loads(run_opts_raw) if isinstance(run_opts_raw, str) else run_opts_raw
        except ValueError:
            run_options = None
        if not native_id and thread_id.startswith("import:"):
            native_id = thread_id.split(":", 2)[-1]
        return dict(
            thread_id=thread_id, title=title, provider=driver, instance=instance,
            model=model, run_model=run_model, exec_model=exec_model, rep_model=rep_model,
            session_model=session_model, thread_options=thread_options, run_options=run_options,
            native_id=native_id, used=used, maximum=maximum, context_at=context_at,
            running=running, run_id=run_id, run_start=parse_iso_timestamp(started), turns=turns,
            stream_row=stream_row, activity_state=activity_state,
        )

    @staticmethod
    def _codex_turn_usage(db, thread_id, provider_thread_id):
        # The provider thread's contextUsage is a checkpoint; model-step updates live on provider turns.
        try:
            return db.execute("""
                SELECT json_extract(payload_json,'$.tokenUsage.usedTokens'),
                       json_extract(payload_json,'$.tokenUsage.maxTokens'),
                       json_extract(payload_json,'$.tokenUsage.updatedAt')
                FROM orchestration_v2_projection_provider_turns
                WHERE provider_thread_id=? AND thread_id=?
                  AND json_type(payload_json,'$.tokenUsage.usedTokens') IN ('integer','real')
                  AND json_extract(payload_json,'$.tokenUsage.usedTokens') >= 0
                ORDER BY ordinal DESC LIMIT 1
            """, (provider_thread_id, thread_id)).fetchone()
        except sqlite3.OperationalError:
            # Older T3 databases may only have the provider-thread checkpoint.
            return None

    @staticmethod
    def _reported_turns(db, thread_id, provider_thread_id):
        # T3's completed main-agent turn has a matching output count and wall-clock interval.
        try:
            return db.execute("""
                SELECT COALESCE(json_extract(r.payload_json,'$.executedModel'),
                                json_extract(r.payload_json,'$.reportedModelSelection.model'),
                                json_extract(r.payload_json,'$.modelSelection.model')),
                       json_extract(t.payload_json,'$.turnTokenUsage.outputTokens'), t.started_at, t.completed_at
                FROM orchestration_v2_projection_provider_turns t
                JOIN orchestration_v2_projection_nodes n ON n.node_id=t.node_id AND n.thread_id=t.thread_id
                JOIN orchestration_v2_projection_runs r ON r.run_id=n.run_id AND r.thread_id=t.thread_id
                WHERE t.thread_id=? AND t.provider_thread_id=? AND t.status='completed'
                  AND json_extract(t.payload_json,'$.turnTokenUsage.usageStatus')='complete'
                  AND json_extract(t.payload_json,'$.turnTokenUsage.usageScope')='main_agent'
                  AND json_type(t.payload_json,'$.turnTokenUsage.outputTokens')='integer'
                ORDER BY t.ordinal
            """, (thread_id, provider_thread_id)).fetchall()
        except sqlite3.OperationalError:
            return None

    def _quota(self, active: dict[str, Any], probe: dict[str, Any], now: float) -> tuple[list, str]:
        instance = active["instance"] or ""
        cache = {}
        if re.fullmatch(r"[A-Za-z0-9_-]+", instance):
            cache = self._cached_json(self.caches_dir / (instance + ".json"))
        limits = cache.get("usageLimits") if isinstance(cache, dict) else None
        limits = limits if isinstance(limits, dict) else {}
        windows = limits.get("windows") or []
        unavailable = limits.get("unavailable")
        unavailable = unavailable if isinstance(unavailable, dict) else {}
        hint = "当前账号尚未上报额度"
        if "Sign in with Google" in str(unavailable.get("message", "")):
            hint = "T3 提示登录 Google 后才能读取此账号的额度"
        cached_stamp = parse_iso_timestamp(limits.get("checkedAt")) or 0
        log_limits = probe.get("rate_limits") or {}
        sources = [(cached_stamp, windows)]
        if active["provider"] == "codex" and log_limits:
            log_windows = [dict(id=key, usedPercent=w.get("used_percent"), windowDurationMins=w.get("window_minutes"),
                                resetsAt=w.get("resets_at")) for key in ("primary", "secondary")
                           if isinstance((w := log_limits.get(key)), dict)]
            sources.append((probe.get("rate_limits_ts") or 0, log_windows))
        for _, entries in sorted(sources, key=lambda source: source[0], reverse=True):
            available = []
            for window in entries:
                if not isinstance(window, dict):
                    continue
                used = window.get("usedPercent")
                reset = parse_iso_timestamp(window.get("resetsAt"))
                if not isinstance(used, (int, float)) or not 0 <= used <= 100 or (reset and reset <= now):
                    continue
                label = _human_window_label(window.get("label"), window.get("windowDurationMins"), window.get("kind"))
                available.append(dict(provider=active["provider"], provider_instance_id=instance, label=label,
                                      remaining_pct=round(100-used, 1), available=True,
                                      reset_in_human=_human_reset_delta(reset, now)))
            if available:
                available.sort(key=lambda q: q["label"] != "每周")
                return available, ""
        return [], hint

    def _weekly(self, active, quotas, hint, now):
        def windows(provider):
            if active and active["provider"] == provider:
                return quotas, hint
            return self._quota({"provider": provider, "instance": provider}, {}, now)

        codex, codex_hint = windows("codex")
        codex_week = next((row for row in codex if row["label"] == "每周"), None)
        agy = self.weekly_source.snapshot(now)
        if not agy["groups"]:
            fallback, _ = windows("antigravity")
            t3_week = next((row for row in fallback if row["label"] == "每周"), None)
            if t3_week:
                agy = {"state": "ready", "source": "T3 · Antigravity", "checked_at": None, "groups": [
                    {"id": "t3-weekly", "label": "账号", "remaining_pct": t3_week["remaining_pct"], "reset": None}
                ]}
        return {"codex": codex_week, "codex_hint": "" if codex_week else (codex_hint or "未上报周额度"),
                "antigravity": agy}

    def snapshot(self, *, win_title: str | None = None, details: bool = True,
                 thread_id: str | None = None) -> dict[str, Any]:
        with self._snapshot_lock:
            now = time.monotonic()
            if win_title is not None:
                self._window_seen = (win_title, now)
            else:
                caption, observed = self._window_seen
                win_title = caption if now - observed < 4 else ""
            return self._snapshot(win_title, details, thread_id)

    def _snapshot(self, win_title, details, thread_id=None):
        settings = self.settings.get()
        now = time.time()
        active = self._active_thread(win_title or "", thread_id)
        if active is None:
            self._live_text.clear()
            weekly = self._weekly(None, [], "", now) if details else None
            return {"settings": settings, "active": None, "primary_quota": None,
                    "quotas": [], "quota_hint": "", "weekly": weekly}
        probe = {}
        if active["native_id"]:
            if active["provider"] == "codex":
                probe = self.codex_probe.inspect(active["native_id"]) or {}
            elif active["provider"] == "antigravity":
                probe = self.agy_probe.inspect(active["native_id"]) or {}

        used, maximum = active["used"], active["maximum"]
        native_at = probe.get("context_at")
        native_is_newer = native_at is not None and (active["context_at"] is None or native_at > active["context_at"])
        if probe.get("used_tokens") is not None and (used is None or native_is_newer):
            used = probe["used_tokens"]
            maximum = probe.get("max_tokens") or maximum

        user_switched = bool(
            active["model"]
            and active["run_model"]
            and active["model"] != active["run_model"]
            and not active["running"]
        )
        probe_model = probe.get("model")
        worker_model = None
        if user_switched:
            raw_model = active["model"]
        else:
            exec_model = active.get("exec_model") or active.get("rep_model")
            base_model = active["run_model"] or active["session_model"] or active["model"]
            awaiting = bool(probe.get("awaiting_first_planner")) or (
                active["running"] and active["run_start"] is not None and probe.get("model_at") is not None
                and probe["model_at"] < active["run_start"]
            )
            if exec_model:
                raw_model = exec_model
            elif (
                probe_model == "gemini-flash-worker-agy"
                and str(base_model or "").startswith("gemini-pro-orchestrator")
                and not awaiting
            ):
                raw_model = base_model
                worker_model = probe_model
            elif probe_model and not awaiting:
                raw_model = probe_model
            else:
                raw_model = base_model or probe_model

        display_model = self._resolve_model_display(raw_model)
        thread_selection = ((active["model"], active["thread_options"]),)
        run_is_current = not user_switched and (
            active["running"] or not active["model"] or _model_base(active["model"]) == _model_base(raw_model)
        )
        run_selections = (
            (active["run_model"], active["run_options"]),
            (active["exec_model"], None),
            (active["rep_model"], None),
        ) if run_is_current else ()
        selections = run_selections + thread_selection if active["running"] else thread_selection + run_selections
        effort_label = _effort_for_model(raw_model, *selections)
        if (not effort_label and run_is_current and not probe.get("awaiting_first_planner")
                and raw_model and _model_base(probe_model) == _model_base(raw_model)):
            run_start = active["run_start"]

            def in_current_run(stamp):
                return not active["run_id"] or (stamp is not None and run_start is not None and stamp >= run_start)

            if in_current_run(probe.get("effort_at")):
                effort_label = _extract_effort(probe.get("effort"))
            if not effort_label and in_current_run(probe.get("model_at")):
                effort_label = _split_model_effort_suffix(probe_model)[1]

        limits = settings.get("custom_context_limits", {})
        maximum = (
            limits.get(active["thread_id"])
            or limits.get(raw_model)
            or limits.get(display_model)
            or maximum
            or probe.get("max_tokens")
        )
        pct = round(min(100, 100 * used / maximum), 1) if used is not None and maximum and maximum > 0 else None
        quotas, hint = self._quota(active, probe, now) if details else ([], "")
        stats = probe
        mode = "last_step"
        total = probe.get("total_output_tokens")
        ended = probe.get("sample_ended_at")
        current_step = bool(active["running"] and active["run_start"] is not None and ended is not None
                            and ended >= active["run_start"] and _model_base(probe_model) == _model_base(worker_model or raw_model))
        if active["turns"]:
            samples = []
            total = 0
            for model, count, started, completed in active["turns"]:
                total += count
                start, end = parse_iso_timestamp(started), parse_iso_timestamp(completed)
                if start is not None and end is not None and end > start:
                    samples.append(RateSample(_model_base(model), count, end - start, end))
            if not current_step:
                stats = rate_stats(samples, _model_base(raw_model))
                mode = "last_turn"
        elif user_switched or (raw_model and _model_base(probe_model) != _model_base(worker_model or raw_model)):
            stats = {}
        stream = None
        row = active["stream_row"]
        if row and isinstance(row[2], str):
            key = (active["thread_id"], active["run_id"], raw_model, row[0])
            stream = self._live_text.observe(key, row[2], parse_iso_timestamp(row[1]), now,
                                             parse_iso_timestamp(row[3]))
        else:
            self._live_text.clear()
        return {
            "settings": settings,
            "stream_window": stream,
            "active": {
                "thread_id": active["thread_id"],
                "thread_title": active["title"],
                "model": display_model,
                "model_id": raw_model,
                "model_tag": self._resolve_model_display(worker_model) or effort_label,
                "worker_model": worker_model,
                "effort": effort_label,
                "provider": active["provider"],
                "is_generating": active["running"],
                "activity_state": active["activity_state"],
                "used_tokens": used,
                "max_tokens": maximum,
                "used_pct": pct,
                "near_limit": pct is not None and pct >= settings["warn_usage_pct"],
                "tok_per_sec": stats.get("tok_per_sec"),
                "peak_tok_per_sec": stats.get("peak_tok_per_sec"),
                "avg_tok_per_sec": stats.get("avg_tok_per_sec"),
                "total_output_tokens": total,
                "total_scope": "reported_turns" if active["turns"] else "provider_session",
                "last_step_tokens": stats.get("last_step_tokens"),
                "last_step_duration_sec": stats.get("last_step_duration_sec"),
                "cached_tokens": probe.get("cached_tokens"),
                "cached_pct": probe.get("cached_pct"),
                "current_sample": current_step and mode == "last_step" and stats.get("tok_per_sec") is not None,
                "speed_mode": mode if stats.get("tok_per_sec") is not None else "waiting",
                "tps_history": stats.get("tps_history") or [],
                "sample_ended_at": stats.get("sample_ended_at"),
            },
            "primary_quota": quotas[0] if quotas else None,
            "quotas": quotas,
            "quota_hint": hint,
            "weekly": self._weekly(active, quotas, hint, now) if details else None,
        }
