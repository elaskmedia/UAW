import json
import sys


raw = sys.stdin.buffer.readline()
request = json.loads(raw)
notification = {
    "jsonrpc": "2.0",
    "method": "uaw.notification.fixture",
    "params": {},
}
response = {
    "jsonrpc": "2.0",
    "id": request["id"],
    "result": {
        "contract_version": "1.0",
        "runtime": "uaw-orchestrator",
        "python_version": "3.13.17",
    },
}
sys.stdout.buffer.write(
    json.dumps(notification, separators=(",", ":")).encode()
    + b"\n"
    + json.dumps(response, separators=(",", ":")).encode()
    + b"\n"
)
sys.stdout.buffer.flush()
sys.stdin.buffer.readline()

