"""Local HTTP telemetry server, WebView2 host builder, and lifecycle CLI for T3 Glass HUD."""

from __future__ import annotations

import argparse
import errno
from contextlib import contextmanager
import csv
import ctypes
import ctypes.wintypes
import io
import hashlib
import tempfile
import json
import os
import secrets
import shutil
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import zipfile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

from telemetry import RUNTIME_ROOT, SettingsManager, T3TelemetryHub

HUD_VERSION = "1.10.0"
APP_DIR = Path(__file__).resolve().parent
WEB_DIR = APP_DIR / "web"
HOST_CS = APP_DIR / "host" / "T3GlassHud.cs"
BIN_DIR = RUNTIME_ROOT / "bin"
HOST_EXE = BIN_DIR / "T3GlassHud.exe"
SERVER_INFO_FILE = RUNTIME_ROOT / "server.json"
CSC_PATH = Path(os.environ.get("WINDIR", r"C:\Windows")) / "Microsoft.NET/Framework64/v4.0.30319/csc.exe"

HOST_BUNDLE = APP_DIR / "host/T3GlassHud-win-x64.zip"
HOST_BUNDLE_SHA256 = "de3b815651735750561ea57ee85553a08c86ad195c6e733720165284258dccc5"

NUGET_WEBVIEW2_INDEX = "https://api.nuget.org/v3-flatcontainer/microsoft.web.webview2/index.json"
NUGET_WEBVIEW2_NUPKG = "https://api.nuget.org/v3-flatcontainer/microsoft.web.webview2/{ver}/microsoft.web.webview2.{ver}.nupkg"
REQUIRED_WEBVIEW2_FILES = (
    "Microsoft.Web.WebView2.Core.dll",
    "Microsoft.Web.WebView2.WinForms.dll",
    "WebView2Loader.dll",
)


def _read_server_info(path: Path | None = None) -> dict[str, Any]:
    try:
        data = json.loads((path or SERVER_INFO_FILE).read_text("utf-8"))
        return data if isinstance(data, dict) else {}
    except (OSError, ValueError):
        return {}


def _write_server_info(info: dict[str, Any]) -> None:
    RUNTIME_ROOT.mkdir(parents=True, exist_ok=True)
    tmp = SERVER_INFO_FILE.with_suffix(".tmp")
    tmp.write_text(json.dumps(info, ensure_ascii=False, indent=2), encoding="utf-8")
    os.replace(tmp, SERVER_INFO_FILE)


def _http_json(
    url: str,
    *,
    method: str = "GET",
    headers: dict[str, str] | None = None,
    body: dict[str, Any] | None = None,
    timeout: float = 2.0,
) -> dict[str, Any]:
    data = json.dumps(body, ensure_ascii=False).encode("utf-8") if body is not None else None
    req_headers = dict(headers or {})
    if data is not None:
        req_headers.setdefault("Content-Type", "application/json; charset=utf-8")
    req = urllib.request.Request(url, data=data, headers=req_headers, method=method)
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    with opener.open(req, timeout=timeout) as resp:
        return json.loads(resp.read().decode("utf-8"))


def _probe_health(port: int) -> dict[str, Any] | None:
    try:
        data = _http_json(f"http://127.0.0.1:{port}/healthz", timeout=1.2)
        if not isinstance(data, dict) or not data.get("ok"):
            return None
        if data.get("app") == "t3-glass-hud":
            return data
        if data.get("version") == "1.0.0" and data.get("pid") == _read_server_info().get("pid"):
            return data
        return None
    except (OSError, ValueError, urllib.error.URLError):
        return None


def _service_health(info: dict[str, Any]) -> dict[str, Any] | None:
    port, token, pid = info.get("port"), info.get("token"), info.get("pid")
    if not isinstance(port, int) or not 0 < port < 65536 or not token or not pid:
        return None
    health = _probe_health(port)
    if not health or health.get("pid") != pid:
        return None
    if health.get("version") == HUD_VERSION:
        try:
            result = _http_json(f"http://127.0.0.1:{port}/api/instance", headers={"X-Hud-Token": token}, timeout=1)
        except (OSError, ValueError):
            return None
        if result.get("pid") != pid:
            return None
    return health


