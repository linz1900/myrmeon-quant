# ADR 0087 · Inspect local cash sources and retain simulated responses

Accepted on 28 December 2026 for the private BTC/USD experiment. The extension contract remains provisional.

[ADR 0092](0092-bounded-local-cash-extension.md) later froze the bounded cash input contract. The original observation limits and evidence below describe the pilot.

## Context

A second cash venue can use the same ticker with a different listing, another price grid and a different charging rule. An observed book can be valid for research after its execution deadline. Two orders can have identical economics and still belong to different strategies. The [historical identity decision](0084-read-only-listing-and-recovery.md) and [controlled custody decision](0085-controlled-spot-custody.md) apply.

## Decision

The [local adapter](../../native/myrmeon-runtime/src/local_depth.rs) validates a complete finite batch before publication. Select the source role independently of its rows. Resolve the native code at occurrence and at availability under the same known revision. Reject gaps, duplicate occurrences, epoch changes, crossed or invalid depth and incompatible bindings. Freshness for a local executable cut runs from occurrence. An observation can still describe an older sample.

The [inspection reader](../../native/myrmeon-runtime/src/local_depth/inspect.rs) accepts one byte-pinned envelope through standard input. It reports the resolved revision, binding, adapter capability, visible spreads and effective operation `OBSERVE`. No file, credential, account, callback or dispatch target comes from the envelope. This input pin identifies bytes. It cannot authenticate the data supplier. Only the separate local simulation fixture can submit to the in-process cash simulator.

The [placement reader](../../native/myrmeon-runtime/src/local_depth/placement.rs) compares the restored pre-reply admission, exact approved order, historical rule digest and complete simulator response with the original commitment retained by the simulator owner. The earlier unclaimed observations must agree with that response. Missing independent proof or native acceptance leaves the observation external. A contradiction blocks attribution. A match establishes a narrow origin for review. It cannot reinstate a lease or prove statement completeness. Posting and deduplication remain with EconomicCore.

## Consequences

Inspection cannot be used as a backtest result. The two adapter traits consume the same finite source. No streaming continuity, fee correction, later market phase, client parity or new persistent authority follows. The local witness assumes a surviving simulator parent. The full order-loss and Worker cases remain open. No generic fallback for unsupported products, second ledger or new writable Journal version is introduced.

[Verification and limitations](../../../plans/2.5.0/evidence/engine/spot.md) · [Test procedure](../../TESTING.md#local-cash-depth-and-interrupted-simulation)
