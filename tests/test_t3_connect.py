import base64
import json
import os
import tempfile
import threading
import time
import unittest
import urllib.parse
from pathlib import Path
from unittest.mock import MagicMock, patch

import server
import t3_connect as remote


LOCAL = "00000000-0000-4000-8000-000000000001"
PEER = "00000000-0000-4000-8000-000000000002"
ORIGIN = "https://test.example"
CAPTION = "Project / Current thread"


def projection(thread="thread-b", *, item_type="assistant_message", running=True):
    return {"projection": {
        "thread": {"id": thread, "title": "private title", "activeProviderThreadId": "pt", "worktreePath": "C:/private"},
        "runs": [{"id": "run", "threadId": thread, "ordinal": 1, "executedModel": "gpt-6.2-sol",
                  "status": "running" if running else "completed"}],
        "providerThreads": [{"id": "pt", "driver": "codex", "contextUsage": {"usedTokens": 8, "maxTokens": 100}}],
        "providerTurns": [{"id": "good", "providerThreadId": "pt", "ordinal": 1, "status": "completed",
                           "model": "gpt-6.2-sol", "startedAt": "2026-11-26T12:00:00Z",
                           "completedAt": "2026-11-26T12:00:03Z", "turnTokenUsage": {"outputTokens": 30},
                           "tokenUsage": {"usedTokens": 21, "updatedAt": "2026-11-26T12:00:03Z"}}],
        "messages": [{"text": "private message"}],
        "visibleTurnItems": [{"item": {"threadId": thread, "runId": "run", "providerThreadId": "pt", "ordinal": 1,
                                       "status": "running", "type": item_type, "streaming": True, "text": "private stream"}}],
    }}