def _ensure_webview2_assemblies() -> None:
    BIN_DIR.mkdir(parents=True, exist_ok=True)
    if all((BIN_DIR / name).is_file() for name in REQUIRED_WEBVIEW2_FILES):
        return

    req = urllib.request.Request(
        NUGET_WEBVIEW2_INDEX,
        headers={"User-Agent": "T3GlassHud-Builder/1.0"},
    )
    with urllib.request.urlopen(req, timeout=15) as resp:
        versions = json.loads(resp.read().decode("utf-8")).get("versions", [])

    stable = [v for v in versions if isinstance(v, str) and "-" not in v]
    if not stable:
        raise RuntimeError("No stable Microsoft.Web.WebView2 NuGet version found.")
    latest_ver = stable[-1]
    nupkg_url = NUGET_WEBVIEW2_NUPKG.format(ver=latest_ver)

    pkg_req = urllib.request.Request(nupkg_url, headers={"User-Agent": "T3GlassHud-Builder/1.0"})
    with urllib.request.urlopen(pkg_req, timeout=45) as resp:
        raw_zip = resp.read()

    with zipfile.ZipFile(io.BytesIO(raw_zip)) as zf:
        names = set(zf.namelist())
        core_entry = next(
            (n for n in ("lib/net462/Microsoft.Web.WebView2.Core.dll", "lib/net45/Microsoft.Web.WebView2.Core.dll") if n in names),
            None,
        )
        winforms_entry = next(
            (n for n in ("lib/net462/Microsoft.Web.WebView2.WinForms.dll", "lib/net45/Microsoft.Web.WebView2.WinForms.dll") if n in names),
            None,
        )
        loader_entry = "runtimes/win-x64/native/WebView2Loader.dll" if "runtimes/win-x64/native/WebView2Loader.dll" in names else None
        if not (core_entry and winforms_entry and loader_entry):
            raise RuntimeError(f"Unexpected WebView2 NuGet layout in {latest_ver}")

        mapping = {
            core_entry: BIN_DIR / "Microsoft.Web.WebView2.Core.dll",
            winforms_entry: BIN_DIR / "Microsoft.Web.WebView2.WinForms.dll",
            loader_entry: BIN_DIR / "WebView2Loader.dll",
        }
        for src_name, dst_path in mapping.items():
            tmp = dst_path.with_suffix(".tmp")
            tmp.write_bytes(zf.read(src_name))
            os.replace(tmp, dst_path)


def bundled_host(*, replace_running: bool = False) -> Path | None:
    if not HOST_BUNDLE.is_file():
        return None
    data = HOST_BUNDLE.read_bytes()
    if hashlib.sha256(data).hexdigest() != HOST_BUNDLE_SHA256:
        raise RuntimeError("挂件启动包尚未同步完整。请等云盘完成同步后重试。")
    with zipfile.ZipFile(io.BytesIO(data)) as package:
        manifest = json.loads(package.read("manifest.json"))
        source = HOST_CS.read_bytes().replace(b"\r\n", b"\n")
        if manifest["source_sha256"] != hashlib.sha256(source).hexdigest():
            return None
        target = BIN_DIR
        target.mkdir(parents=True, exist_ok=True)
        updates = {}
        loaded_files_changed = False
        for name in (*REQUIRED_WEBVIEW2_FILES, "LICENSE.txt", "NOTICE.txt", HOST_EXE.name):
            dest = target / name
            content = package.read(name)
            if dest.is_file():
                if dest.read_bytes() == content:
                    continue
                loaded_files_changed |= dest.suffix in (".dll", ".exe")
            updates[dest] = content
        if replace_running and loaded_files_changed:
            _stop_host_process()
        with tempfile.TemporaryDirectory(dir=target) as staging:
            for dest, content in updates.items():
                pending = Path(staging, dest.name)
                pending.write_bytes(content)
                try:
                    os.replace(pending, dest)
                except PermissionError:
                    if not dest.is_file() or dest.read_bytes() != content:
                        raise
    return HOST_EXE


