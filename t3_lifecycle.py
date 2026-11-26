"""Per-user T3 startup registration and Windows desktop process discovery."""

from __future__ import annotations

import ctypes
import ctypes.wintypes as win
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
from dataclasses import dataclass, field
from functools import lru_cache
from pathlib import Path


T3_IMAGES = frozenset(
    f"t3 code{channel}.exe" for channel in ("", " (stable)", " (beta)", " (nightly)", " (alpha)")
)
RUN_KEY = r"Software\Microsoft\Windows\CurrentVersion\Run"
RUN_NAME = "T3 Glass HUD"
ProcessId = tuple[int, int]  # PID and creation time (Windows FILETIME)


class ProcessEntry(ctypes.Structure):
    _fields_ = [
        ("size", win.DWORD), ("usage", win.DWORD), ("pid", win.DWORD),
        ("heap", ctypes.c_size_t), ("module", win.DWORD), ("threads", win.DWORD),
        ("parent", win.DWORD), ("priority", win.LONG), ("flags", win.DWORD),
        ("image", win.WCHAR * 260),
    ]


@lru_cache(maxsize=1)
def _win_api():
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    user = ctypes.WinDLL("user32", use_last_error=True)
    enum_callback = ctypes.WINFUNCTYPE(win.BOOL, win.HWND, win.LPARAM)
    for dll, name, result, args in (
        (kernel, "CreateToolhelp32Snapshot", win.HANDLE, (win.DWORD, win.DWORD)),
        (kernel, "Process32FirstW", win.BOOL, (win.HANDLE, ctypes.POINTER(ProcessEntry))),
        (kernel, "Process32NextW", win.BOOL, (win.HANDLE, ctypes.POINTER(ProcessEntry))),
        (kernel, "OpenProcess", win.HANDLE, (win.DWORD, win.BOOL, win.DWORD)),
        (kernel, "CloseHandle", win.BOOL, (win.HANDLE,)),
        (kernel, "GetProcessTimes", win.BOOL, (win.HANDLE, *(ctypes.POINTER(win.FILETIME),) * 4)),
        (kernel, "WaitForSingleObject", win.DWORD, (win.HANDLE, win.DWORD)),
        (kernel, "TerminateProcess", win.BOOL, (win.HANDLE, win.UINT)),
        (kernel, "ProcessIdToSessionId", win.BOOL, (win.DWORD, ctypes.POINTER(win.DWORD))),
        (kernel, "QueryFullProcessImageNameW", win.BOOL, (win.HANDLE, win.DWORD, win.LPWSTR, ctypes.POINTER(win.DWORD))),
        (user, "EnumWindows", win.BOOL, (enum_callback, win.LPARAM)),
        (user, "IsWindowVisible", win.BOOL, (win.HWND,)),
        (user, "GetWindow", win.HWND, (win.HWND, win.UINT)),
        (user, "GetWindowThreadProcessId", win.DWORD, (win.HWND, ctypes.POINTER(win.DWORD))),
        (user, "PostMessageW", win.BOOL, (win.HWND, win.UINT, win.WPARAM, win.LPARAM)),
    ):
        func = getattr(dll, name)
        func.restype, func.argtypes = result, args
    return kernel, user, enum_callback


def _image_pids(name: str) -> list[int]:
    kernel, _, _ = _win_api()
    snapshot = kernel.CreateToolhelp32Snapshot(2, 0)  # TH32CS_SNAPPROCESS
    if snapshot == ctypes.c_void_p(-1).value:
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        pids = []
        entry = ProcessEntry(size=ctypes.sizeof(ProcessEntry))
        has_entry = kernel.Process32FirstW(snapshot, ctypes.byref(entry))
        while has_entry:
            if entry.image.casefold() == name:
                pids.append(entry.pid)
            has_entry = kernel.Process32NextW(snapshot, ctypes.byref(entry))
        if ctypes.get_last_error() != 18:  # ERROR_NO_MORE_FILES
            raise ctypes.WinError(ctypes.get_last_error())
        return pids
    finally:
        kernel.CloseHandle(snapshot)


def desktop_session(pid: int = 0) -> int | None:
    kernel, _, _ = _win_api()
    session = win.DWORD()
    if kernel.ProcessIdToSessionId(pid or os.getpid(), ctypes.byref(session)):
        return session.value
    return None


