import io
import json
import pathlib
import sys
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))

from uaw_orchestrator.runtime import CONTRACT_VERSION, dispatch, serve


def request(method: str, request_id: str = "req-1", version: str = CONTRACT_VERSION):
    return {
        "jsonrpc": "2.0",
        "id": request_id,
        "method": method,
        "params": {"contract_version": version},
    }


class DispatchTests(unittest.TestCase):
    def test_hello_and_health(self):
        hello, stop = dispatch(request("uaw.hello"))
        self.assertFalse(stop)
        self.assertEqual(hello["result"]["contract_version"], "1.0")
        health, stop = dispatch(request("uaw.health"))
        self.assertFalse(stop)
        self.assertEqual(health["result"]["status"], "ok")

    def test_unknown_method_and_invalid_params_stay_well_formed(self):
        response, _ = dispatch(request("uaw.missing"))
        self.assertEqual(response["error"]["code"], -32601)
        malformed = request("uaw.health")
        malformed["params"] = {"unexpected": True}
        response, _ = dispatch(malformed)
        self.assertEqual(response["error"]["code"], -32602)

    def test_batch_and_version_are_rejected(self):
        response, _ = dispatch([request("uaw.health")])
        self.assertEqual(response["error"]["code"], -32600)
        response, _ = dispatch(request("uaw.health", version="9.0"))
        self.assertEqual(response["error"]["code"], -32001)

    def test_request_with_extra_field_or_null_id_is_invalid(self):
        extra = request("uaw.health")
        extra["unexpected"] = True
        response, _ = dispatch(extra)
        self.assertEqual(response["error"]["code"], -32600)
        null_id = request("uaw.health")
        null_id["id"] = None
        response, _ = dispatch(null_id)
        self.assertEqual(response["error"]["code"], -32600)

    def test_shutdown_requests_exit(self):
        response, stop = dispatch(request("uaw.shutdown"))
        self.assertTrue(stop)
        self.assertTrue(response["result"]["accepted"])


class StreamTests(unittest.TestCase):
    def run_stream(self, payload: bytes):
        output = io.BytesIO()
        diagnostics = io.StringIO()
        code = serve(io.BytesIO(payload), output, diagnostics)
        return code, output.getvalue().splitlines(), diagnostics.getvalue()

    def test_malformed_json_is_reported_without_mixing_stderr(self):
        code, lines, diagnostics = self.run_stream(b"{broken}\n" + json.dumps(request("uaw.shutdown")).encode() + b"\n")
        self.assertEqual(code, 0)
        self.assertEqual(json.loads(lines[0])["error"]["code"], -32700)
        self.assertEqual(json.loads(lines[1])["result"], {"accepted": True})
        self.assertIn("ipc.invalid_json", diagnostics)

    def test_oversized_message_fails_predictably(self):
        code, lines, diagnostics = self.run_stream(b"x" * 70_000 + b"\n")
        self.assertEqual(code, 3)
        self.assertEqual(json.loads(lines[0])["error"]["code"], -32002)
        self.assertIn("ipc.message_too_large", diagnostics)

    def test_empty_eof_is_abnormal(self):
        code, lines, diagnostics = self.run_stream(b"")
        self.assertEqual(code, 2)
        self.assertEqual(lines, [])
        self.assertIn("ipc.eof", diagnostics)

    def test_request_values_are_not_written_to_diagnostics(self):
        secret = "TEST_SECRET_VALUE_DO_NOT_PRINT"
        bad = request("uaw.health")
        bad["params"]["contract_version"] = secret
        code, lines, diagnostics = self.run_stream(json.dumps(bad).encode() + b"\n")
        self.assertEqual(code, 2)
        self.assertEqual(json.loads(lines[0])["error"]["code"], -32001)
        self.assertNotIn(secret, diagnostics)


if __name__ == "__main__":
    unittest.main()