def build_host(*, force: bool = False, replace_running: bool = False) -> Path:
    """Use the matching Windows build, or compile the current developer source."""
    if not HOST_CS.is_file():
        raise FileNotFoundError(f"Missing host source file: {HOST_CS}")
    if not force:
        installed = bundled_host(replace_running=replace_running)
        if installed is not None:
            return installed
    if not CSC_PATH.is_file():
        raise FileNotFoundError(f".NET Framework csc.exe not found at: {CSC_PATH}")

    _ensure_webview2_assemblies()
    needs_build = force or not HOST_EXE.is_file()
    if not needs_build:
        needs_build = HOST_CS.stat().st_mtime_ns > HOST_EXE.stat().st_mtime_ns
    if not needs_build:
        return HOST_EXE

    out_tmp = BIN_DIR / "T3GlassHud.exe.new"
    out_tmp.unlink(missing_ok=True)
    framework = CSC_PATH.parent
    windows = Path(os.environ.get("WINDIR", r"C:\Windows"))
    winmd = windows / "System32/WinMetadata"
    gac = windows / "Microsoft.NET/assembly/GAC_MSIL/System.Runtime"
    facade = next(gac.glob("*/System.Runtime.dll"))
    cmd = [
        str(CSC_PATH),
        "/nologo",
        "/target:winexe",
        "/platform:x64",
        "/optimize+",
        "/utf8output",
        f"/out:{out_tmp}",
        "/r:System.dll",
        "/r:System.Core.dll",
        "/r:System.Drawing.dll",
        "/r:System.Windows.Forms.dll",
        "/r:System.Web.Extensions.dll",
        "/r:System.Numerics.dll",
        *(f"/r:{framework / name}" for name in ("System.Numerics.Vectors.dll", "System.Runtime.WindowsRuntime.dll",
                                                "System.Runtime.InteropServices.WindowsRuntime.dll")),
        f"/r:{facade}",
        *(f"/r:{winmd / name}" for name in ("Windows.UI.winmd", "Windows.Foundation.winmd",
                                            "Windows.Graphics.winmd", "Windows.System.winmd")),
        f"/r:{BIN_DIR / 'Microsoft.Web.WebView2.Core.dll'}",
        f"/r:{BIN_DIR / 'Microsoft.Web.WebView2.WinForms.dll'}",
        str(HOST_CS),
    ]
    proc = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", errors="replace", check=False)
    if proc.returncode != 0 or not out_tmp.is_file():
        out_tmp.unlink(missing_ok=True)
        raise RuntimeError(f"csc.exe failed ({proc.returncode}):\n{proc.stdout}\n{proc.stderr}")

    try:
        os.replace(out_tmp, HOST_EXE)
    except PermissionError:
        _stop_host_process()
        time.sleep(0.35)
        os.replace(out_tmp, HOST_EXE)
    return HOST_EXE


def _host_pids(exe: Path | None = None) -> list[int]:
    if os.name != "nt":
        return []
    exe = exe or HOST_EXE
    proc = subprocess.run(
        ["tasklist", "/FI", f"IMAGENAME eq {exe.name}", "/FO", "CSV", "/NH"],
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=False,
    )
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    win = ctypes.wintypes
    kernel.OpenProcess.argtypes = (win.DWORD, win.BOOL, win.DWORD)
    kernel.OpenProcess.restype = win.HANDLE
    kernel.QueryFullProcessImageNameW.argtypes = (win.HANDLE, win.DWORD, win.LPWSTR, ctypes.POINTER(win.DWORD))
    kernel.QueryFullProcessImageNameW.restype = win.BOOL
    kernel.CloseHandle.argtypes = (win.HANDLE,)
    target = os.path.normcase(exe.resolve())
    matches = []
    for row in csv.reader(proc.stdout.splitlines()):
        if len(row) < 2 or row[0].casefold() != exe.name.casefold() or not row[1].isdigit():
            continue
        pid = int(row[1])
        handle = kernel.OpenProcess(0x1000, False, pid)  # PROCESS_QUERY_LIMITED_INFORMATION
        if handle:
            try:
                path = ctypes.create_unicode_buffer(32768)
                size = win.DWORD(len(path))
                if kernel.QueryFullProcessImageNameW(handle, 0, path, ctypes.byref(size)):
                    if os.path.normcase(path.value) == target:
                        matches.append(pid)
            finally:
                kernel.CloseHandle(handle)
    return matches


def _is_host_running() -> bool:
    return bool(_host_pids())


def _stop_host_process(exe: Path | None = None) -> bool:
    pids = _host_pids(exe)
    if not pids:
        return False
    result = subprocess.run(
        ["taskkill", "/F", *(arg for pid in pids for arg in ("/PID", str(pid)))],
        capture_output=True,
        check=False,
    )
    if result.returncode and _host_pids(exe):
        raise RuntimeError("无法退出正在运行的挂件。")
    return True