def _identity(kernel, handle, pid: int) -> ProcessId | None:
    if kernel.WaitForSingleObject(handle, 0) != 258:  # WAIT_TIMEOUT means still running
        return None
    times = [win.FILETIME() for _ in range(4)]
    if kernel.GetProcessTimes(handle, *(ctypes.byref(t) for t in times)):
        return pid, (times[0].dwHighDateTime << 32) | times[0].dwLowDateTime
    return None


def _image_path(kernel, handle) -> str | None:
    path = ctypes.create_unicode_buffer(32768)
    size = win.DWORD(len(path))
    if kernel.QueryFullProcessImageNameW(handle, 0, path, ctypes.byref(size)):
        return os.path.normcase(path.value)
    return None


def process_identity(pid: int, *, executable: str | frozenset[str] | None = None) -> ProcessId | None:
    kernel, _, _ = _win_api()
    handle = kernel.OpenProcess(0x101000, False, pid)  # SYNCHRONIZE | QUERY_LIMITED_INFORMATION
    if not handle:
        return None
    try:
        if executable is not None:
            image = _image_path(kernel, handle)
            if image is None:
                return None
            if isinstance(executable, str) and image != executable:
                return None
            if isinstance(executable, frozenset) and os.path.basename(image) not in executable:
                return None
        return _identity(kernel, handle, pid)
    finally:
        kernel.CloseHandle(handle)


def _visible_windows(*, unowned: bool = False) -> list[tuple[int, int]]:
    _, user, callback = _win_api()
    windows = []

    @callback
    def visit(hwnd, _):
        if user.IsWindowVisible(hwnd) and (not unowned or not user.GetWindow(hwnd, 4)):  # GW_OWNER
            pid = win.DWORD()
            user.GetWindowThreadProcessId(hwnd, ctypes.byref(pid))
            windows.append((hwnd, pid.value))
        return True

    if not user.EnumWindows(visit, 0):
        raise ctypes.WinError(ctypes.get_last_error())
    return windows


def t3_instances(previous: set[ProcessId]) -> set[ProcessId]:
    """Admit processes with a desktop window, then track them through minimize/hide."""
    visible = {pid for _, pid in _visible_windows(unowned=True)}
    session = desktop_session()
    live = {ref for ref in previous if desktop_session(ref[0]) == session and process_identity(ref[0]) == ref}
    for pid in visible - {ref[0] for ref in live}:
        if (ref := process_identity(pid, executable=T3_IMAGES)) is not None:
            live.add(ref)
    return live


def host_instances(exe: Path) -> list[ProcessId]:
    if os.name != "nt":
        return []
    session = desktop_session()
    image = os.path.normcase(exe.resolve())
    return [ref for pid in _image_pids(exe.name.casefold())
            if desktop_session(pid) == session and (ref := process_identity(pid, executable=image)) is not None]


def close_host(exe: Path, ref: ProcessId) -> bool:
    """Close the verified host through its windows, retaining its exact process handle."""
    kernel, user, _ = _win_api()
    handle = kernel.OpenProcess(0x101001, False, ref[0])  # Also PROCESS_TERMINATE for fallback
    if not handle:
        return False
    try:
        if _identity(kernel, handle, ref[0]) != ref or _image_path(kernel, handle) != os.path.normcase(exe.resolve()):
            return False
        windows = [hwnd for hwnd, pid in _visible_windows() if pid == ref[0]]
        pid = win.DWORD()
        for hwnd in windows:
            if user.GetWindowThreadProcessId(hwnd, ctypes.byref(pid)) and pid.value == ref[0]:
                user.PostMessageW(hwnd, 0x0010, 0, 0)  # WM_CLOSE
        if windows and kernel.WaitForSingleObject(handle, 1500) == 0:
            return True
        if kernel.TerminateProcess(handle, 0):
            return kernel.WaitForSingleObject(handle, 1500) == 0
        return kernel.WaitForSingleObject(handle, 0) == 0
    finally:
        kernel.CloseHandle(handle)


