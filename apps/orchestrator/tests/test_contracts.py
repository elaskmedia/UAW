import json
import pathlib
import unittest


ROOT = pathlib.Path(__file__).resolve().parents[3]
CONTRACTS = ROOT / "contracts" / "p0"


class ContractSchemaTests(unittest.TestCase):
    def test_all_schemas_are_machine_readable(self):
        files = sorted(CONTRACTS.glob("*.schema.json"))
        self.assertGreaterEqual(len(files), 6)
        for path in files:
            parsed = json.loads(path.read_text(encoding="utf-8"))
            self.assertEqual(parsed["$schema"], "https://json-schema.org/draft/2020-12/schema", path.name)
            self.assertIn("$id", parsed, path.name)

    def test_request_schema_uses_only_three_p0_methods(self):
        schema = json.loads((CONTRACTS / "request.schema.json").read_text(encoding="utf-8"))
        self.assertEqual(
            schema["properties"]["method"]["enum"],
            ["uaw.hello", "uaw.health", "uaw.shutdown"],
        )


if __name__ == "__main__":
    unittest.main()