def make_handler(hub: T3TelemetryHub, token: str, shutdown_event: threading.Event):
    class HudRequestHandler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, format: str, *args: Any) -> None:
            return

        def _send_bytes(self, status: int, content_type: str, raw: bytes) -> None:
            self.send_response(status)
            self.send_header("Content-Type", content_type)
            self.send_header("Cache-Control", "no-store")
            self.send_header("X-Content-Type-Options", "nosniff")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            if raw:
                try:
                    self.wfile.write(raw)
                except (OSError, ConnectionError):
                    pass

        def _send_json(self, status: int, payload: Any) -> None:
            raw = json.dumps(payload, ensure_ascii=False).encode("utf-8")
            self._send_bytes(status, "application/json; charset=utf-8", raw)

        def _authorized_api(self) -> bool:
            return self.headers.get("X-Hud-Token") == token

        def do_GET(self) -> None:
            parsed = urllib.parse.urlparse(self.path)
            path = parsed.path
            qs = urllib.parse.parse_qs(parsed.query, keep_blank_values=True)

            if path == "/healthz":
                self._send_json(200, {"ok": True, "pid": os.getpid(), "version": HUD_VERSION, "app": "t3-glass-hud"})
                return

            if path == "/":
                q_token = (qs.get("token") or [""])[0]
                is_preview = (qs.get("preview") or [""])[0] == "1"
                if q_token != token and not is_preview:
                    self._send_json(403, {"error": "forbidden"})
                    return
                html_path = WEB_DIR / "index.html"
                if not html_path.is_file():
                    self._send_json(404, {"error": "missing index.html"})
                    return
                html = html_path.read_text("utf-8")
                injected_token = token if q_token == token else ""
                inject = f"<script>window.__HUD_TOKEN__={json.dumps(injected_token)};</script>"
                html = html.replace("</head>", f"{inject}\n</head>", 1)
                self._send_bytes(200, "text/html; charset=utf-8", html.encode("utf-8"))
                return

            if path == "/styles.css":
                css_path = WEB_DIR / "styles.css"
                if css_path.is_file():
                    self._send_bytes(200, "text/css; charset=utf-8", css_path.read_bytes())
                else:
                    self._send_json(404, {"error": "not found"})
                return

            if path in ("/app.js", "/stream-worker.js", "/vendor/o200k_base.js"):
                js_path = WEB_DIR / path[1:]
                if js_path.is_file():
                    self._send_bytes(200, "application/javascript; charset=utf-8", js_path.read_bytes())
                else:
                    self._send_json(404, {"error": "not found"})
                return

            if path == "/api/instance":
                if not self._authorized_api():
                    self._send_json(403, {"error": "forbidden"})
                    return
                self._send_json(200, {"pid": os.getpid(), "version": HUD_VERSION})
                return

            if path == "/api/snapshot":
                if not self._authorized_api():
                    self._send_json(403, {"error": "forbidden"})
                    return
                win_title = (qs.get("win_title") or [None])[0]
                details = (qs.get("details") or ["1"])[0] != "0"
                snap = hub.snapshot(win_title=win_title, details=details)
                self._send_json(200, snap)
                return

            self._send_json(404, {"error": "not found"})

        def do_POST(self) -> None:
            parsed = urllib.parse.urlparse(self.path)
            if not self._authorized_api():
                self._send_json(403, {"error": "forbidden"})
                return

            try:
                length = int(self.headers.get("Content-Length", "0"))
            except ValueError:
                self._send_json(400, {"error": "invalid length"})
                return
            if length < 0 or length > 65536:
                self._send_json(400, {"error": "payload too large"})
                return

            raw = self.rfile.read(length) if length > 0 else b"{}"
            try:
                body = json.loads(raw.decode("utf-8")) if raw else {}
            except ValueError:
                self._send_json(400, {"error": "invalid json"})
                return

            if parsed.path == "/api/settings":
                try:
                    updated = hub.settings.update(body)
                except ValueError as exc:
                    self._send_json(400, {"error": str(exc)})
                    return
                self._send_json(200, {"ok": True, "settings": updated})
                return

            if parsed.path == "/api/shutdown":
                self._send_json(200, {"ok": True})
                threading.Thread(target=shutdown_event.set, daemon=True).start()
                return

            self._send_json(404, {"error": "not found"})

    return HudRequestHandler


def create_http_server(
    hub: T3TelemetryHub,
    *,
    port: int = 0,
    token: str | None = None,
) -> tuple[ThreadingHTTPServer, str, threading.Event]:
    tok = token or secrets.token_urlsafe(24)
    shutdown_event = threading.Event()
    server = ThreadingHTTPServer(("127.0.0.1", port), make_handler(hub, tok, shutdown_event))
    return server, tok, shutdown_event


