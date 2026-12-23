# UAW P0 IPC contracts

These JSON Schema 2020-12 documents describe the minimal JSON-RPC 2.0 contract accepted in [ADR-010](../../docs/adr/ADR-010-minimal-p0-ipc-contract.md). The transport is UTF-8, one message per line, with no batch support in P0. Contract version `1.0` is carried in `params.contract_version` or `result.contract_version` as specified by each method.

The schemas define parameters and successful results only. JSON-RPC error envelopes use the standard codes from ADR-010. Production secrets are not part of P0 and must never be added to these payloads.

