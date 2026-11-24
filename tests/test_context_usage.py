"""Context readings follow the visible Codex session across an automatic compaction."""

import json
import sqlite3
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock

from telemetry import CodexLogProbe, SettingsManager, T3TelemetryHub


class ContextUsageTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        state_db = root / "state.sqlite"
        self.db = sqlite3.connect(state_db)
        self.addCleanup(self.db.close)
        self.db.executescript("""
            CREATE TABLE projection_projects (project_id, title);
            CREATE TABLE orchestration_v2_projection_threads (
                thread_id, project_id, title, default_provider, active_provider_thread_id,
                archived_at, deleted_at, payload_json, provider_instance_id);
            CREATE TABLE orchestration_v2_projection_provider_threads (
                provider_thread_id, driver, payload_json);
            CREATE TABLE orchestration_v2_projection_provider_turns (
                thread_id, provider_thread_id, ordinal, payload_json);
            CREATE TABLE orchestration_v2_projection_runs (
                run_id, thread_id, ordinal, status, payload_json, provider_instance_id);
            INSERT INTO projection_projects VALUES ('project', 'Project');
            INSERT INTO orchestration_v2_projection_threads VALUES
                ('visible','project','Visible','codex','provider-thread',NULL,NULL,'{}','codex');
        """)
        checkpoint = {"nativeThreadRef": {"nativeId":"native-fixture"},
                      "contextUsage": {"usedTokens":262987, "maxTokens":475000}}
        self.db.execute("INSERT INTO orchestration_v2_projection_provider_threads VALUES (?,?,?)",
                        ("provider-thread", "codex", json.dumps(checkpoint)))
        self.db.commit()
        sessions = root / "sessions"
        sessions.mkdir()
        self.rollout = sessions / "rollout-native-fixture.jsonl"
        weekly = Mock()
        weekly.snapshot.return_value = {"groups": [], "state": "unavailable"}
        self.hub = T3TelemetryHub(state_db_path=state_db, caches_dir=root, codex_probe=CodexLogProbe(sessions),
                                  settings=SettingsManager(root / "runtime"), weekly_source=weekly)

    def turn(self, ordinal, usage, thread="visible", provider_thread="provider-thread"):
        with self.db:
            self.db.execute("INSERT INTO orchestration_v2_projection_provider_turns VALUES (?,?,?,?)",
                            (thread, provider_thread, ordinal, json.dumps({"tokenUsage": usage})))

    def native(self, time, used, maximum=475000):
        info = {"model_context_window":maximum, "last_token_usage":{"total_tokens":used}}
        record = {"timestamp":time, "type":"event_msg", "payload":{"type":"token_count","info":info}}
        with self.rollout.open("a", encoding="utf-8") as log:
            log.write(json.dumps(record) + "\n")

    def check_both_views(self, used, maximum):
        for details in (False, True):
            with self.subTest(details=details, used=used):
                active = self.hub.snapshot(win_title="Project / Visible", details=details)["active"]
                self.assertEqual((active["used_tokens"], active["max_tokens"]), (used, maximum))
                self.assertEqual(active["used_pct"], round(100 * used / maximum, 1))

    def test_visible_turn_and_native_log_across_compaction(self):
        # Actual sequence behind the reported 55% reading at the 450k threshold.
        self.native("2026-11-19T02:40:52.276Z", 262987)
        pre = {"usedTokens":451264, "maxTokens":475000, "updatedAt":"2026-11-19T03:22:22.845Z"}
        self.turn(1, pre)
        self.turn(2, {})  # A new turn can start before its first usage event.
        unrelated = {"usedTokens":999, "maxTokens":999, "updatedAt":"2026-11-19T03:29:00Z"}
        self.turn(5, unrelated, provider_thread="other-provider-thread")
        self.turn(6, unrelated, thread="other-thread")
        self.check_both_views(451264, 475000)
        self.native("2026-11-19T03:25:24.295Z", 47136)
        self.check_both_views(47136, 475000)
        self.turn(3, {"usedTokens":36581,"maxTokens":475000,"updatedAt":"2026-11-19T03:25:40.319Z"})
        self.check_both_views(36581, 475000)

    def test_legacy_checkpoint_and_unreported_or_zero_usage(self):
        with self.db:
            self.db.execute("DROP TABLE orchestration_v2_projection_provider_turns")
        self.rollout.write_text('{"type":"session_meta","payload":{}}\n', encoding="utf-8")
        self.check_both_views(262987, 475000)
        self.native("2026-11-19T03:25:24.295Z", 47136, 200000)
        self.check_both_views(47136, 200000)
        self.native("2026-11-19T03:26:10Z", 0, 200000)
        self.check_both_views(0, 200000)
        self.hub.settings.update({"custom_context_limit":{"key":"visible","tokens":300000}})
        self.check_both_views(0, 300000)