@contextmanager
def _runtime_lock(filename: str, *, wait: bool):
    import msvcrt

    RUNTIME_ROOT.mkdir(parents=True, exist_ok=True)
    with (RUNTIME_ROOT / filename).open("a+b") as guard:
        guard.seek(0)
        try:
            msvcrt.locking(guard.fileno(), msvcrt.LK_LOCK if wait else msvcrt.LK_NBLCK, 1)
        except OSError as exc:
            if wait or exc.errno not in (errno.EACCES, errno.EAGAIN, errno.EDEADLK):
                raise
            yield False
            return
        yield True


def serve_forever() -> None:
    with _runtime_lock("service.lock", wait=False) as owner:
        if owner:
            _serve_owned()


def _serve_owned() -> None:
    if _service_health(_read_server_info()):
        return
    hub = T3TelemetryHub(settings=SettingsManager(RUNTIME_ROOT))
    server, token, shutdown_event = create_http_server(hub)
    actual_port = int(server.server_address[1])
    _write_server_info(
        {
            "port": actual_port,
            "token": token,
            "pid": os.getpid(),
            "started_at": int(time.time()),
        }
    )

    def _watcher() -> None:
        shutdown_event.wait()
        server.shutdown()

    threading.Thread(target=_watcher, daemon=True).start()
    try:
        server.serve_forever(poll_interval=0.25)
    finally:
        server.server_close()
        cur = _read_server_info()
        if cur.get("pid") == os.getpid():
            SERVER_INFO_FILE.unlink(missing_ok=True)


def _ensure_server_running() -> dict[str, Any]:
    info = _read_server_info()
    if _service_health(info):
        return info

    python_exe = Path(sys.executable)
    if not python_exe.is_file():
        # The Store alias can launch Python even when its profile-specific
        # sys.executable does not exist (for example, on first launch).
        python_exe = Path(shutil.which("python.exe") or sys.executable)
    pythonw = python_exe.with_name("pythonw.exe")
    runner = str(pythonw if pythonw.is_file() else python_exe)
    flags = 0
    if os.name == "nt":
        flags = subprocess.CREATE_NO_WINDOW | subprocess.DETACHED_PROCESS
    subprocess.Popen(
        [runner, "-B", "-X", "utf8", str(Path(__file__).resolve()), "serve"],
        cwd=str(APP_DIR),
        creationflags=flags,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        close_fds=True,
    )

    for _ in range(40):
        time.sleep(0.2)
        info = _read_server_info()
        if _service_health(info):
            return info
    raise RuntimeError("Telemetry HTTP service failed to start within 8s.")


def _is_interactive_default_desktop() -> bool:
    if os.name != "nt":
        return True
    try:
        user32 = ctypes.windll.user32
        kernel32 = ctypes.windll.kernel32
        hdesk = user32.GetThreadDesktop(kernel32.GetCurrentThreadId())
        if not hdesk:
            return False
        buf = ctypes.create_unicode_buffer(128)
        needed = ctypes.wintypes.DWORD()
        if not user32.GetUserObjectInformationW(hdesk, 2, buf, ctypes.sizeof(buf), ctypes.byref(needed)):
            return False
        return buf.value.strip().lower() == "default"
    except OSError:
        return False


def start_all(*, no_host: bool = False) -> dict[str, Any]:
    with _runtime_lock("launcher.lock", wait=True):
        return _start_or_upgrade(no_host)


def _start_or_upgrade(no_host: bool) -> dict[str, Any]:
    old_info = _read_server_info()
    health = _service_health(old_info)
    previous_exe = HOST_EXE
    if not health and "LOCALAPPDATA" in os.environ:
        local = Path(os.environ["LOCALAPPDATA"])
        legacy = [local / "T3GlassHud", *(local / "Packages").glob(
            "PythonSoftwareFoundation.Python.*/LocalCache/Local/T3GlassHud")]
        settings = RUNTIME_ROOT / "settings.json"
        if not settings.exists():
            candidates = [root / "settings.json" for root in legacy if (root / "settings.json").is_file()]
            if candidates:
                pending = settings.with_suffix(".tmp")
                shutil.copyfile(max(candidates, key=lambda p: p.stat().st_mtime_ns), pending)
                os.replace(pending, settings)
        for root in legacy:
            previous = _read_server_info(root / "server.json")
            previous_health = _service_health(previous)
            if previous_health and previous_health.get("version") != HUD_VERSION:
                old_info, health = previous, previous_health
                previous_exe = root / "bin" / HOST_EXE.name
                break
    old_port = int(old_info.get("port") or 0)
    if health and health.get("pid") == old_info.get("pid") and health.get("version") != HUD_VERSION:
        _http_json(f"http://127.0.0.1:{old_port}/api/shutdown", method="POST",
                   headers={"X-Hud-Token": old_info["token"]}, body={})
        if not no_host and previous_exe != HOST_EXE:
            _stop_host_process(previous_exe)
        for _ in range(40):
            if not _probe_health(old_port):
                break
            time.sleep(.1)
        else:
            raise RuntimeError("旧挂件仍在退出，请稍后重试。")
        health = None
    if not health and not no_host:
        _stop_host_process()
    exe = build_host(replace_running=not no_host)
    info = _ensure_server_running()
    url = f"http://127.0.0.1:{info['port']}/?token={info['token']}"

    skipped_non_default = False
    if not no_host:
        if not _is_interactive_default_desktop():
            skipped_non_default = True
        else:
            if not _is_host_running():
                flags = subprocess.DETACHED_PROCESS if os.name == "nt" else 0
                subprocess.Popen(
                    [str(exe)],
                    cwd=str(exe.parent),
                    creationflags=flags,
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    close_fds=True,
                )
    return {
        "exe": str(exe),
        "server": info,
        "url": url,
        "host_running": _is_host_running(),
        "skipped_non_default_desktop": skipped_non_default,
    }


