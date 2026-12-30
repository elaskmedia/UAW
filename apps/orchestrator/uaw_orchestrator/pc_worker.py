"""Narrow, line-delimited adapter process for UAW P6.

This process owns only a Playwright browser context or a Windows UI Automation
root selected by the Rust PcControlService. It never accepts arbitrary code,
shell commands, filesystem paths, or selectors. Element references come only
from a previous observe response in the same session.
"""

from __future__ import annotations

import hashlib
import json
import os
import sys
import time
from pathlib import Path
from typing import Any
from urllib.parse import urlsplit

MAX_LINE = 2_000_000
MAX_OBSERVE_TEXT = 12_000
MAX_ELEMENTS = 80


def _host(value: str) -> str:
    return value.strip().lower().rstrip(".")


def _allowed_url(value: str, allowed: set[str]) -> bool:
    try:
        parsed = urlsplit(value)
    except ValueError:
        return False
    if parsed.scheme not in {"http", "https"} or not parsed.hostname:
        return False
    return _host(parsed.hostname) in allowed


def _clip(value: Any, limit: int = 500) -> str:
    text = "" if value is None else str(value)
    return text if len(text) <= limit else text[:limit] + "…"


class AdapterError(Exception):
    pass


class Worker:
    def __init__(self) -> None:
        self.kind = ""
        self.allowed_domains: set[str] = set()
        self.allowed_apps: set[str] = set()
        self.playwright: Any = None
        self.context: Any = None
        self.page: Any = None
        self.desktop: Any = None
        self.window: Any = None
        self.window_handle: int = 0
        self.target_app = ""
        self.refs: dict[str, Any] = {}
        self.blocked_requests = 0

    def dispatch(self, method: str, params: dict[str, Any]) -> dict[str, Any]:
        if method == "init_browser":
            return self.init_browser(params)
        if method == "init_windows":
            return self.init_windows(params)
        if method == "observe":
            return self.observe()
        if method == "act":
            return self.act(params)
        if method == "wait_text":
            return self.wait_text(params)
        if method == "status":
            return self.status()
        if method == "close":
            self.close()
            return {"closed": True}
        raise AdapterError("unknown worker method")

    def status(self) -> dict[str, Any]:
        return {
            "kind": self.kind,
            "ready": bool(self.page is not None or self.window is not None),
            "blocked_requests": self.blocked_requests,
            "element_count": len(self.refs),
        }

    def close(self) -> None:
        if self.context is not None:
            try:
                self.context.close()
            except Exception:
                pass
        if self.playwright is not None:
            try:
                self.playwright.stop()
            except Exception:
                pass
        self.context = None
        self.page = None
        self.playwright = None
        self.window = None
        self.desktop = None
        self.refs.clear()

    # Browser -------------------------------------------------------------

    def init_browser(self, params: dict[str, Any]) -> dict[str, Any]:
        self.close()
        domains = params.get("allowed_domains")
        if not isinstance(domains, list) or not all(isinstance(v, str) for v in domains):
            raise AdapterError("allowed_domains must be a string list")
        self.allowed_domains = {_host(v) for v in domains if _host(v)}
        self.kind = "browser"
        try:
            from playwright.sync_api import sync_playwright
        except ImportError as exc:
            raise AdapterError("Playwright is not installed in the selected Python environment") from exc

        profile = Path(str(params.get("profile_dir", ""))).resolve()
        profile.mkdir(parents=True, exist_ok=True)
        headless = os.environ.get("UAW_P6_HEADLESS", "0") == "1"
        self.playwright = sync_playwright().start()
        launch: dict[str, Any] = {
            "user_data_dir": str(profile),
            "headless": headless,
            "viewport": {"width": 1280, "height": 800},
            "accept_downloads": False,
        }
        executable = os.environ.get("UAW_P6_BROWSER_EXECUTABLE")
        if executable:
            launch["executable_path"] = executable
        else:
            launch["channel"] = os.environ.get("UAW_P6_BROWSER_CHANNEL", "msedge")
        self.context = self.playwright.chromium.launch_persistent_context(**launch)
        self.context.set_default_timeout(5_000)
        self.context.route("**/*", self._route_request)
        pages = self.context.pages
        self.page = pages[0] if pages else self.context.new_page()
        start_url = params.get("start_url")
        if isinstance(start_url, str) and start_url:
            if not _allowed_url(start_url, self.allowed_domains):
                raise AdapterError("start URL is outside the domain allowlist")
            try:
                self.page.goto(start_url, wait_until="domcontentloaded", timeout=15_000)
            except Exception as exc:
                if not _allowed_url(self.page.url or "", self.allowed_domains):
                    raise AdapterError("navigation was blocked by the domain allowlist") from exc
                raise
            if not _allowed_url(self.page.url, self.allowed_domains):
                self.page.goto("about:blank")
                raise AdapterError("redirect target is outside the domain allowlist")
        return self._browser_state()

    def _route_request(self, route: Any) -> None:
        url = route.request.url
        parsed = urlsplit(url)
        if parsed.scheme in {"about", "blob", "data"} or _allowed_url(url, self.allowed_domains):
            route.continue_()
        else:
            self.blocked_requests += 1
            route.abort("blockedbyclient")

    def _require_browser(self) -> None:
        if self.page is None or self.page.is_closed():
            raise AdapterError("browser page is not available")

    def _browser_state(self) -> dict[str, Any]:
        self._require_browser()
        return {"url": self.page.url, "title": _clip(self.page.title(), 200)}

    def _browser_fingerprint(self) -> str:
        self._require_browser()
        body = _clip(self.page.locator("body").inner_text(timeout=3_000), MAX_OBSERVE_TEXT)
        raw = (self.page.url or "") + "\n" + (self.page.title() or "") + "\n" + body
        return hashlib.sha256(raw.encode("utf-8", "replace")).hexdigest()[:20]

    def _browser_takeover(self) -> bool:
        try:
            return not bool(self.page.evaluate("document.hasFocus()"))
        except Exception:
            return True

    def _observe_browser(self) -> dict[str, Any]:
        self._require_browser()
        self.refs.clear()
        body = _clip(self.page.locator("body").inner_text(timeout=3_000), MAX_OBSERVE_TEXT)
        locator = self.page.locator("a,button,input,textarea,select,[role='button']")
        elements: list[dict[str, Any]] = []
        try:
            total = min(locator.count(), MAX_ELEMENTS * 2)
        except Exception:
            total = 0
        for index in range(total):
            if len(elements) >= MAX_ELEMENTS:
                break
            item = locator.nth(index)
            try:
                if not item.is_visible() or not item.is_enabled():
                    continue
                info = item.evaluate(
                    "e => ({tag:e.tagName.toLowerCase(),type:(e.type||'').toLowerCase(),"
                    "name:e.getAttribute('aria-label')||e.innerText||e.getAttribute('placeholder')"
                    "||e.getAttribute('title')||e.id||e.getAttribute('name')||'',"
                    "value:e.type==='password'?'':(e.value||''),"
                    "checked:!!e.checked,id:e.id||''})"
                )
                ref = f"e{len(elements) + 1}"
                self.refs[ref] = item
                elements.append(
                    {
                        "ref": ref,
                        "role": info.get("tag", ""),
                        "name": _clip(info.get("name"), 160),
                        "value": _clip(info.get("value"), 160),
                        "type": info.get("type", ""),
                        "enabled": True,
                        "masked": info.get("type") == "password",
                    }
                )
            except Exception:
                continue
        state = self._browser_state()
        return {
            "kind": "browser",
            "summary": state,
            "text": body,
            "elements": elements,
            "fingerprint": self._browser_fingerprint(),
            "blocked_requests": self.blocked_requests,
        }

    # Windows UI Automation ---------------------------------------------

    @staticmethod
    def _process_exe(handle: int) -> str:
        import ctypes
        from ctypes import wintypes

        user32 = ctypes.windll.user32
        kernel32 = ctypes.windll.kernel32
        user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
        user32.GetWindowThreadProcessId.restype = wintypes.DWORD
        kernel32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
        kernel32.OpenProcess.restype = wintypes.HANDLE
        kernel32.QueryFullProcessImageNameW.argtypes = [wintypes.HANDLE, wintypes.DWORD, wintypes.LPWSTR, ctypes.POINTER(wintypes.DWORD)]
        kernel32.QueryFullProcessImageNameW.restype = wintypes.BOOL
        kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
        kernel32.CloseHandle.restype = wintypes.BOOL
        process_id = wintypes.DWORD()
        user32.GetWindowThreadProcessId(wintypes.HWND(handle), ctypes.byref(process_id))
        if not process_id.value:
            return ""
        process = kernel32.OpenProcess(0x1000, False, process_id.value)
        if not process:
            return ""
        try:
            size = wintypes.DWORD(1024)
            buffer = ctypes.create_unicode_buffer(size.value)
            if kernel32.QueryFullProcessImageNameW(process, 0, buffer, ctypes.byref(size)):
                return os.path.basename(buffer.value).lower()
            return ""
        finally:
            kernel32.CloseHandle(process)

    def init_windows(self, params: dict[str, Any]) -> dict[str, Any]:
        self.close()
        apps = params.get("allowed_apps")
        target = params.get("target")
        if not isinstance(apps, list) or not all(isinstance(v, str) for v in apps):
            raise AdapterError("allowed_apps must be a string list")
        if not isinstance(target, str) or not target:
            raise AdapterError("target application is required")
        self.allowed_apps = {v.strip().lower() for v in apps if v.strip()}
        self.target_app = target.strip().lower()
        if self.target_app not in self.allowed_apps:
            raise AdapterError("target application is outside the allowlist")
        if os.name != "nt":
            raise AdapterError("Windows UI Automation is available only on Windows")
        try:
            from pywinauto import Desktop
        except ImportError as exc:
            raise AdapterError("pywinauto is not installed in the selected Python environment") from exc
        self.kind = "windows"
        self.desktop = Desktop(backend="uia")
        deadline = time.monotonic() + float(params.get("discovery_seconds", 8))
        while time.monotonic() < deadline:
            for candidate in self.desktop.windows():
                try:
                    if not candidate.is_visible():
                        continue
                    if self._process_exe(candidate.handle) != self.target_app:
                        continue
                    if not candidate.window_text().strip():
                        continue
                    self.window = candidate
                    self.window_handle = int(candidate.handle)
                    self._set_foreground()
                    return {"exe": self.target_app, "title": _clip(candidate.window_text(), 200), "handle": self.window_handle}
                except Exception:
                    continue
            time.sleep(0.25)
        raise AdapterError(f"no visible window found for allowlisted application {self.target_app}")

    def _set_foreground(self) -> None:
        try:
            import ctypes
            from ctypes import wintypes

            user32 = ctypes.windll.user32
            kernel32 = ctypes.windll.kernel32
            user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
            user32.GetWindowThreadProcessId.restype = wintypes.DWORD
            user32.ShowWindow.argtypes = [wintypes.HWND, ctypes.c_int]
            user32.SetForegroundWindow.argtypes = [wintypes.HWND]
            user32.BringWindowToTop.argtypes = [wintypes.HWND]
            user32.SetActiveWindow.argtypes = [wintypes.HWND]
            user32.SetFocus.argtypes = [wintypes.HWND]
            user32.GetForegroundWindow.restype = wintypes.HWND
            user32.AttachThreadInput.argtypes = [wintypes.DWORD, wintypes.DWORD, wintypes.BOOL]
            kernel32.GetCurrentThreadId.restype = wintypes.DWORD
            target_thread = user32.GetWindowThreadProcessId(wintypes.HWND(self.window_handle), None)
            foreground = user32.GetForegroundWindow()
            foreground_thread = user32.GetWindowThreadProcessId(foreground, None) if foreground else 0
            current_thread = kernel32.GetCurrentThreadId()
            attached_foreground = bool(foreground_thread and user32.AttachThreadInput(current_thread, foreground_thread, True))
            attached_target = bool(target_thread and user32.AttachThreadInput(current_thread, target_thread, True))
            try:
                user32.ShowWindow(self.window_handle, 9)
                user32.BringWindowToTop(self.window_handle)
                user32.SetForegroundWindow(self.window_handle)
                user32.SetActiveWindow(self.window_handle)
                user32.SetFocus(self.window_handle)
            finally:
                if attached_target:
                    user32.AttachThreadInput(current_thread, target_thread, False)
                if attached_foreground:
                    user32.AttachThreadInput(current_thread, foreground_thread, False)
        except Exception:
            pass
        try:
            self.window.set_focus()
        except Exception:
            pass

    def _require_windows(self) -> None:
        if self.window is None:
            raise AdapterError("Windows session is not available")
        import ctypes

        if not ctypes.windll.user32.IsWindow(self.window_handle):
            raise AdapterError("target window was closed")

    def _windows_takeover(self) -> bool:
        import ctypes

        foreground = int(ctypes.windll.user32.GetForegroundWindow())
        if foreground == 0:
            return os.environ.get("UAW_P6_REQUIRE_FOREGROUND", "0") == "1"
        return self._process_exe(foreground) != self.target_app

    def _windows_fingerprint(self) -> str:
        self._require_windows()
        parts: list[str] = []
        try:
            parts.append(self.window.window_text())
            for item in list(self.window.descendants())[:MAX_ELEMENTS]:
                try:
                    parts.append(item.window_text())
                except Exception:
                    continue
        except Exception as exc:
            raise AdapterError("Windows UI Automation tree became unavailable") from exc
        return hashlib.sha256("\n".join(parts).encode("utf-8", "replace")).hexdigest()[:20]

    @staticmethod
    def _uia_value(item: Any) -> str:
        try:
            iface = item.iface_value
            if iface is not None:
                return str(iface.CurrentValue or "")
        except Exception:
            pass
        try:
            return str(item.window_text() or "")
        except Exception:
            return ""

    def _observe_windows(self) -> dict[str, Any]:
        self._require_windows()
        self.refs.clear()
        elements: list[dict[str, Any]] = []
        try:
            descendants = self.window.descendants()
        except Exception as exc:
            raise AdapterError("Windows UI Automation tree is unavailable") from exc
        for item in descendants:
            if len(elements) >= MAX_ELEMENTS:
                break
            try:
                if not item.is_visible():
                    continue
                info = item.element_info
                ref = f"w{len(elements) + 1}"
                self.refs[ref] = item
                value = self._uia_value(item)
                masked = getattr(info, "is_password", False) is True
                elements.append(
                    {
                        "ref": ref,
                        "role": _clip(getattr(info, "control_type", ""), 60),
                        "name": _clip(item.window_text(), 160),
                        "value": "" if masked else _clip(value, 160),
                        "enabled": bool(item.is_enabled()),
                        "automation_id": _clip(getattr(info, "automation_id", ""), 120),
                        "masked": masked,
                    }
                )
            except Exception:
                continue
        return {
            "kind": "windows",
            "summary": {"exe": self.target_app, "title": _clip(self.window.window_text(), 200)},
            "text": _clip("\n".join(v for v in (e.get("name", "") for e in elements) if v), MAX_OBSERVE_TEXT),
            "elements": elements,
            "fingerprint": self._windows_fingerprint(),
            "manual_control_detected": self._windows_takeover(),
        }

    # Shared commands -----------------------------------------------------

    def observe(self) -> dict[str, Any]:
        if self.kind == "browser":
            return self._observe_browser()
        if self.kind == "windows":
            return self._observe_windows()
        raise AdapterError("session is not initialized")

    def act(self, params: dict[str, Any]) -> dict[str, Any]:
        action = params.get("action")
        target = params.get("target")
        value = params.get("value")
        expected = params.get("expected_text")
        if not isinstance(action, str):
            raise AdapterError("action is required")
        if self.kind == "browser":
            return self._act_browser(action, target if isinstance(target, str) else "", value if isinstance(value, str) else "", expected if isinstance(expected, str) else "")
        if self.kind == "windows":
            return self._act_windows(action, target if isinstance(target, str) else "", value if isinstance(value, str) else "", expected if isinstance(expected, str) else "")
        raise AdapterError("session is not initialized")

    def _act_browser(self, action: str, target: str, value: str, expected: str) -> dict[str, Any]:
        self._require_browser()
        before = self._browser_fingerprint()
        if action == "navigate":
            if not _allowed_url(value, self.allowed_domains):
                raise AdapterError("navigation target is outside the domain allowlist")
            if self._browser_takeover():
                return {"status": "manual_control_detected", "verified": False, "detail": "the page is not focused"}
            try:
                response = self.page.goto(value, wait_until="domcontentloaded", timeout=15_000)
            except Exception as exc:
                if not _allowed_url(self.page.url or "", self.allowed_domains):
                    return {"status": "blocked_redirect", "verified": False, "detail": "navigation left the domain allowlist"}
                raise AdapterError(f"navigation failed: {_clip(exc, 240)}") from exc
            self.page.wait_for_timeout(150)
            allowed = _allowed_url(self.page.url, self.allowed_domains)
            verified = allowed and (response is None or response.ok)
            if not allowed:
                self.page.goto("about:blank")
            return {"status": "completed" if allowed else "blocked_redirect", "verified": bool(verified), "detail": _clip(self.page.url, 300)}
        locator = self.refs.get(target)
        if locator is None:
            raise AdapterError("element reference is stale; observe the page again")
        if self._browser_takeover():
            return {"status": "manual_control_detected", "verified": False, "detail": "the page is not focused"}
        if action == "click":
            locator.click(timeout=5_000)
            self.page.wait_for_timeout(200)
        elif action == "fill":
            locator.fill(value, timeout=5_000)
        elif action == "press_key":
            locator.focus()
            self.page.keyboard.press(value)
            self.page.wait_for_timeout(200)
        else:
            raise AdapterError("unsupported browser action")
        text = _clip(self.page.locator("body").inner_text(timeout=3_000), MAX_OBSERVE_TEXT)
        after = self._browser_fingerprint()
        if expected:
            verified = expected in text
        elif action == "fill":
            try:
                verified = locator.input_value() == value
            except Exception:
                verified = False
        else:
            verified = after != before
        return {
            "status": "completed",
            "verified": bool(verified),
            "detail": _clip(self.page.url, 300),
            "fingerprint": after,
        }

    def _act_windows(self, action: str, target: str, value: str, expected: str) -> dict[str, Any]:
        self._require_windows()
        if self._windows_takeover():
            return {"status": "manual_control_detected", "verified": False, "detail": "another application is in the foreground"}
        item = self.refs.get(target)
        if item is None:
            raise AdapterError("element reference is stale; observe the window again")
        before = self._windows_fingerprint()
        if action == "focus":
            item.set_focus()
            try:
                verified = bool(item.has_keyboard_focus())
            except Exception:
                verified = False
            detail = "focus requested"
        elif action == "invoke":
            try:
                item.invoke()
            except Exception:
                item.click_input()
            time.sleep(0.3)
            after = self._windows_fingerprint()
            verified = expected in self._windows_visible_text() if expected else after != before
            detail = "control invoked"
        elif action == "set_text":
            item.set_edit_text(value)
            time.sleep(0.15)
            current = self._uia_value(item)
            verified = current == value
            detail = "text applied" if verified else "text verification did not match"
        else:
            raise AdapterError("unsupported Windows UI Automation action")
        return {"status": "completed", "verified": bool(verified), "detail": detail, "fingerprint": self._windows_fingerprint()}

    def _windows_visible_text(self) -> str:
        try:
            return "\n".join(self._uia_value(x) for x in list(self.window.descendants())[:MAX_ELEMENTS])
        except Exception:
            return ""

    def wait_text(self, params: dict[str, Any]) -> dict[str, Any]:
        needle = params.get("text")
        timeout_ms = int(params.get("timeout_ms", 5_000))
        if not isinstance(needle, str) or not needle or len(needle) > 300:
            raise AdapterError("wait text must contain 1 to 300 characters")
        timeout_ms = max(100, min(timeout_ms, 30_000))
        deadline = time.monotonic() + timeout_ms / 1000
        while time.monotonic() < deadline:
            if self.kind == "browser":
                self._require_browser()
                text = self._browser_fingerprint()
                visible = _clip(self.page.locator("body").inner_text(timeout=2_000), MAX_OBSERVE_TEXT)
            elif self.kind == "windows":
                visible = self._windows_visible_text()
            else:
                raise AdapterError("session is not initialized")
            if needle in visible:
                return {"found": True, "detail": "expected text is visible"}
            time.sleep(0.2)
        return {"found": False, "detail": "expected text was not found before timeout"}


