"""Exercise the packaged HUD's transparent native window on an interactive Windows desktop."""

import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import zipfile

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
import server


class Fixture:
    def snapshot(self, *, win_title=None, details=True):
        return {"active": {"model": "Glass test", "used_pct": 55, "used_tokens": 261700, "max_tokens": 475000,
                           "speed_mode": "last_step", "tok_per_sec": 8.6, "tps_history": [9, 12, 8.6]}}


def main():
    if os.name != "nt" or not server._is_interactive_default_desktop():
        raise SystemExit("Run on an interactive Windows desktop.")
    with tempfile.TemporaryDirectory(prefix="t3-glass-paint-", ignore_cleanup_errors=True) as tmp:
        directory = Path(tmp)
        with zipfile.ZipFile(ROOT / "host/T3GlassHud-win-x64.zip") as bundle:
            for name in ("T3GlassHud.exe", *server.REQUIRED_WEBVIEW2_FILES):
                (directory / name).write_bytes(bundle.read(name))
        refs = ["System.dll", "System.Windows.Forms.dll", "System.Drawing.dll",
                *(str(directory / name) for name in server.REQUIRED_WEBVIEW2_FILES[:2])]
        exe = directory / "GlassPaintCheck.exe"
        subprocess.run([str(server.CSC_PATH), "/nologo", "/platform:x64", "/target:exe", "/out:" + str(exe),
                        *("/r:" + ref for ref in refs), str(Path(__file__).with_name("NativeGlassCheck.cs"))],
                       check=True)
        profile = directory / "profile"
        profile.mkdir()
        http, token, _ = server.create_http_server(Fixture(), port=0)
        thread = threading.Thread(target=http.serve_forever, daemon=True)
        thread.start()
        try:
            url = f"http://127.0.0.1:{http.server_port}/?token={token}"
            subprocess.run([str(exe), url, str(profile)], cwd=directory, check=True, timeout=40)
        finally:
            http.shutdown()
            http.server_close()
            thread.join()


if __name__ == "__main__":
    main()