def stop_all() -> dict[str, Any]:
    with _runtime_lock("launcher.lock", wait=True):
        return _stop_current()


def _stop_current() -> dict[str, Any]:
    host_stopped = _stop_host_process()
    info = _read_server_info()
    port = int(info.get("port") or 0)
    token = str(info.get("token") or "")
    server_stopped = False
    if port and token and _probe_health(port):
        try:
            _http_json(
                f"http://127.0.0.1:{port}/api/shutdown",
                method="POST",
                headers={"X-Hud-Token": token},
                body={},
                timeout=2.0,
            )
            server_stopped = True
        except (OSError, ValueError, urllib.error.URLError):
            pass
    return {"host_stopped": host_stopped, "server_stopped": server_stopped}


def status_report() -> dict[str, Any]:
    info = _read_server_info()
    port = int(info.get("port") or 0)
    token = str(info.get("token") or "")
    health = _probe_health(port) if port else None
    snap: dict[str, Any] | None = None
    if health and token:
        try:
            snap = _http_json(
                f"http://127.0.0.1:{port}/api/snapshot",
                headers={"X-Hud-Token": token},
                timeout=2.0,
            )
        except (OSError, ValueError, urllib.error.URLError):
            snap = None
    if snap is None:
        snap = T3TelemetryHub(settings=SettingsManager(RUNTIME_ROOT)).snapshot()
    return {
        "service": health or {"ok": False},
        "server_port": port or None,
        "host_exe": str(HOST_EXE),
        "host_built": HOST_EXE.is_file(),
        "host_running": _is_host_running(),
        "snapshot": {
            "active": snap.get("active"),
            "primary_quota": snap.get("primary_quota"),
            "quotas": snap.get("quotas"),
        },
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="T3 Glass HUD CLI")
    sub = parser.add_subparsers(dest="command", required=True)
    build_p = sub.add_parser("build", help="Ensure WebView2 assemblies and compile T3GlassHud.exe")
    build_p.add_argument("--force", action="store_true")
    sub.add_parser("serve", help="Run local telemetry HTTP server")
    start_p = sub.add_parser("start", help="Build if needed, start telemetry server and HUD host")
    start_p.add_argument("--no-host", action="store_true")
    sub.add_parser("stop", help="Stop HUD host and telemetry server")
    sub.add_parser("status", help="Show service health, build status, and snapshot summary")

    args = parser.parse_args(argv)
    if args.command == "build":
        exe = build_host(force=args.force)
        print(json.dumps({"ok": True, "exe": str(exe)}, ensure_ascii=False))
        return 0
    if args.command == "serve":
        serve_forever()
        return 0
    if args.command == "start":
        res = start_all(no_host=args.no_host)
        safe = {
            "ok": True,
            "exe": res["exe"],
            "port": res["server"]["port"],
            "host_running": res["host_running"],
        }
        if res.get("skipped_non_default_desktop"):
            safe["skipped_non_default_desktop"] = True
        print(json.dumps(safe, ensure_ascii=False, indent=2))
        return 0
    if args.command == "stop":
        print(json.dumps(stop_all(), ensure_ascii=False, indent=2))
        return 0
    if args.command == "status":
        print(json.dumps(status_report(), ensure_ascii=False, indent=2))
        return 0
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