def _write(stream: Any, message: dict[str, Any]) -> None:
    encoded = json.dumps(message, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    if len(encoded) > MAX_LINE:
        encoded = json.dumps({"id": message.get("id"), "ok": False, "error": "worker response is too large"}, separators=(",", ":")).encode("utf-8")
    stream.write(encoded + b"\n")
    stream.flush()


def main() -> int:
    protocol = sys.stdout.buffer
    diagnostics = sys.stderr
    original_stdout = sys.stdout
    sys.stdout = diagnostics
    worker = Worker()
    try:
        while True:
            raw = sys.stdin.buffer.readline(MAX_LINE + 2)
            if not raw:
                return 0
            if len(raw) > MAX_LINE + 1:
                _write(protocol, {"id": None, "ok": False, "error": "worker request is too large"})
                return 2
            try:
                request = json.loads(raw.decode("utf-8"))
                request_id = request.get("id")
                method = request.get("method")
                params = request.get("params", {})
                if not isinstance(method, str) or not isinstance(params, dict):
                    raise AdapterError("invalid worker request")
                result = worker.dispatch(method, params)
                _write(protocol, {"id": request_id, "ok": True, "result": result})
                if method == "close":
                    return 0
            except Exception as exc:
                _write(protocol, {"id": request.get("id") if isinstance(request, dict) else None, "ok": False, "error": _clip(f"{type(exc).__name__}: {exc}", 500)})
    finally:
        worker.close()
        sys.stdout = original_stdout


if __name__ == "__main__":
    raise SystemExit(main())
