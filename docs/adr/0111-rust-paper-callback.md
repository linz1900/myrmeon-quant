# ADR 0111 · Reviewed Rust process for shared PAPER

28 December 2026 · Accepted for private controlled tests · Extends [ADR 0110](0110-interleaved-paper.md) and [ADR 0105](0105-paused-python-event-delivery.md)

## Decision

A common callback name and output do not establish that two programs can restore each other's private states. Keep one continuous control per language. Compare the verified economic results separately after checking each program, callback and installation.

- Use [the stateful SDK example](../../tools/research/rust-strategy/examples/paused_fill_count.rs) with the existing external process protocol. The callback reads only the supplied state and event. A report can update the ordered state but cannot produce an action. A later market input can observe the count. Reject missing state, regressing sequence, duplicate identity, malformed history and overflow.
- Limit [the managed recovery check](../../native/myrmeon-runtime/src/worker/paused_fills.rs) to the audited Windows executable, the exact event subscription, a three-fill threshold and the interleaved profile. Require the registered language, separate Rust callback policy, matching marker and binary digest, isolated profile under the disposable directory, original authority checks and verified account. The [launcher](../../native/myrmeon-runtime/src/python_worker.rs) hashes the actual executable and holds the file through Windows process creation. The Python host and source checks remain specific to Python.
- Keep the seven-row proof, five observed events, separate owner scopes and independent Service prediction. The test Service and both controlled features remain necessary. A staged executable, selector, account refresh or comparison file cannot grant trading authority.
- [Compare](../../tools/compare_paper_callbacks.py) the common manifest, orders, visible callback history, economic effects, market images and actions, and account. Preserve the program and callback pins as separate prerequisites. A reference for one language must be rejected by a recovery check for the other.

## Consequences

[ADR 0112](0112-paper-snapshot.md) adds the built-in comparison and checks a separate no-order before the sale. The two callback policies remain unchanged.

A digest supplied by the caller alone could admit an unreviewed executable. Here a changed build needs another review and explicit pins. The retained binary and source inventory support reproduction of this experiment. They do not establish deterministic builds, a sandbox or general support for external programs. Rust validates the complete supplied history on each call. Python's decision callback counts entries in a history already verified by the owner. Equivalence is limited to observed valid histories and individually tested errors. No serialization migration or default Service behavior changes. See [procedure](../../TESTING.md#compare-a-managed-rust-process) and [evidence](../../../plans/2.5.0/evidence/engine/rust-fills.md).