class ProjectionTests(unittest.TestCase):
    def test_requested_model_is_identified_without_attributing_unreported_rate(self):
        data = projection()
        row = data["projection"]["runs"][0]
        del row["executedModel"]
        row["modelSelection"] = {"model": "gpt-6.2-astra"}
        metrics = remote.projection_metrics(data, PEER, "thread-b")
        self.assertEqual((metrics["model"], metrics["model_id"]), ("GPT-6.2-Astra", "gpt-6.2-astra"))
        self.assertTrue(metrics["model_is_selection"])
        self.assertIsNone(metrics["tok_per_sec"])

    def test_reads_numbers_and_compact_activity_without_exporting_source_text(self):
        metrics = remote.projection_metrics(projection(), PEER, "thread-b")
        self.assertEqual((metrics["activity_state"], metrics["used_tokens"], metrics["max_tokens"],
                          metrics["used_pct"], metrics["tok_per_sec"]), ("streaming", 21, 100, 21.0, 10.0))
        self.assertEqual(metrics["thread_id"], f"{PEER}:thread-b")
        self.assertNotIn("private", json.dumps(metrics))
        self.assertNotIn("stream_window", metrics)

    def test_effort_uses_the_applicable_selection_and_exports_only_its_label(self):
        data = projection()
        rows = data["projection"]
        run, = rows["runs"]
        run["modelSelection"] = {"model": "gpt-6.2-sol", "options": [
            {"id": "reasoningEffort", "value": " XHIGH "},
            {"id": "unrelated", "value": "private option"},
        ]}
        rows["thread"]["modelSelection"] = {"model": "gpt-6.2-sol", "options": [
            {"id": "reasoningEffort", "value": "max"},
        ]}
        data["authorization"] = "private credential"

        def effort():
            metrics = remote.projection_metrics(data, PEER, "thread-b")
            self.assertNotIn("private", json.dumps(metrics))
            self.assertNotIn("options", metrics)
            return metrics["effort"]

        self.assertEqual(effort(), "xHigh")
        run["modelSelection"]["options"].pop(0)
        self.assertEqual(effort(), "Max")
        run["modelSelection"] = {"model": "gpt-6.2-astra-max", "options": [
            {"id": "reasoningEffort", "value": "high"},
        ]}
        rows["thread"]["modelSelection"]["model"] = "gpt-6.2-astra"
        self.assertIsNone(effort())
        rows["thread"].pop("modelSelection")
        run["executedModel"] = "gpt-6.2-sol-xhigh"
        self.assertEqual(effort(), "xHigh")
        run["providerThreadId"] = "previous-provider-thread"
        self.assertIsNone(effort())

    def test_effort_uses_current_idle_selection_and_never_reuses_an_older_run(self):
        data = projection(running=False)
        rows = data["projection"]
        run, = rows["runs"]
        run["modelSelection"] = {"model": "gpt-6.2-sol", "options": [
            {"id": "reasoningEffort", "value": "max"},
        ]}
        rows["thread"]["modelSelection"] = {"model": "gpt-6.2-sol", "options": [
            {"id": "reasoning_effort", "value": "medium"},
        ]}
        current = remote.projection_metrics(data, PEER, "thread-b")
        self.assertEqual((current["effort"], current["tok_per_sec"]), ("Med", 10.0))
        rows["thread"]["modelSelection"] = {"model": "gpt-6.2-astra"}
        self.assertIsNone(remote.projection_metrics(data, PEER, "thread-b")["effort"])
        rows["thread"]["modelSelection"]["options"] = [{"id": "reasoningEffort", "value": "max"}]
        switched = remote.projection_metrics(data, PEER, "thread-b")
        self.assertEqual((switched["model"], switched["model_id"], switched["effort"]),
                         ("GPT-6.2-Astra", "gpt-6.2-astra", "Max"))
        self.assertTrue(switched["model_is_selection"])
        self.assertIsNone(switched["tok_per_sec"])
        self.assertIsNone(switched["peak_tok_per_sec"])
        self.assertIsNone(switched["avg_tok_per_sec"])
        self.assertEqual(switched["tps_history"], [])

        rows["thread"]["modelSelection"] = {"model": "gpt-6.2-sol"}
        rows["runs"].append({"id": "next", "threadId": "thread-b", "ordinal": 2, "status": "completed"})
        turn, = rows["providerTurns"]
        turn.update(model="gpt-6.2-sol-xhigh", runAttemptId="previous-attempt")
        rows["attempts"] = [{"id": "previous-attempt", "runId": "run"}]
        self.assertIsNone(remote.projection_metrics(data, PEER, "thread-b")["effort"])
        rows["attempts"][0]["runId"] = "next"
        self.assertEqual(remote.projection_metrics(data, PEER, "thread-b")["effort"], "xHigh")

    def test_reasoning_working_idle_and_unknown_fields(self):
        for kind, running, expected in (("reasoning", True, "reasoning"), ("tool_call", True, "working"),
                                        ("assistant_message", False, "idle")):
            data = projection(item_type=kind, running=running)
            data["projection"]["providerTurns"] = []
            data["projection"]["providerThreads"] = []
            del data["projection"]["runs"][0]["executedModel"]
            metrics = remote.projection_metrics(data, PEER, "thread-b")
            self.assertEqual(metrics["activity_state"], expected)
            self.assertIsNone(metrics["model"])
            self.assertIsNone(metrics["max_tokens"])
            self.assertIsNone(metrics["tok_per_sec"])

    def test_rejects_a_projection_for_another_thread(self):
        with self.assertRaises(remote.ConnectError):
            remote.projection_metrics(projection(), PEER, "thread-c")


