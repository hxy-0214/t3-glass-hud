"""Read weekly Antigravity model pools via the signed-in CLI's read-only /usage command."""
from datetime import datetime
import json
import os
from pathlib import Path
import shutil
import subprocess
import threading
import time


def _reset_epoch(value):
    if not isinstance(value, str):
        return None
    try:
        return datetime.fromisoformat(value.replace("Z", "+00:00")).timestamp()
    except (ValueError, OverflowError, OSError):
        return None


def parse_weekly(payload: dict, now: float) -> list[dict]:
    if payload.get("status") != "SUCCESS" or (payload.get("command") or {}).get("name") not in ("usage", "quota"):
        return []
    groups = (payload["command"].get("data") or {}).get("groups") or []
    result = []
    for group in groups:
        for bucket in group.get("buckets") or []:
            fraction = bucket.get("remaining_fraction")
            if bucket.get("window") != "weekly" or type(fraction) not in (float, int) or not 0 <= fraction <= 1:
                continue
            reset = _reset_epoch(bucket.get("reset_time"))
            if reset is not None and reset <= now:
                continue
            identity = str(bucket.get("id") or group.get("name") or "")
            label = {"gemini-weekly": "Gemini", "3p-weekly": "Claude/GPT"}.get(identity, group.get("name") or identity)
            result.append({"id": identity, "label": label, "remaining_pct": round(100 * fraction, 1), "reset": reset})
    return result


def read_cli() -> dict:
    installed = shutil.which("agy")
    if not installed:
        candidate = Path.home() / ".local/bin/agy.exe"
        if not candidate.is_file():
            raise FileNotFoundError("agy")
        installed = str(candidate)
    result = subprocess.run([installed, "-p", "/usage", "--output-format", "json"],
                            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                            timeout=24, check=True,
                            creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0)
    return json.loads(result.stdout.decode("utf-8-sig"))


class AntigravityWeekly:
    def __init__(self, loader=read_cli):
        self.loader = loader
        self.lock = threading.Lock()
        self.loading = False
        self.retry_at = 0.0
        self.checked = 0.0
        self.rows = []
        self.last_ok = False

    def _refresh(self):
        try:
            rows = parse_weekly(self.loader(), time.time())
        except (OSError, subprocess.SubprocessError, ValueError, AttributeError, TypeError):
            rows = []
        with self.lock:
            self.last_ok = bool(rows)
            if rows:
                self.rows, self.checked = rows, time.time()
            self.retry_at = time.monotonic() + (300 if rows else 60)
            self.loading = False

    def snapshot(self, now: float):
        with self.lock:
            if not self.loading and time.monotonic() >= self.retry_at:
                self.loading = True
                threading.Thread(target=self._refresh, name="Antigravity weekly usage", daemon=True).start()
            rows = [r for r in self.rows if (r["reset"] is None or r["reset"] > now) and now - self.checked < 900]
            if rows:
                state = "ready" if self.last_ok else "cached"
            else:
                state = "loading" if self.loading else "unavailable"
            return {"groups": rows, "state": state, "checked_at": self.checked or None, "source": "Antigravity CLI"}

