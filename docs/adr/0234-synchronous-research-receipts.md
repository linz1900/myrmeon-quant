# ADR-0234 · Synchronous research receipts

Adopted in development on 2027-01-02. Extends [role discovery](0233-mcp-tool-audience.md).

Research eligibility says nothing about delivery. An inline analysis can finish before the reply while a recording can continue after the client exits. Inferring completion from a tool name or a successful transport response would confuse these cases.

The [registration group](../../mcp/myrmeon_mcp_policy.py) declares a common contract for additive synchronous research commands. The [dispatcher](../../mcp/myrmeon_mcp_server.py) captures the input digest before handler normalization and adds a [receipt](../../mcp/README.md#synchronous-research) only on success. Consumers verify these fields alongside any native identities and evidence. Existing handlers, capability enforcement and native artifacts are unchanged.

The extra hashing and JSON serialization are bounded by request and response sizes. The receipt neither authenticates an untrusted peer nor survives a lost reply as a separately searchable record. A failed multi-item operation may have written some artifacts. Never infer permission to resend. Keep service changes, recordings and asynchronous jobs on their own protocols. Revisit the design if callers need durable, independently queryable completion journals for these operations.

See [development validation](../../TESTING.md#tool-audience-validation).