@dataclass
class BindingSession:
    t3: set[ProcessId] = field(default_factory=set)
    handled: bool = False
    host: ProcessId | None = None
    service: ProcessId | None = None

    def observe(self, current: set[ProcessId]) -> None:
        if not self.t3.intersection(current):
            self.handled = False
        self.t3 = current

    @classmethod
    def read(cls, path: Path) -> BindingSession:
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
            return cls({tuple(ref) for ref in data["t3"]}, data["handled"],
                       tuple(data["host"]) if data["host"] else None,
                       tuple(data["service"]) if data["service"] else None)
        except (FileNotFoundError, ValueError, KeyError, TypeError):
            return cls()

    def write(self, path: Path) -> None:
        encoded = json.dumps({"t3": sorted(self.t3), "handled": self.handled,
                              "host": self.host, "service": self.service})
        try:
            if path.read_text(encoding="utf-8") == encoded:
                return
        except (FileNotFoundError, UnicodeError):
            pass
        pending = path.with_suffix(".tmp")
        pending.write_text(encoded, encoding="utf-8")
        pending.replace(path)


def registered_command() -> str | None:
    if os.name != "nt":
        return None
    import winreg

    try:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, RUN_KEY) as key:
            return winreg.QueryValueEx(key, RUN_NAME)[0]
    except FileNotFoundError:
        return None


def unregister() -> bool:
    import winreg

    try:
        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, RUN_KEY, 0, winreg.KEY_SET_VALUE) as key:
            winreg.DeleteValue(key, RUN_NAME)
    except FileNotFoundError:
        return False
    return True


def detached(command: list[str], cwd: Path) -> subprocess.Popen:
    return subprocess.Popen(command, cwd=cwd, creationflags=subprocess.DETACHED_PROCESS,
                            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                            stderr=subprocess.DEVNULL, close_fds=True)


def pythonw() -> str:
    console = Path(sys.executable)
    if not console.is_file():
        console = Path(shutil.which("python.exe") or console)
    windowless = console.with_name("pythonw.exe")
    if not windowless.is_file():
        raise RuntimeError("绑定需要当前 Python 安装提供 pythonw.exe（Python 3.11 或更高版本）。")
    return str(windowless)


def _watch_arguments(app: Path) -> list[str]:
    return ["-B", "-X", "utf8", str(app / "server.py"), "watch-t3"]


def is_registered_app(app: Path) -> bool:
    command = registered_command()
    return isinstance(command, str) and command.endswith(" " + subprocess.list2cmdline(_watch_arguments(app)))


def install(app: Path, root: Path, *, launch: bool) -> Path:
    """Stage complete local assets before pointing the per-user Run entry at them."""
    import winreg

    runner = pythonw()
    required = ("server.py", "web/index.html", "web/styles.css", "web/app.js", "web/stream-worker.js",
                "web/vendor/o200k_base.js", "host/T3GlassHud.cs", "host/T3GlassHud-win-x64.zip")
    sources = {app / name for name in required}
    sources.update(path for path in app.glob("*.py") if path.is_file())
    sources.update(path for path in app.joinpath("web").rglob("*") if path.is_file())
    files = {source.relative_to(app): source.read_bytes() for source in sorted(sources)}
    digest = hashlib.sha256()
    for path, payload in files.items():
        digest.update(path.as_posix().encode("utf-8") + b"\0" + hashlib.sha256(payload).digest())
    cache = root / "binding"
    cache.mkdir(parents=True, exist_ok=True)
    installed = cache / digest.hexdigest()[:16]
    argv = [runner, *_watch_arguments(installed)]
    command = subprocess.list2cmdline(argv)
    if len(command.encode("utf-16-le")) // 2 > 260:
        raise RuntimeError("Python 与用户目录的组合路径超过 Windows 登录启动命令的长度限制。")
    if not installed.is_dir():
        with tempfile.TemporaryDirectory(dir=cache) as temp:
            staged = Path(temp) / "app"
            for path, payload in files.items():
                target = staged / path
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(payload)
            staged.replace(installed)
    changed = command != registered_command()
    if changed:
        with winreg.CreateKeyEx(winreg.HKEY_CURRENT_USER, RUN_KEY, 0, winreg.KEY_SET_VALUE) as key:
            winreg.SetValueEx(key, RUN_NAME, 0, winreg.REG_SZ, command)
    if changed or launch:
        detached(argv, installed)
    return installed
