# ADR 0024 · Preserve the scope of recovery evidence

26 December 2026 · Accepted for private development. Extends [ADR 0022](0022-session-evidence.md).

## Problem

A complete lookup of known orders cannot establish whether the account has other orders or whether its current balances can fund a new request. A restart may recover a personal GTC liability while lacking whole-account history. The Service used to describe this case as a completed venue reconciliation. The launcher and Service also disagreed about the bytes bound by an account witness pin.

## Decision

- Compute eligible recovery scope from the replayed prefix, including the original order types and prior account witness history. Never drop unresolved non-GTC orders to qualify for narrow recovery. Keep current resource checks, the writer's STOP, Journal durability and sending authority independent.
- Keep the original coverage of the signed order lookup, validation of account history and the independent venue inventory as separate observations. A verified Journal ACK confirms persistence only. A wallet refresh can supply current resources only. An empty lookup set certifies neither history nor venue inventory.
- Preserve a narrow decision through startup, corrections and subsequent status reads. Always carry `PERSONAL_LIABILITY_ONLY` and `current_resources_required=true` on that path. Retain the existing restore flag for compatibility. The flag alone gives no account, execution or funding authority.
- For newly prepared files the [launcher](../../release/runtime/Myrmeon.py) adds `account_witness_digest_format=RAW_BYTES_V1` with the SHA-256 of the exact file bytes. [Runtime](../../native/myrmeon-runtime/src/recovery.rs) hashes and parses a single UTF-8 read. The format tag belongs to the reviewed configuration. Preserve the existing canonical JSON digest of accepted content used in recovery approvals.
- Existing untagged runtime pins still require the canonical JSON digest. Older launcher input digests are checked as raw file pins when preparing a new lane. Never retry a failed pin under a different convention. A missing pinned file stays required. An unpinned, absent output path can remain reserved for an independent producer. Reject blank or padded paths, a pin without a path, unknown formats and a runtime format tag without a pin.
- Once selected, a file remains authoritative for that recovery attempt. A native account response cannot replace it or remove an error. Continue collecting independently verifiable order evidence even when account history is unavailable.

For native timelines the cutoff must cover durable order installation and transport, including a zero-fill OPEN. Use verified execution times and prior account cutoffs for later corrections. Keep the full logical clock for replay. A local correction cannot age its own evidence. Unrecognized evidence keeps the stricter local time. Preserve the observation ceiling and any later trade, terminal or activation floor. [ADR 0025](0025-order-identity.md) describes ambiguous identities, historical corrections and controls on independent monitoring.

## Alternatives and consequences

Inferring formats by trying both encodings would change the meaning of existing reviewed configurations. Treating a matching account balance as proof of history could release an unknown reservation. Rewriting old lane JSON would change its reviewed digest. None of these operations is part of migration. This design adds no storage operation to order dispatch.

[Validation](../../VALIDATION-2.5.0.md) covers immediate and delayed recovery confirmation and changed and missing file pins. Revisit the proof fields when a validated multi-page reverse scan can be joined to a verified account cut, or before enabling a new writer or compatibility boundary.
