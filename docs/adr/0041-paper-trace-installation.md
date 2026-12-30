# ADR 0041 · PAPER trace ownership across reinstallation

Accepted for private development on 26 December 2026. Installed recovery and release remain unverified.

## Problem

A strategy version and validation digest may recur after another version runs. The sequence A, B, A, C can put two installations of A under the same validation directory and logical run. A process ID changes on restart and cannot prove installation identity. Appending both histories to one file can misattribute an older decision even if the row's strategy and logical run match.

## Decision

The [Service](../../native/myrmeon-runtime/src/service_lifecycle.rs) selects a registered installation before resolving or launching a managed PAPER trace. A new installation records `trace_layout=INSTALLATION_V1`. Its relative file is `<validation_digest>/decisions/<install_id>/worker-trace.jsonl`. The installation identifier comes from the Service record. The current matching installation takes precedence over history. An ambiguous historical version is unavailable.

A verified older installation with no marker can use the former file only if its validation directory is unambiguous among legacy installations. Keep the file in place. Do not infer a split from a process ID, timestamp or version label. Inability to attribute diagnostic data cannot grant or revoke economic authority. The [reader](../../mcp/myrmeon_paper_trace.py) binds the resolved path to the selected layout, requires a matching envelope for new records and exposes limited coverage on skipped or incomplete input. The two known pre-envelope shapes supply installation evidence only in the legacy layout.

## Consequences and alternatives

Adding only a run field would not distinguish repeated installations during one run. Rewriting old trace files could move evidence to the wrong installation. A directory per installation keeps the existing row format and allows append after restart of the same installation. It requires matching Service and reader releases. Previously unbound pages can become unavailable. Trace rows remain diagnostics and cannot replace Journal events or checkpoint proof.

## Verification and reconsideration

See [PAPER decision checks](../../../plans/2.5.0/evidence/phase5/desktop-evidence.md#paper-trace-contract). Revisit if a durable, unique per-record installation identity becomes available or if a migration can prove historical boundaries. Test current and historical selection, missing metadata, repeated installations, malformed evidence and stale file paths before widening compatibility.
