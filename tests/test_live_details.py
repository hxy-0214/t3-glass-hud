"""Regression checks for the current thread's streaming speed and independent weekly pools."""

import json
import tempfile
import threading
import time
import unittest
from datetime import datetime, timezone
from pathlib import Path
from unittest.mock import Mock

from stream_rate import LiveTextWindow, RateSample, rate_stats
from telemetry import SettingsManager, T3TelemetryHub
from weekly_quota import AntigravityWeekly, parse_weekly


def usage(*buckets):
    return {"status": "SUCCESS", "command": {"name": "usage", "data": {
        "groups": [{"name": name, "buckets": rows} for name, rows in buckets]}}}


def bucket(key, percent, window="weekly", reset=None):
    return {"id": key, "remaining_fraction": percent, "window": window, "reset_time": reset}


class LiveDetailsTests(unittest.TestCase):
    def test_stream_text_uses_matching_item_and_fresh_appends(self):
        state = LiveTextWindow()
        key = ("thread", "run", "model", "item")
        self.assertIsNone(state.observe(key, "你好", 100, 100))
        sample = state.observe(key, "你好，世界", 102, 102)
        self.assertEqual((sample["text"], sample["seconds"]), ("，世界", 2))
        self.assertEqual(state.observe(key, "你好，世界", 102, 103), sample)
        self.assertIsNone(state.observe(key, "你好，世界", 102, 112))
        self.assertIsNone(state.observe(key, "另起一段", 113, 113))
        self.assertIsNone(state.observe(key, "另写一句", 114, 114))
        self.assertIsNone(state.observe(("other", *key[1:]), "另写一句话", 115, 115))
        first = state.observe(key, "首批可见文本", 120, 120, started=118.5)
        self.assertEqual((first["text"], first["seconds"]), ("首批可见文本", 1.5))

    def test_weighted_rate_includes_short_steps_and_is_model_scoped(self):
        samples = [RateSample("a", 5, .5, 1), RateSample("b", 1000, 1, 2), RateSample("a", 145, 2.5, 5)]
        stats = rate_stats(samples, "a")
        self.assertEqual((stats["tok_per_sec"], stats["avg_tok_per_sec"], stats["peak_tok_per_sec"]), (58, 50, 58))
        self.assertEqual(stats["tps_history"], [10, 58])
        self.assertEqual(rate_stats(samples, "new")["tps_history"], [])

    def test_weekly_windows_preserve_zero_and_reject_expired(self):
        now = time.time()
        past = datetime.fromtimestamp(now-60, timezone.utc).isoformat()
        result = parse_weekly(usage(
            ("Gemini Models", [bucket("gemini-5h", .05, "5h"), bucket("gemini-weekly", 0)]),
            ("Claude and GPT models", [bucket("3p-weekly", .834), bucket("old", 1, reset=past)]),
            ("invalid", [bucket("oversized", 1.1), bucket("bool", True)])), now)
        self.assertEqual([(r["label"], r["remaining_pct"]) for r in result], [("Gemini", 0), ("Claude/GPT", 83.4)])
        self.assertEqual(parse_weekly({"status":"ERROR"}, now), [])

    def test_weekly_fetch_is_asynchronous_and_shared(self):
        started, release = threading.Event(), threading.Event()
        calls = []
        def loader():
            calls.append(1)
            started.set()
            release.wait(2)
            return usage(("Gemini Models", [bucket("gemini-weekly", .8)]))
        source = AntigravityWeekly(loader)
        try:
            self.assertEqual(source.snapshot(time.time())["state"], "loading")
            self.assertTrue(started.wait(1))
            for _ in range(5):
                self.assertEqual(source.snapshot(time.time())["state"], "loading")
        finally:
            release.set()
        end = time.monotonic()+2
        while source.snapshot(time.time())["state"] == "loading" and time.monotonic() < end:
            time.sleep(.01)
        self.assertEqual(source.snapshot(time.time())["groups"][0]["remaining_pct"], 80)
        self.assertEqual(len(calls), 1)
        self.assertEqual(source.snapshot(time.time()+901)["groups"], [])

    def test_compact_does_not_fetch_quotas_and_details_keep_both_accounts(self):
        source = Mock()
        source.snapshot.return_value = {"groups": [{"label":"Gemini","remaining_pct":82},
                                                   {"label":"Claude/GPT","remaining_pct":83}], "state":"ready"}
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root/"codex.json").write_text(json.dumps({"usageLimits":{"windows":[
                {"kind":"weekly","usedPercent":23,"windowDurationMins":10080,"resetsAt":time.time()+3600}]}}))
            hub = T3TelemetryHub(state_db_path=root/"unused", caches_dir=root, weekly_source=source,
                                 settings=SettingsManager(root/"runtime"))
            self.assertIsNone(hub.snapshot(win_title="", details=False)["weekly"])
            source.snapshot.assert_not_called()
            week = hub.snapshot(win_title="", details=True)["weekly"]
            self.assertEqual(week["codex"]["remaining_pct"],77)
            self.assertEqual([r["label"] for r in week["antigravity"]["groups"]], ["Gemini", "Claude/GPT"])
            source.snapshot.assert_called_once()
