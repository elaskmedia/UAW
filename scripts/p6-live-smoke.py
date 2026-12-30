"""Real local P6 adapter smoke test. Uses a loopback page and a Tkinter window."""

from __future__ import annotations

import http.server
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import threading
import time

ROOT = pathlib.Path(__file__).resolve().parents[1]
PYTHON = pathlib.Path(os.environ.get("UAW_PYTHON_EXECUTABLE", str(ROOT / ".venv" / "Scripts" / "python.exe")))
WORKER = ROOT / "apps" / "orchestrator" / "uaw_orchestrator" / "pc_worker.py"


class WorkerClient:
    def __init__(self, env: dict[str, str]) -> None:
        self.process = subprocess.Popen(
            [str(PYTHON), str(WORKER)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
            env=env,
        )
        self.sequence = 0

    def request(self, method: str, params: dict | None = None) -> dict:
        self.sequence += 1
        assert self.process.stdin is not None and self.process.stdout is not None
        self.process.stdin.write(json.dumps({"id": self.sequence, "method": method, "params": params or {}}) + "\n")
        self.process.stdin.flush()
        line = self.process.stdout.readline()
        if not line:
            raise RuntimeError(self.process.stderr.read() if self.process.stderr else "worker exited")
        response = json.loads(line)
        if not response.get("ok"):
            raise RuntimeError(response.get("error", "worker error"))
        return response["result"]

    def close(self) -> None:
        if self.process.poll() is None:
            try:
                self.request("close")
            except Exception:
                pass
            try:
                self.process.wait(timeout=4)
            except subprocess.TimeoutExpired:
                self.process.kill()


def browser_smoke() -> dict:
    page = b"""<!doctype html><html><head><meta charset=utf-8><title>UAW P6 Local</title></head>
    <body><h1>UAW control smoke</h1><input aria-label="Your name"><button onclick=\"document.getElementById('result').textContent='clicked-ok'\">Run local action</button>
    <div id="result">waiting</div></body></html>"""

    class Handler(http.server.BaseHTTPRequestHandler):
        def do_GET(self) -> None:
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(page)))
            self.end_headers()
            self.wfile.write(page)

        def log_message(self, *_: object) -> None:
            pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    port = server.server_address[1]
    env = os.environ.copy()
    env["UAW_P6_HEADLESS"] = "1"
    client = WorkerClient(env)
    profile = tempfile.mkdtemp(prefix="uaw-p6-profile-")
    try:
        if True:
            state = client.request("init_browser", {
                "profile_dir": profile,
                "allowed_domains": ["127.0.0.1"],
                "start_url": f"http://127.0.0.1:{port}/",
            })
            assert state["title"] == "UAW P6 Local"
            observed = client.request("observe")
            input_ref = next(e["ref"] for e in observed["elements"] if e["role"] == "input")
            button_ref = next(e["ref"] for e in observed["elements"] if e["role"] == "button")
            filled = client.request("act", {"action": "fill", "target": input_ref, "value": "Ada"})
            assert filled["verified"] is True
            clicked = client.request("act", {"action": "click", "target": button_ref})
            assert clicked["verified"] is True
            assert client.request("wait_text", {"text": "clicked-ok", "timeout_ms": 3000})["found"] is True
            denied = False
            try:
                client.request("act", {"action": "navigate", "value": f"http://localhost:{port}/"})
            except RuntimeError:
                denied = True
            assert denied, "domain allowlist did not reject localhost"
            return {"browser": True, "loopback_page": True, "fill_verified": True, "click_verified": True, "disallowed_domain_rejected": True}
    finally:
        server.shutdown()
        server.server_close()
        client.close()
        shutil.rmtree(profile, ignore_errors=True)


def windows_smoke() -> dict:
    child_code = r'''Add-Type -AssemblyName System.Windows.Forms
$form = New-Object System.Windows.Forms.Form
$form.Text = 'UAW P6 Test App'
$form.Width = 440; $form.Height = 190
$label = New-Object System.Windows.Forms.Label
$label.Text = 'waiting'; $label.Left = 18; $label.Top = 16; $label.Width = 380
$entry = New-Object System.Windows.Forms.TextBox
$entry.Left = 18; $entry.Top = 44; $entry.Width = 380
$entry.AccessibleName = 'Test input'
$button = New-Object System.Windows.Forms.Button
$button.Text = 'Apply test'; $button.Left = 18; $button.Top = 78; $button.Width = 120
$button.Add_Click({ $label.Text = 'Applied: ' + $entry.Text })
$form.Controls.AddRange(@($label, $entry, $button))
$timer = New-Object System.Windows.Forms.Timer
$timer.Interval = 30000
$timer.Add_Tick({ $form.Close() })
$timer.Start()
[void]$form.ShowDialog()
'''
    child = subprocess.Popen([r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe", "-NoProfile", "-STA", "-Command", child_code], cwd=str(ROOT))
    env = os.environ.copy()
    env.pop("UAW_P6_HEADLESS", None)
    client = WorkerClient(env)
    try:
        state = client.request("init_windows", {"allowed_apps": ["powershell.exe"], "target": "powershell.exe", "discovery_seconds": 12})
        assert state["title"] == "UAW P6 Test App"
        observed = client.request("observe")
        entry = next((e for e in observed["elements"] if e.get("role") == "Edit"), None)
        button = next((e for e in observed["elements"] if e.get("role") == "Button" and "Apply" in e.get("name", "")), None)
        assert entry is not None and button is not None, observed
        entry_ref = entry["ref"]
        button_ref = button["ref"]
        applied = client.request("act", {"action": "set_text", "target": entry_ref, "value": "hello"})
        assert applied["verified"] is True, applied
        invoked = client.request("act", {"action": "invoke", "target": button_ref})
        assert invoked["verified"] is True, invoked
        waited = client.request("wait_text", {"text": "Applied: hello", "timeout_ms": 4000})
        assert waited["found"] is True, waited
        return {"windows_uia": True, "set_text_verified": True, "invoke_verified": True, "result_text_verified": True}
    finally:
        client.close()
        child.terminate()
        try:
            child.wait(timeout=3)
        except subprocess.TimeoutExpired:
            child.kill()


def main() -> int:
    selected = set(sys.argv[1:]) or {"browser", "windows"}
    result: dict[str, object] = {}
    if "browser" in selected:
        result.update(browser_smoke())
    if "windows" in selected:
        result.update(windows_smoke())
    print(json.dumps(result, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
