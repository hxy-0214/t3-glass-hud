import tempfile
import unittest
from contextlib import nullcontext
from pathlib import Path
from unittest.mock import patch

import server
import t3_lifecycle as lifecycle


class BindingTests(unittest.TestCase):
    def test_binding_upgrades_an_existing_manual_host_without_claiming_ownership(self):
        state = lifecycle.BindingSession({(10, 100)}, handled=True)
        with (patch.object(server, "_read_server_info", return_value={}),
              patch.object(server, "_service_health", return_value={"version": "1.11.0", "pid": 40}),
              patch.object(lifecycle, "host_instances", return_value=[(30, 300)]),
              patch.object(server, "_start_or_upgrade") as upgrade):
            server._upgrade_bound_install(state)
            upgrade.assert_called_once_with(False, None)
            self.assertIsNone(state.host)
            self.assertIsNone(state.service)

    def test_fast_restart_and_reused_pid_start_a_new_period(self):
        state = lifecycle.BindingSession({(10, 100), (20, 200)}, handled=True)
        state.observe({(20, 200), (10, 101)})
        self.assertTrue(state.handled)
        state.observe({(10, 102)})
        self.assertFalse(state.handled)

    def test_session_file_survives_watcher_restart(self):
        state = lifecycle.BindingSession({(10, 100)}, True, (30, 300), (40, 400))
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "session.json"
            state.write(path)
            self.assertEqual(lifecycle.BindingSession.read(path), state)

    def test_visible_desktop_processes_are_admitted_and_tray_processes_are_retained(self):
        old = {(10, 100), (40, 400), (50, 500)}
        refs = {10: (10, 100), 20: (20, 200), 30: (30, 300), 50: (50, 501)}
        with (patch.object(lifecycle, "_visible_windows", return_value=[(1, 20), (2, 99)]),
              patch.object(lifecycle, "desktop_session", return_value=1),
              patch.object(lifecycle, "process_identity", side_effect=lambda pid, **_: refs.get(pid)) as identity):
            self.assertEqual(lifecycle.t3_instances(old), {(10, 100), (20, 200)})
            identity.assert_any_call(20, executable=lifecycle.T3_IMAGES)

    def test_tray_close_suppresses_the_whole_period_and_a_real_restart_rearms(self):
        state = lifecycle.BindingSession()
        samples = [{(10, 100)}, {(10, 100), (20, 200)}, {(20, 200)}, {(20, 201)}]
        with (patch.object(lifecycle, "t3_instances", side_effect=samples),
              patch.object(server, "_is_host_running", return_value=False),
              patch.object(server, "_start_or_upgrade", return_value={"host_running": True}) as start):
            for _ in range(3):
                server._binding_tick(state)
            start.assert_called_once_with(False, state)
            server._binding_tick(state)
            self.assertEqual(start.call_count, 2)

    def test_an_existing_standalone_hud_is_not_adopted(self):
        state = lifecycle.BindingSession()
        with (patch.object(lifecycle, "t3_instances", side_effect=[{(10, 100)}, set()]),
              patch.object(server, "_is_host_running", return_value=True),
              patch.object(server, "_start_or_upgrade") as start,
              patch.object(lifecycle, "close_host") as close,
              patch.object(server, "_request_shutdown") as stop):
            server._binding_tick(state)
            self.assertTrue(state.handled)
            server._binding_tick(state)
            self.assertEqual(state, lifecycle.BindingSession())
            start.assert_not_called()
            close.assert_not_called()
            stop.assert_not_called()

    def test_retirement_closes_the_owned_host_and_service(self):
        host, service = (30, 300), (40, 400)
        state = lifecycle.BindingSession({(10, 100)}, True, host, service)
        info = {"pid": 40}
        with (patch.object(lifecycle, "t3_instances", return_value=set()),
              patch.object(lifecycle, "host_instances", return_value=[host]),
              patch.object(lifecycle, "close_host", return_value=True) as close,
              patch.object(server, "_is_host_running", return_value=False),
              patch.object(server, "_read_server_info", return_value=info),
              patch.object(lifecycle, "process_identity", side_effect=[service, None]),
              patch.object(server, "_request_shutdown", return_value=True) as stop):
            server._binding_tick(state)
            close.assert_called_once_with(server.HOST_EXE, host)
            stop.assert_called_once_with(info)
            self.assertEqual(state, lifecycle.BindingSession())

    def test_retirement_leaves_replacement_processes_alive(self):
        state = lifecycle.BindingSession(host=(30, 300), service=(40, 400))
        with (patch.object(lifecycle, "host_instances", return_value=[(30, 301)]),
              patch.object(lifecycle, "close_host") as close,
              patch.object(server, "_is_host_running", return_value=False),
              patch.object(server, "_read_server_info", return_value={"pid": 40}),
              patch.object(lifecycle, "process_identity", return_value=(40, 401)),
              patch.object(server, "_request_shutdown") as stop):
            server._retire_bound_hud(state)
            close.assert_not_called()
            stop.assert_not_called()
            self.assertEqual(state, lifecycle.BindingSession())

    def test_explicit_start_promotes_an_auto_hud_to_standalone(self):
        t3 = {(10, 100)}
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "session.json"
            lifecycle.BindingSession(t3, True, (30, 300), (40, 400)).write(path)
            with (patch.object(server, "_runtime_lock", return_value=nullcontext()),
                  patch.object(server, "_binding_session_path", return_value=path),
                  patch.object(lifecycle, "registered_command", return_value="watch-t3"),
                  patch.object(lifecycle, "t3_instances", return_value=t3),
                  patch.object(lifecycle, "install") as install,
                  patch.object(server, "_start_or_upgrade", return_value={"host_running": True})):
                server.start_all()
                self.assertEqual(lifecycle.BindingSession.read(path), lifecycle.BindingSession(t3, True))
                install.assert_called_once_with(server.APP_DIR, server.RUNTIME_ROOT, launch=False)

    def test_explicit_stop_registers_suppression_before_watcher_runs(self):
        t3 = {(10, 100)}
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "session.json"
            with (patch.object(server, "_runtime_lock", return_value=nullcontext()),
                  patch.object(server, "_binding_session_path", return_value=path),
                  patch.object(lifecycle, "registered_command", return_value="watch-t3"),
                  patch.object(lifecycle, "t3_instances", return_value=t3),
                  patch.object(server, "_stop_current", return_value={"host_stopped": True})):
                self.assertTrue(server.stop_all()["host_stopped"])
                self.assertEqual(lifecycle.BindingSession.read(path), lifecycle.BindingSession(t3, True))


if __name__ == "__main__":
    unittest.main()