class ClientTests(unittest.TestCase):
    def setUp(self):
        self.config = remote.ConnectConfig(ORIGIN, PEER, "auto")

    def test_catalog_matches_project_and_only_bounded_endpoint_is_read(self):
        client = remote.ConnectClient(self.config, "test-token")
        shell = {"projects": [{"id": "project", "title": "Project"}], "threads": [
            {"id": "import:codex:example", "projectId": "project", "title": "Current thread"},
            {"id": "duplicate", "projectId": "project", "title": "Current thread", "archivedAt": "2026-11-26"}]}
        with patch.object(client, "_request", side_effect=[{"environmentId": PEER},
                          {"authenticated": True, "scopes": [remote.READ_SCOPE]}, shell,
                          projection("import:codex:example")]) as request:
            self.assertEqual(client.matching_threads(CAPTION), {"import:codex:example"})
            client.metrics("import:codex:example")
        calls = request.call_args_list
        self.assertEqual(calls[0].args, ("/.well-known/t3/environment", {}))
        self.assertEqual(calls[1].args[1], {"Authorization": "Bearer test-token"})
        self.assertEqual(calls[3].args[0], "/api/orchestration/threads/import%3Acodex%3Aexample/bounded?deferWork=1&compactTurnItems=1")

    def test_identity_scope_and_redirect_are_restricted(self):
        client = remote.ConnectClient(self.config, "test-token")
        with patch.object(client, "_request", return_value={"environmentId": LOCAL}) as wrong:
            with self.assertRaises(remote.ConnectError):
                client.verify()
            wrong.assert_called_once_with("/.well-known/t3/environment", {})
        with patch.object(client, "_request", side_effect=[{"environmentId": PEER},
                          {"authenticated": True, "scopes": [remote.READ_SCOPE, "orchestration:operate"]}]):
            with self.assertRaises(remote.ConnectError):
                client.verify()
        for invalid in ("http://test.example", "https://test.example/mcp", "https://user@test.example"):
            with self.assertRaises(remote.ConnectError):
                remote._origin(invalid)
        self.assertIsNone(remote._NoRedirect().redirect_request(None, None, 302, "", {}, "https://other.example"))

    def test_pairing_uses_signed_proofs_and_renews_without_asking_for_scope_again(self):
        try:
            ec, hashes, _, utils = remote._cryptography()
        except remote.ConnectError:
            self.skipTest("cryptography is required for T3 device pairing")
        key = ec.generate_private_key(ec.SECP256R1())
        client = remote.ConnectClient(self.config, key=key)
        reply = {"token_type": "DPoP", "access_token": "test-access", "expires_in": 3600, "scope": remote.READ_SCOPE}
        with patch.object(client, "_request", side_effect=[{"environmentId": PEER}, reply,
                          {"environmentId": PEER}, dict(reply, access_token="renewed-access"),
                          {"authenticated": True, "scopes": [remote.READ_SCOPE]}]) as request:
            client.exchange("test-code", pairing=True)
            client._expires_at = 0
            client.verify()
        _, pairing_args, _, renewal_args, session_args = [c.args for c in request.call_args_list]
        pairing = urllib.parse.parse_qs(pairing_args[2].decode("ascii"))
        renewal = urllib.parse.parse_qs(renewal_args[2].decode("ascii"))
        self.assertEqual(pairing["scope"], [remote.READ_SCOPE])
        self.assertEqual(pairing["subject_token_type"], [remote._BOOTSTRAP])
        self.assertNotIn("scope", renewal)
        self.assertEqual(renewal["subject_token_type"], [remote._ACCESS_TOKEN])
        self.assertEqual(session_args[1]["Authorization"], "DPoP renewed-access")
        first, second, last = session_args[1]["DPoP"].split(".")
        decode = lambda part: base64.urlsafe_b64decode(part + "=" * (-len(part) % 4))
        claim = json.loads(decode(second))
        self.assertEqual(claim["htu"], ORIGIN + "/api/auth/session")
        self.assertEqual(claim["htm"], "GET")
        self.assertIn("ath", claim)
        raw = decode(last)
        digest = utils.encode_dss_signature(int.from_bytes(raw[:32], "big"), int.from_bytes(raw[32:], "big"))
        key.public_key().verify(digest, f"{first}.{second}".encode("ascii"), ec.ECDSA(hashes.SHA256()))

    @unittest.skipUnless(os.name == "nt", "Windows DPAPI")
    def test_import_is_encrypted_and_bound_to_expected_origin(self):
        with tempfile.TemporaryDirectory() as temp, patch.object(remote.ConnectClient, "verify"):
            path = Path(temp) / "t3-connect.json"
            remote.connect(path, self.config, "synthetic-token-value")
            data = json.loads(path.read_text("utf-8"))
            self.assertNotIn("synthetic-token-value", json.dumps(data))
            self.assertEqual(remote.ConnectClient.from_sealed(self.config, data["authorization"])._token,
                             "synthetic-token-value")
            other = remote.ConnectConfig("https://other.example", PEER, "auto")
            with self.assertRaises(remote.ConnectError):
                remote.ConnectClient.from_sealed(other, data["authorization"])
            remote.set_source(path, "local")
            self.assertEqual(json.loads(path.read_text("utf-8"))["authorization"], data["authorization"])


class PollerTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        root = Path(self.temp.name)
        self.hub = MagicMock(state_db_path=root / "statev2.sqlite")
        (root / "environment-id").write_text(LOCAL, "utf-8")
        self.poller = remote.ConnectPoller(root / "t3-connect.json", self.hub, threading.Event(), start=False)
        self.poller._enabled = True
        self.client = self.poller._client = MagicMock(config=remote.ConnectConfig(ORIGIN, PEER, "auto"))
        self.client.metrics.side_effect = lambda thread: {"thread_id": f"{PEER}:{thread}"}
        self.hub.caption_threads.return_value = set()
        self.client.matching_threads.return_value = {"thread-b"}

    def test_same_caption_is_ambiguous_and_exact_identity_has_precedence(self):
        self.hub.caption_threads.return_value = {"thread-a"}
        selection = remote.Selection(CAPTION)
        self.assertEqual(self.poller.view(selection).state, "pending")
        self.poller._cycle()
        self.assertEqual(self.poller.view(selection).state, "ambiguous")
        self.client.metrics.assert_not_called()
        exact = remote.Selection(CAPTION, PEER, "thread-b")
        self.poller.view(exact)
        self.poller._cycle()
        self.assertEqual(self.poller.view(exact).active, {"thread_id": f"{PEER}:thread-b"})
        self.assertEqual(self.poller.view(remote.Selection(CAPTION, LOCAL, "thread-a")).local_thread, "thread-a")

    def test_slow_reply_after_selection_change_is_discarded(self):
        first, second = remote.Selection(CAPTION), remote.Selection("Project / Next")
        self.poller.view(first)

        def old_response(_):
            self.poller.view(second)
            return {"thread_id": "obsolete"}

        self.client.metrics.side_effect = old_response
        self.poller._cycle()
        self.assertEqual(self.poller.view(second), remote.ConnectView("pending"))
        self.client.metrics.side_effect = None
        self.client.metrics.return_value = {"thread_id": "new"}
        self.poller._cycle()
        self.assertEqual(self.poller.view(second).active, {"thread_id": "new"})

    def test_expired_or_failed_snapshot_has_no_remote_or_local_metrics(self):
        selection = remote.Selection(CAPTION)
        self.poller.view(selection)
        self.poller._cycle()
        self.hub.snapshot.return_value = {"weekly": None, "quotas": [], "active": None}
        self.poller._view_at = time.monotonic() - remote.VIEW_TTL - 1
        self.assertEqual(self.poller.view(selection), remote.ConnectView("offline"))
        self.client.matching_threads.side_effect = remote.ConnectError("offline")
        self.poller._cycle()
        snapshot = server._snapshot_for_selection(self.hub, self.poller, CAPTION, True, None, None)
        self.hub.snapshot.assert_called_once_with(win_title="", details=False)
        self.assertEqual(snapshot, {"weekly": None, "quotas": [], "active": None, "connect_state": "offline"})

    def test_offline_peer_keeps_identified_local_data_and_preserves_known_collisions(self):
        self.hub.caption_threads.return_value = {"local-thread"}
        self.client.matching_threads.side_effect = remote.ConnectError("offline")
        self.client.cached_matches.return_value = set()
        selection = remote.Selection(CAPTION)
        self.poller.view(selection)
        self.poller._cycle()
        self.assertEqual(self.poller.view(selection), remote.ConnectView("local_peer_offline", local_thread="local-thread"))
        self.client.cached_matches.return_value = {"remote-thread"}
        self.poller._cycle()
        self.assertEqual(self.poller.view(selection), remote.ConnectView("ambiguous"))


if __name__ == "__main__":
    unittest.main()
