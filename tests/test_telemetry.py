"""Unit and integration tests for T3 Glass HUD telemetry, HTTP API, and build."""

from __future__ import annotations

import json
import sqlite3
import sys
import tempfile
import threading
import time
import unittest
import urllib.error
import urllib.request
import zipfile
from contextlib import closing
from pathlib import Path
from unittest.mock import patch

ROOT_DIR = Path(__file__).resolve().parent.parent
if str(ROOT_DIR) not in sys.path:
    sys.path.insert(0, str(ROOT_DIR))

from server import (
    BIN_DIR,
    HOST_EXE,
    REQUIRED_WEBVIEW2_FILES,
    _is_interactive_default_desktop,
    build_host,
    bundled_host,
    create_http_server,
)
import telemetry
from telemetry import (
    AntigravityLogProbe,
    CodexLogProbe,
    SettingsManager,
    T3TelemetryHub,
)
from weekly_quota import AntigravityWeekly


class TelemetryUnitTests(unittest.TestCase):
    def test_delayed_codex_checkpoints_and_replayed_responses(self):
        def record(second, kind, payload):
            return {"timestamp": f"2026-11-23T12:00:{second}Z", "type": kind, "payload": payload}

        checkpoint = {"type": "token_count", "info": {
            "last_token_usage": {"output_tokens": 500}, "total_token_usage": {"output_tokens": 500}}}
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "rollout-checkpoint-1234.jsonl"
            rows = [
                record("00", "event_msg", {"type": "task_started"}),
                record("07", "response_item", {"type": "function_call"}),
                record("40", "response_item", {"type": "function_call_output"}),
                record("40.005", "event_msg", checkpoint),
                record("42", "event_msg", checkpoint),
            ]
            path.write_text("".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
            probe = CodexLogProbe(Path(tmp))
            legacy = probe.inspect("checkpoint-1234")
            self.assertEqual((legacy["total_output_tokens"], legacy["tps_history"]), (500, []))
            self.assertIsNone(legacy["tok_per_sec"])

            usage = {"response_id": "r1", "usage": {"output_tokens": 100},
                     "thread_token_usage": {"output_tokens": 600}}
            unkeyed = record("50", "token_usage_record", {"usage": {"output_tokens": 50}})
            latest = {"response_id": "r3", "usage": {"output_tokens": 25},
                      "thread_token_usage": {"output_tokens": 675}}
            with path.open("a", encoding="utf-8") as log:
                for row in (record("45", "token_usage_record", usage), record("46", "token_usage_record", usage),
                            unkeyed, unkeyed, record("55", "token_usage_record", latest)):
                    log.write(json.dumps(row) + "\n")
            measured = probe.inspect("checkpoint-1234")
            self.assertEqual(measured["total_output_tokens"], 675)
            self.assertEqual(measured["tps_history"], [20, 10, 5])

    def test_codex_probe_incremental_and_tool_gap_excluded(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            sess_dir = Path(tmp) / "2026" / "11" / "18"
            sess_dir.mkdir(parents=True)
            log_file = sess_dir / "rollout-2026-11-18T10-00-00-cid-12345678.jsonl"

            lines_part1 = [
                {
                    "timestamp": "2026-11-18T08:00:00.000Z",
                    "type": "event_msg",
                    "payload": {"type": "task_started"},
                },
                {
                    "timestamp": "2026-11-18T08:00:10.000Z",
                    "type": "token_usage_record",
                    "payload": {
                        "usage": {
                            "input_tokens": 50000,
                            "cached_input_tokens": 45000,
                            "output_tokens": 500,
                            "reasoning_output_tokens": 200,
                            "total_tokens": 50500,
                        }
                    },
                },
                {
                    "timestamp": "2026-11-18T08:00:10.050Z",
                    "type": "event_msg",
                    "payload": {
                        "type": "token_count",
                        "info": {
                            "model_context_window": 475000,
                            "last_token_usage": {
                                "input_tokens": 50000,
                                "cached_input_tokens": 45000,
                                "output_tokens": 500,
                                "total_tokens": 50500,
                            },
                        },
                        "rate_limits": {
                            "primary": {"used_percent": 16.0, "window_minutes": 10080, "resets_at": 1800000000},
                            "credits": {"balance": "37908.5"},
                            "plan_type": "prolite",
                        },
                    },
                },
            ]
            log_file.write_text("\n".join(json.dumps(x) for x in lines_part1) + "\n", encoding="utf-8")

            probe = CodexLogProbe(sessions_root=Path(tmp))
            res1 = probe.inspect("cid-12345678")
            self.assertIsNotNone(res1)
            assert res1 is not None
            self.assertEqual(res1["used_tokens"], 50500)
            self.assertEqual(res1["input_tokens"], 5000)
            self.assertEqual(res1["cached_tokens"], 45000)
            self.assertEqual(res1["output_tokens"], 500)
            self.assertEqual(res1["max_tokens"], 475000)
            self.assertEqual(res1["tok_per_sec"], 50.0)
            self.assertEqual(res1["tps_history"], [50.0])

            # Simulate a 30s tool execution gap, followed by a 5s inference outputting 400 tokens -> 80.0 tok/s.
            lines_part2 = [
                {
                    "timestamp": "2026-11-18T08:00:40.000Z",
                    "type": "response_item",
                    "payload": {"type": "function_call_output"},
                },
                {
                    "timestamp": "2026-11-18T08:00:45.000Z",
                    "type": "token_usage_record",
                    "payload": {
                        "usage": {
                            "input_tokens": 67000,
                            "cached_input_tokens": 66000,
                            "output_tokens": 400,
                            "reasoning_output_tokens": 120,
                            "total_tokens": 67400,
                        }
                    },
                },
                {
                    "timestamp": "2026-11-18T08:00:45.020Z",
                    "type": "event_msg",
                    "payload": {
                        "type": "token_count",
                        "info": {
                            "model_context_window": 475000,
                            "last_token_usage": {
                                "input_tokens": 67000,
                                "cached_input_tokens": 66000,
                                "output_tokens": 400,
                                "total_tokens": 67400,
                            },
                        },
                    },
                },
                {
                    "timestamp": "2026-11-18T08:00:45.100Z",
                    "type": "event_msg",
                    "payload": {"type": "task_complete"},
                },
            ]
            with log_file.open("a", encoding="utf-8") as fh:
                fh.write("\n".join(json.dumps(x) for x in lines_part2) + "\n")

            res2 = probe.inspect("cid-12345678")
            assert res2 is not None
            self.assertEqual(res2["used_tokens"], 67400)
            self.assertEqual(res2["tok_per_sec"], 80.0)
            self.assertEqual(res2["tps_history"], [50.0, 80.0])
            self.assertEqual(res2["avg_tok_per_sec"], 60.0)
            self.assertFalse(res2["is_generating"])

    def test_antigravity_probe_incremental(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            brain = Path(tmp) / "brain"
            conv_id = "conv-abcd-1234"
            logs_dir = brain / conv_id / ".system_generated" / "logs"
            logs_dir.mkdir(parents=True)
            log_file = logs_dir / "transcript_full.jsonl"

            rows = [
                {
                    "step_index": 0,
                    "type": "USER_INPUT",
                    "source": "USER_EXPLICIT",
                    "created_at": "2026-11-18T08:00:00Z",
                    "status": "DONE",
                },
                {
                    "step_index": 1,
                    "type": "PLANNER_RESPONSE",
                    "source": "MODEL",
                    "created_at": "2026-11-18T08:00:01Z",
                    "input_tokens": 2000,
                    "cache_read_tokens": 64000,
                    "output_tokens": 400,
                    "status": "DONE",
                },
                {
                    "step_index": 2,
                    "type": "GENERIC",
                    "source": "MODEL",
                    "created_at": "2026-11-18T08:00:06Z",
                    "status": "DONE",
                },
            ]
            log_file.write_text("\n".join(json.dumps(r) for r in rows) + "\n", encoding="utf-8")

            probe = AntigravityLogProbe(brain_dirs=[brain])
            res = probe.inspect(conv_id)
            self.assertIsNotNone(res)
            assert res is not None
            self.assertEqual(res["used_tokens"], 66400)
            self.assertEqual(res["input_tokens"], 2000)
            self.assertEqual(res["cached_tokens"], 64000)
            self.assertEqual(res["output_tokens"], 400)
            self.assertEqual(res["tok_per_sec"], 80.0)
            self.assertEqual(res["tps_history"], [80.0])

    def test_hub_synthetic_sqlite_and_http_api(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            db_path = root / "statev2.sqlite"
            caches_dir = root / "caches"
            caches_dir.mkdir()
            sessions_dir = root / "codex_sessions"
            sessions_dir.mkdir()
            runtime_dir = root / "runtime"

            (caches_dir / "codex.json").write_text(
                json.dumps(
                    {
                        "usageLimits": {
                            "checkedAt": "2026-11-18T09:00:00Z",
                            "windows": [
                                {
                                    "id": "primary",
                                    "kind": "weekly",
                                    "label": "Weekly",
                                    "usedPercent": 16,
                                    "windowDurationMins": 10080,
                                    "resetsAt": time.time() + 86400,
                                }
                            ],
                        }
                    }
                ),
                encoding="utf-8",
            )
            (caches_dir / "antigravity.json").write_text(
                json.dumps({"usageLimits": {"windows": [], "unavailable": {"message": "Sign in with Google to see Antigravity limits."}}}),
                encoding="utf-8",
            )

            with closing(sqlite3.connect(db_path)) as db, db:
                db.executescript(
                    """
                    CREATE TABLE orchestration_v2_projection_threads (
                        thread_id TEXT PRIMARY KEY,
                        project_id TEXT,
                        title TEXT,
                        default_provider TEXT,
                        active_provider_thread_id TEXT,
                        updated_at TEXT,
                        archived_at TEXT,
                        deleted_at TEXT,
                        payload_json TEXT,
                        provider_instance_id TEXT
                    );
                    CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY, title TEXT);
                    INSERT INTO projection_projects VALUES ('p','Glass');
                    CREATE TABLE orchestration_v2_projection_provider_threads (
                        provider_thread_id TEXT PRIMARY KEY,
                        thread_id TEXT,
                        driver TEXT,
                        payload_json TEXT
                    );
                    CREATE TABLE orchestration_v2_projection_runs (
                        run_id TEXT PRIMARY KEY,
                        thread_id TEXT,
                        ordinal INTEGER,
                        status TEXT,
                        requested_at TEXT,
                        payload_json TEXT,
                        provider_instance_id TEXT
                    );
                    """
                )
                db.execute(
                    "INSERT INTO orchestration_v2_projection_threads VALUES (?,?,?,?,?,?,?,?,?,?)",
                    (
                        "t-main-1",
                        "p",
                        "Test Main Thread",
                        "codex",
                        "pt-1",
                        "2026-11-18T09:00:00Z",
                        None,
                        None,
                        json.dumps({"modelSelection": {"model": "gpt-6.2-astra"}}),
                        "codex",
                    ),
                )
                db.execute(
                    "INSERT INTO orchestration_v2_projection_provider_threads VALUES (?,?,?,?)",
                    (
                        "pt-1",
                        "t-main-1",
                        "codex",
                        json.dumps(
                            {
                                "nativeThreadRef": {"driver": "codex", "nativeId": "nat-9999"},
                                "contextUsage": {"usedTokens": 68000, "maxTokens": 475000},
                            }
                        ),
                    ),
                )
                db.execute(
                    "INSERT INTO orchestration_v2_projection_runs VALUES (?,?,?,?,?,?,?)",
                    ("r-1", "t-main-1", 1, "running", "2026-11-18T09:00:00Z", json.dumps({"modelSelection":{"model":"gpt-6.2-astra"}}), "codex"),
                )

            hub = T3TelemetryHub(
                state_db_path=db_path,
                caches_dir=caches_dir,
                codex_probe=CodexLogProbe(sessions_root=sessions_dir),
                agy_probe=AntigravityLogProbe(brain_dirs=[]),
                settings=SettingsManager(runtime_dir),
                weekly_source=AntigravityWeekly(loader=lambda: {}),
            )

            # An unrelated newer run and a legacy manual selection cannot override the visible window.
            with closing(sqlite3.connect(db_path)) as db, db:
                db.execute("INSERT INTO orchestration_v2_projection_threads VALUES (?,?,?,?,?,?,?,?,?,?)",
                           ("other", "p", "Background", "antigravity", None, "2099-01-01", None, None,
                            json.dumps({"modelSelection":{"model":"gemini"}}), "antigravity"))
            hub.settings.update({"selected_thread": "other"})
            for caption in ("Glass / Test Main Thread", "Running: Test Main Thread - Glass",
                            "Glass / Test Main Thread - T3 Code (Beta)",
                            "Glass / Test Main Thread - T3 Code (Nightly) v2.4.0",
                            "Glass / Test Main Thread - T3 Code (Nightly) v0.1.13-nightly.20261125.5258"):
                self.assertEqual(hub.snapshot(win_title=caption)["active"]["thread_id"], "t-main-1")
            for caption in ("", "T3 Code (Nightly)", "Different / Test Main Thread",
                            "Different / Prefix: Test Main Thread - Glass",
                            "Glass / Test Main Thread - T3 Code unrelated"):
                self.assertIsNone(hub.snapshot(win_title=caption)["active"])
            with closing(sqlite3.connect(db_path)) as db, db:
                db.execute("UPDATE orchestration_v2_projection_threads SET title='Test Main Thread' WHERE thread_id='other'")
            # A running turn cannot disambiguate two openable threads with the same caption.
            self.assertIsNone(hub.snapshot(win_title="Glass / Test Main Thread")["active"])
            with closing(sqlite3.connect(db_path)) as db, db:
                db.execute("UPDATE orchestration_v2_projection_threads SET title='Background' WHERE thread_id='other'")
            agy = hub.snapshot(win_title="Glass / Background")
            self.assertIsNone(agy["primary_quota"])
            self.assertNotIn("threads", agy)
            self.assertIsNone(hub.codex_probe.locate("missing-123456"))
            server, token, shutdown_evt = create_http_server(hub, port=0, token="unit-test-token")
            port = int(server.server_address[1])
            thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)
            thread.start()
            try:
                opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
                # Unauthenticated /api/snapshot must be rejected with 403.
                with self.assertRaises(urllib.error.HTTPError) as ctx:
                    opener.open(f"http://127.0.0.1:{port}/api/snapshot", timeout=2)
                self.assertEqual(ctx.exception.code, 403)
                ctx.exception.close()

                # Authenticated snapshot succeeds and reflects DB + quota cache.
                req = urllib.request.Request(
                    f"http://127.0.0.1:{port}/api/snapshot?win_title=Glass%20%2F%20Test%20Main%20Thread",
                    headers={"X-Hud-Token": token},
                )
                with opener.open(req, timeout=2) as resp:
                    snap = json.loads(resp.read().decode("utf-8"))
                self.assertEqual(snap["active"]["used_tokens"], 68000)
                self.assertEqual(snap["active"]["max_tokens"], 475000)
                self.assertAlmostEqual(snap["active"]["used_pct"], 14.3, places=1)
                self.assertEqual(snap["primary_quota"]["remaining_pct"], 84.0)
                self.assertEqual(snap["primary_quota"]["label"], "每周")

                # Visible text can grow while the provider has not reported a token count.
                from datetime import datetime, timezone
                stamp = time.time() - .6
                def write_stream(db, size, at):
                    db.execute("DELETE FROM orchestration_v2_projection_turn_items")
                    db.execute("INSERT INTO orchestration_v2_projection_turn_items VALUES (?,?,?,?,?,?,?,?,?)",
                               ("t-main-1","r-1","pt-1","item",1,"assistant_message","running",
                                datetime.fromtimestamp(at,timezone.utc).isoformat(),
                                json.dumps({"messageId":"msg","streaming":True,"text":"x"*size})))
                with closing(sqlite3.connect(db_path)) as db, db:
                    db.execute("""CREATE TABLE orchestration_v2_projection_turn_items (
                        thread_id,run_id,provider_thread_id,turn_item_id,ordinal,type,status,updated_at,payload_json)""")
                    write_stream(db, 100, stamp)
                with opener.open(req, timeout=2) as resp:
                    initial = json.load(resp)
                self.assertEqual(initial["active"]["speed_mode"], "waiting")
                self.assertEqual(initial["active"]["activity_state"], "streaming")
                self.assertIsNone(initial["stream_window"])
                with closing(sqlite3.connect(db_path)) as db, db:
                    write_stream(db, 180, stamp+.5)
                with opener.open(req, timeout=2) as resp:
                    snapshot = json.load(resp)
                stream = snapshot["active"]
                self.assertEqual((stream["speed_mode"], stream["tok_per_sec"]), ("waiting", None))
                self.assertEqual(snapshot["stream_window"]["text"], "x" * 80)
                self.assertAlmostEqual(snapshot["stream_window"]["seconds"], .5, places=4)
                with closing(sqlite3.connect(db_path)) as db, db:
                    db.execute("UPDATE orchestration_v2_projection_turn_items SET type='command_execution'")
                with opener.open(req, timeout=2) as resp:
                    working = json.load(resp)
                self.assertIsNone(working["stream_window"])
                self.assertEqual(working["active"]["activity_state"], "working")
                with closing(sqlite3.connect(db_path)) as db, db:
                    db.execute("UPDATE orchestration_v2_projection_turn_items SET type='reasoning'")
                with opener.open(req, timeout=2) as resp:
                    self.assertEqual(json.load(resp)["active"]["activity_state"], "reasoning")

                # A saved desktop position and unrelated preferences survive the old dock configuration.
                original = {"dock_mode": "t3", "offset_right": 77, "offset_bottom": 66,
                            "free_right": 91, "free_bottom": 109, "warn_usage_pct": 87,
                            "custom_context_limits": {"sample-model": 180000}, "another_preference": True}
                hub.settings.path.write_text(json.dumps(original), encoding="utf-8")
                migrated = hub.settings.get()
                self.assertEqual((migrated["free_right"], migrated["free_bottom"]), (91, 109))
                self.assertNotIn("dock_mode", migrated)
                post_req = urllib.request.Request(
                    f"http://127.0.0.1:{port}/api/settings",
                    data=json.dumps({"free_right": 3000, "free_bottom": 54, "free_monitor": r"\\.\DISPLAY2"}).encode("utf-8"),
                    headers={"Content-Type": "application/json", "X-Hud-Token": token},
                    method="POST",
                )
                with opener.open(post_req, timeout=2) as resp:
                    post_res = json.loads(resp.read().decode("utf-8"))
                self.assertTrue(post_res["ok"])
                reloaded = SettingsManager(hub.settings.runtime_root).get()
                self.assertEqual(reloaded, post_res["settings"])
                self.assertEqual((reloaded["free_right"], reloaded["free_bottom"]), (3000, 54))
                self.assertEqual(reloaded["free_monitor"], r"\\.\DISPLAY2")
                self.assertEqual(reloaded["warn_usage_pct"], 87)
                self.assertEqual(reloaded["custom_context_limits"], {"sample-model": 180000})
                stored = json.loads(hub.settings.path.read_text("utf-8"))
                self.assertTrue(stored["another_preference"])
                self.assertFalse({"dock_mode", "offset_right", "offset_bottom"} & stored.keys())
            finally:
                shutdown_evt.set()
                server.shutdown()
                server.server_close()
                thread.join(timeout=2)

    def test_service_record_must_match_the_running_pid_and_token(self) -> None:
        import os
        from server import _service_health

        hub = T3TelemetryHub(weekly_source=AntigravityWeekly(loader=lambda: {}))
        http, key, _ = create_http_server(hub, token="current-key")
        thread = threading.Thread(target=http.serve_forever, kwargs={"poll_interval": .05}, daemon=True)
        thread.start()
        try:
            record = {"port": http.server_port, "pid": os.getpid(), "token": key}
            self.assertTrue(_service_health(record))
            self.assertIsNone(_service_health({**record, "pid": -1}))
            self.assertIsNone(_service_health({**record, "token": "previous-key"}))
        finally:
            http.shutdown()
            http.server_close()
            thread.join(2)

    def test_real_machine_snapshot_and_build_artifacts(self) -> None:
        exe = build_host(force=False)
        self.assertTrue(exe.is_file())
        self.assertEqual(exe, HOST_EXE)
        self.assertEqual(bundled_host(), HOST_EXE)
        for name in REQUIRED_WEBVIEW2_FILES:
            p = BIN_DIR / name
            self.assertTrue(p.is_file(), f"Missing {p}")
            self.assertGreater(p.stat().st_size, 0)

        hub = T3TelemetryHub(weekly_source=AntigravityWeekly(loader=lambda: {}))
        _ = hub.snapshot()  # warm scan
        t0 = time.perf_counter()
        snap = hub.snapshot()
        elapsed_ms = (time.perf_counter() - t0) * 1000.0
        self.assertIn("active", snap)
        self.assertIn("quotas", snap)
        self.assertLess(elapsed_ms, 500.0)
        self.assertIsInstance(_is_interactive_default_desktop(), bool)

    def test_start_installs_bundle_over_old_running_host_on_crlf_checkout(self) -> None:
        import server

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / server.HOST_CS.name
            source.write_bytes(server.HOST_CS.read_bytes().replace(b"\r\n", b"\n").replace(b"\n", b"\r\n"))
            exe = root / HOST_EXE.name
            exe.write_bytes(b"older installed host")
            with patch.multiple(server, HOST_CS=source, BIN_DIR=root, HOST_EXE=exe), \
                 patch.object(server, "_stop_host_process") as stop:
                self.assertEqual(build_host(replace_running=True), exe)
                stop.assert_called_once_with()
                with zipfile.ZipFile(server.HOST_BUNDLE) as bundle:
                    self.assertEqual(exe.read_bytes(), bundle.read(exe.name))
                stop.reset_mock()
                self.assertEqual(build_host(replace_running=True), exe)
                stop.assert_not_called()

    def test_current_model_throughput_and_thread_totals(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            db_path = root / "statev2.sqlite"
            caches_dir = root / "caches"
            caches_dir.mkdir()
            (caches_dir / "antigravity.json").write_text(
                json.dumps({"models": [
                    {"slug": "gemini-pro-orchestrator", "name": "Orchestrator (Carbon)"},
                    {"slug": "gemini-4-carbon", "name": "Gemini 4 Carbon"},
                ]}),
                encoding="utf-8",
            )
            brain = root / "brain"
            logs_dir = brain / "agy-native-1234" / ".system_generated" / "logs"
            logs_dir.mkdir(parents=True)
            agy_lines = [
                json.dumps({"step_index": 0, "type": "USER_INPUT", "source": "USER_EXPLICIT", "created_at": "2026-11-23T01:00:00Z"}),
                json.dumps({
                    "step_index": 1, "type": "PLANNER_RESPONSE", "source": "MODEL",
                    "model": "gemini-flash-worker-agy", "created_at": "2026-11-23T01:00:02Z",
                    "input_tokens": 1000, "cache_read_tokens": 50000, "output_tokens": 2400,
                }),
                json.dumps({"step_index": 2, "type": "GENERIC", "source": "MODEL", "created_at": "2026-11-23T01:00:12Z"}),
            ]
            # Exceed the 256-step window so earlier PLANNER_RESPONSE steps get evicted from _steps.
            for idx in range(3, 265):
                agy_lines.append(json.dumps({"step_index": idx, "type": "GENERIC", "source": "SYSTEM", "created_at": "2026-11-23T01:01:00Z"}))
            agy_lines.extend([
                # Multi-tool PLANNER_RESPONSE: consecutive GENERIC/MODEL at :02Z, :05Z, :10Z -> must use :10Z (80.0 tok/s, not 400.0).
                json.dumps({
                    "step_index": 265, "type": "PLANNER_RESPONSE", "source": "MODEL",
                    "model": "gemini-pro-orchestrator", "created_at": "2026-11-23T01:02:00Z",
                    "input_tokens": 1500, "cache_read_tokens": 90000, "output_tokens": 800,
                }),
                json.dumps({"step_index": 266, "type": "GENERIC", "source": "MODEL", "created_at": "2026-11-23T01:02:02Z"}),
                json.dumps({"step_index": 267, "type": "GENERIC", "source": "MODEL", "created_at": "2026-11-23T01:02:05Z"}),
                json.dumps({"step_index": 268, "type": "GENERIC", "source": "MODEL", "created_at": "2026-11-23T01:02:10Z"}),
                # Second Orchestrator step: 600 tok / 10s = 60.0 tok/s -> avg = (800+600)/20 = 70.0, peak = 80.0.
                json.dumps({
                    "step_index": 269, "type": "PLANNER_RESPONSE", "source": "MODEL",
                    "model": "gemini-pro-orchestrator", "created_at": "2026-11-23T01:02:20Z",
                    "input_tokens": 2000, "cache_read_tokens": 98000, "output_tokens": 600,
                }),
                json.dumps({"step_index": 270, "type": "GENERIC", "source": "MODEL", "created_at": "2026-11-23T01:02:30Z"}),
            ])
            (logs_dir / "transcript_full.jsonl").write_text("\n".join(agy_lines) + "\n", encoding="utf-8")

            sessions_dir = root / "codex_sessions"
            codex_log = sessions_dir / "2026" / "11" / "23"
            codex_log.mkdir(parents=True)
            (codex_log / "rollout-codex-nat-001.jsonl").write_text(
                "\n".join([
                    json.dumps({"timestamp": "2026-11-23T01:00:00.000Z", "type": "turn_context", "payload": {"model": "gpt-6.2-sol", "effort": "medium"}}),
                    json.dumps({"timestamp": "2026-11-23T01:00:00.100Z", "type": "event_msg", "payload": {"type": "task_started"}}),
                    json.dumps({"timestamp": "2026-11-23T01:00:05.100Z", "type": "token_usage_record", "payload": {"usage": {"input_tokens": 50000, "cached_input_tokens": 40000, "output_tokens": 200, "total_tokens": 50200}}}),
                    json.dumps({"timestamp": "2026-11-23T01:00:05.200Z", "type": "event_msg", "payload": {"type": "task_complete"}}),
                    json.dumps({"timestamp": "2026-11-23T01:00:45.000Z", "type": "turn_context", "payload": {"model": "gpt-6.2-astra", "effort": "xhigh"}}),
                    json.dumps({"timestamp": "2026-11-23T01:00:45.100Z", "type": "event_msg", "payload": {"type": "task_started"}}),
                    json.dumps({"timestamp": "2026-11-23T01:00:55.100Z", "type": "token_usage_record", "payload": {"usage": {"input_tokens": 100000, "cached_input_tokens": 90000, "output_tokens": 500, "total_tokens": 100500}}}),
                    json.dumps({"timestamp": "2026-11-23T01:00:55.200Z", "type": "event_msg", "payload": {"type": "task_complete"}}),
                ]) + "\n",
                encoding="utf-8",
            )

            with closing(sqlite3.connect(db_path)) as db, db:
                db.executescript("""
                    CREATE TABLE projection_projects (project_id TEXT PRIMARY KEY, title TEXT);
                    INSERT INTO projection_projects VALUES ('p', 'Proj');
                    CREATE TABLE orchestration_v2_projection_threads (
                        thread_id TEXT PRIMARY KEY, project_id TEXT, title TEXT, default_provider TEXT,
                        active_provider_thread_id TEXT, updated_at TEXT, archived_at TEXT, deleted_at TEXT,
                        payload_json TEXT, provider_instance_id TEXT
                    );
                    CREATE TABLE orchestration_v2_projection_provider_threads (
                        provider_thread_id TEXT PRIMARY KEY, thread_id TEXT, driver TEXT, payload_json TEXT
                    );
                    CREATE TABLE orchestration_v2_projection_runs (
                        run_id TEXT PRIMARY KEY, thread_id TEXT, ordinal INTEGER, status TEXT,
                        requested_at TEXT, payload_json TEXT, provider_instance_id TEXT
                    );
                    CREATE TABLE orchestration_v2_projection_turn_items (
                        thread_id TEXT, run_id TEXT, provider_thread_id TEXT, turn_item_id TEXT,
                        ordinal INTEGER, type TEXT, status TEXT, updated_at TEXT, payload_json TEXT
                    );
                """)
                db.execute("INSERT INTO orchestration_v2_projection_threads VALUES (?,?,?,?,?,?,?,?,?,?)", (
                    "th-agy", "p", "AgyThread", "antigravity", "pt-agy", "2026-11-23T01:02:30Z", None, None,
                    json.dumps({"modelSelection": {"model": "gemini-pro-orchestrator", "options": [{"id": "thought_level", "value": "high"}]}}),
                    "antigravity",
                ))
                db.execute("INSERT INTO orchestration_v2_projection_provider_threads VALUES (?,?,?,?)", (
                    "pt-agy", "th-agy", "antigravity",
                    json.dumps({"nativeThreadRef": {"driver": "antigravity", "nativeId": "agy-native-1234"}, "contextUsage": {"usedTokens": 100600, "maxTokens": 1048576}}),
                ))
                db.execute("INSERT INTO orchestration_v2_projection_runs VALUES (?,?,?,?,?,?,?)", (
                    "run-agy", "th-agy", 1, "running", "2026-11-23T01:00:00Z",
                    json.dumps({"modelSelection": {"model": "gemini-pro-orchestrator"}}), "antigravity",
                ))
                now_iso = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() - 0.5))
                start_iso = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() - 2.5))
                db.execute("INSERT INTO orchestration_v2_projection_turn_items VALUES (?,?,?,?,?,?,?,?,?)", (
                    "th-agy", "run-agy", "pt-agy", "item-1", 1, "reasoning", "running", now_iso,
                    json.dumps({"text": "A" * 400, "startedAt": start_iso}),
                ))

                db.execute("INSERT INTO orchestration_v2_projection_threads VALUES (?,?,?,?,?,?,?,?,?,?)", (
                    "th-codex", "p", "CodexThread", "codex", "pt-codex", "2026-11-23T01:00:55Z", None, None,
                    json.dumps({"modelSelection": {"model": "gpt-6.2-astra", "options": [{"id": "reasoningEffort", "value": "xhigh"}]}}),
                    "codex",
                ))
                db.execute("INSERT INTO orchestration_v2_projection_provider_threads VALUES (?,?,?,?)", (
                    "pt-codex", "th-codex", "codex",
                    json.dumps({"nativeThreadRef": {"driver": "codex", "nativeId": "codex-nat-001"}}),
                ))
                db.execute("INSERT INTO orchestration_v2_projection_runs VALUES (?,?,?,?,?,?,?)", (
                    "run-codex", "th-codex", 1, "completed", "2026-11-23T01:00:45Z",
                    json.dumps({"modelSelection": {"model": "gpt-6.2-astra"}}), "codex",
                ))

            hub = T3TelemetryHub(
                state_db_path=db_path,
                caches_dir=caches_dir,
                codex_probe=CodexLogProbe(sessions_root=sessions_dir),
                agy_probe=AntigravityLogProbe(brain_dirs=[brain]),
                settings=SettingsManager(root / "runtime"),
                weekly_source=AntigravityWeekly(loader=lambda: {}),
            )

            self.assertEqual(hub._resolve_model_display("gemini-4-carbon-high"), "Gemini 4 Carbon")
            self.assertEqual(telemetry._split_model_effort_suffix("gemini-4-carbon-high"), ("gemini-4-carbon", "High"))

            compact_snap = hub.snapshot(win_title="Proj / AgyThread", details=False)["active"]
            self.assertEqual(compact_snap["speed_mode"], "last_step")
            self.assertEqual(compact_snap["tok_per_sec"], 60.0)

            full_agy = hub.snapshot(win_title="Proj / AgyThread", details=True)["active"]
            self.assertEqual(full_agy["model"], "Orchestrator (Carbon)")
            self.assertEqual(full_agy["effort"], "High")
            self.assertEqual(full_agy["cached_pct"], 98.0)
            self.assertEqual(full_agy["total_output_tokens"], 3800)
            self.assertEqual(full_agy["avg_tok_per_sec"], 70.0)
            self.assertGreaterEqual(full_agy["peak_tok_per_sec"], full_agy["tok_per_sec"])
            self.assertNotIn("throughput_tok_per_sec", full_agy)

            # Appending one more step after 256-eviction keeps total_output_tokens monotonic.
            with (logs_dir / "transcript_full.jsonl").open("a", encoding="utf-8") as fh:
                fh.write(json.dumps({
                    "step_index": 271, "type": "PLANNER_RESPONSE", "source": "MODEL",
                    "model": "gemini-pro-orchestrator", "created_at": "2026-11-23T01:02:40Z",
                    "input_tokens": 1000, "cache_read_tokens": 99000, "output_tokens": 500,
                }) + "\n")
                fh.write(json.dumps({"step_index": 272, "type": "GENERIC", "source": "MODEL", "created_at": "2026-11-23T01:02:50Z"}) + "\n")
            after_append = hub.snapshot(win_title="Proj / AgyThread", details=True)["active"]
            self.assertEqual(after_append["total_output_tokens"], 4300)
            with (logs_dir / "transcript_full.jsonl").open("a", encoding="utf-8") as fh:
                fh.write(json.dumps({
                    "step_index": 273, "type": "PLANNER_RESPONSE", "source": "MODEL",
                    "model": "gemini-flash-worker-agy", "created_at": "2026-11-23T01:02:55Z",
                }) + "\n")
            worker = hub.snapshot(win_title="Proj / AgyThread", details=False)["active"]
            self.assertEqual((worker["model"], worker["worker_model"], worker["effort"]),
                             ("Orchestrator (Carbon)", "gemini-flash-worker-agy", "High"))
            self.assertEqual(worker["model_tag"], "Flash")

            full_codex = hub.snapshot(win_title="Proj / CodexThread", details=True)["active"]
            self.assertEqual(full_codex["model"], "GPT-6.2-Astra")
            self.assertEqual(full_codex["effort"], "xHigh")
            self.assertEqual(full_codex["model_tag"], "xHigh")
            self.assertEqual(full_codex["cached_pct"], 90.0)
            self.assertEqual(full_codex["tok_per_sec"], 50.0)
            self.assertEqual(full_codex["peak_tok_per_sec"], 50.0)
            self.assertEqual(full_codex["avg_tok_per_sec"], 50.0)
            self.assertEqual(full_codex["tps_history"], [50.0])
            self.assertEqual(full_codex["total_output_tokens"], 700)
            self.assertNotIn("throughput_tok_per_sec", full_codex)

            # User switches thread model selector while idle -> clear stale speeds from old model.
            with closing(sqlite3.connect(db_path)) as db, db:
                db.execute(
                    "UPDATE orchestration_v2_projection_threads SET payload_json=? WHERE thread_id=?",
                    (json.dumps({"modelSelection": {"model": "gpt-6.2-sol"}}), "th-codex"),
                )
            switched = hub.snapshot(win_title="Proj / CodexThread", details=True)["active"]
            self.assertEqual(switched["model"], "GPT-6.2-Sol")
            self.assertIsNone(switched["effort"])
            self.assertIsNone(switched["tok_per_sec"])
            self.assertIsNone(switched["peak_tok_per_sec"])
            self.assertIsNone(switched["avg_tok_per_sec"])
            self.assertEqual(switched["tps_history"], [])
            self.assertEqual(switched["speed_mode"], "waiting")

            with closing(sqlite3.connect(db_path)) as db, db:
                db.execute("UPDATE orchestration_v2_projection_runs SET payload_json=? WHERE run_id='run-codex'",
                           (json.dumps({"executedModel": "gpt-6.2-astra-xhigh"}),))
            previous_run = hub.snapshot(win_title="Proj / CodexThread", details=False)["active"]
            self.assertIsNone(previous_run["effort"])

            with closing(sqlite3.connect(db_path)) as db, db:
                db.execute("INSERT INTO orchestration_v2_projection_runs VALUES (?,?,?,?,?,?,?)", (
                    "next-codex", "th-codex", 2, "running", "2026-11-23T01:03:00Z",
                    json.dumps({"startedAt": "2026-11-23T01:03:00Z", "executedModel": "gpt-6.2-sol",
                                "modelSelection": {"model": "gpt-6.2-sol"}}), "codex",
                ))
            path = codex_log / "rollout-codex-nat-001.jsonl"
            for timestamp, tier, expected in (
                ("2026-11-23T01:02:00Z", "xhigh", None),
                ("2026-11-23T01:03:01Z", "MAX", "Max"),
                ("2026-11-23T01:03:02Z", None, None),
            ):
                with self.subTest(timestamp=timestamp), path.open("a", encoding="utf-8") as log:
                    payload = {"model": "gpt-6.2-sol"}
                    if tier:
                        payload["effort"] = tier
                    log.write(json.dumps({"timestamp": timestamp, "type": "turn_context", "payload": payload}) + "\n")
                    log.flush()
                    current = hub.snapshot(win_title="Proj / CodexThread", details=False)["active"]
                    self.assertEqual(current["effort"], expected)


if __name__ == "__main__":
    unittest.main()
