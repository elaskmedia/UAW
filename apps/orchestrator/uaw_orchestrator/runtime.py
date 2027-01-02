"""Minimal JSON-RPC 2.0 runtime over stdin/stdout for UAW P0."""

from __future__ import annotations

import json
import platform
import sys
import time
import traceback
from typing import Any, BinaryIO, TextIO

CONTRACT_VERSION = "1.0"
MAX_MESSAGE_BYTES = 65_536


def _log(level: str, event: str, **fields: Any) -> None:
    record = {
        "ts_unix_ms": int(time.time() * 1000),
        "level": level,
        "component": "python-orchestrator",
        "event": event,
    }
    record.update(fields)
    sys.stderr.write(json.dumps(record, ensure_ascii=False, separators=(",", ":")) + "\n")
    sys.stderr.flush()


def _error_response(request_id: Any, code: int, message: str) -> dict[str, Any]:
    return {
        "jsonrpc": "2.0",
        "id": request_id,
        "error": {"code": code, "message": message},
    }


def _valid_id(value: Any) -> bool:
    return isinstance(value, str) and 0 < len(value) <= 128


def dispatch(message: Any) -> tuple[dict[str, Any] | None, bool]:
    """Return a response and a shutdown flag for one decoded JSON value."""
    if isinstance(message, list):
        return _error_response(None, -32600, "Batch is not supported"), False
    if not isinstance(message, dict):
        return _error_response(None, -32600, "Invalid Request"), False
    if message.get("jsonrpc") != "2.0" or not isinstance(message.get("method"), str):
        return _error_response(message.get("id"), -32600, "Invalid Request"), False

    if "id" not in message:
        _log("warning", "ipc.notification.ignored", method=message["method"])
        return None, False
    request_id = message.get("id")
    if not _valid_id(request_id):
        return _error_response(None, -32600, "Invalid request id"), False
    if set(message) != {"jsonrpc", "id", "method", "params"}:
        return _error_response(request_id, -32600, "Invalid Request"), False

    method = message["method"]
    params = message.get("params")
    if not isinstance(params, dict) or set(params) != {"contract_version"}:
        return _error_response(request_id, -32602, "Invalid params"), False
    if params.get("contract_version") != CONTRACT_VERSION:
        return _error_response(request_id, -32001, "Unsupported contract version"), False

    if method == "uaw.hello":
        return {
            "jsonrpc": "2.0",
            "id": request_id,
            "result": {
                "contract_version": CONTRACT_VERSION,
                "runtime": "uaw-orchestrator",
                "python_version": platform.python_version(),
            },
        }, False
    if method == "uaw.health":
        return {
            "jsonrpc": "2.0",
            "id": request_id,
            "result": {"contract_version": CONTRACT_VERSION, "status": "ok"},
        }, False
    if method == "uaw.shutdown":
        return {
            "jsonrpc": "2.0",
            "id": request_id,
            "result": {"accepted": True},
        }, True
    return _error_response(request_id, -32601, "Method not found"), False


def _write_response(stream: BinaryIO, response: dict[str, Any] | None) -> None:
    if response is None:
        return
    encoded = json.dumps(response, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    if len(encoded) > MAX_MESSAGE_BYTES:
        encoded = json.dumps(
            _error_response(response.get("id"), -32603, "Response exceeds P0 message limit"),
            separators=(",", ":"),
        ).encode("utf-8")
    stream.write(encoded + b"\n")
    stream.flush()


def serve(input_stream: BinaryIO, protocol_stream: BinaryIO, diagnostics: TextIO) -> int:
    """Serve requests until shutdown. Diagnostics are explicitly redirected to stderr."""
    original_stdout = sys.stdout
    original_stderr = sys.stderr
    sys.stdout = diagnostics
    sys.stderr = diagnostics
    try:
        _log("info", "runtime.started", contract_version=CONTRACT_VERSION)
        while True:
            raw = input_stream.readline(MAX_MESSAGE_BYTES + 2)
            if raw == b"":
                _log("error", "ipc.eof")
                return 2
            if not raw.endswith(b"\n"):
                _log("error", "ipc.message_too_large")
                _write_response(protocol_stream, _error_response(None, -32002, "Message too large"))
                return 3
            if len(raw) - 1 > MAX_MESSAGE_BYTES:
                _log("error", "ipc.message_too_large")
                _write_response(protocol_stream, _error_response(None, -32002, "Message too large"))
                return 3
            line = raw[:-1]
            if line.endswith(b"\r"):
                line = line[:-1]
            try:
                decoded = json.loads(line.decode("utf-8"))
            except (UnicodeDecodeError, json.JSONDecodeError):
                _log("error", "ipc.invalid_json")
                _write_response(protocol_stream, _error_response(None, -32700, "Parse error"))
                continue
            try:
                response, shutdown = dispatch(decoded)
            except Exception:
                _log(
                    "error",
                    "ipc.internal_error",
                    traceback=traceback.format_exc()[-8000:],
                )
                response, shutdown = _error_response(
                    decoded.get("id") if isinstance(decoded, dict) else None,
                    -32603,
                    "Internal error",
                ), False
            _write_response(protocol_stream, response)
            if shutdown:
                _log("info", "runtime.stopped")
                return 0
    finally:
        sys.stdout = original_stdout
        sys.stderr = original_stderr


def main() -> int:
    # Reserve the original stdout solely for protocol bytes. Any accidental print()
    # during startup or request handling is redirected to diagnostics.
    protocol_stream = sys.stdout.buffer
    diagnostics = sys.stderr
    original_stdout = sys.stdout
    sys.stdout = diagnostics
    try:
        return serve(sys.stdin.buffer, protocol_stream, diagnostics)
    except BaseException as error:
        _log(
            "error",
            "runtime.unhandled_exception",
            traceback="".join(traceback.format_exception(error))[-8000:],
        )
        return 1
    finally:
        sys.stdout = original_stdout

