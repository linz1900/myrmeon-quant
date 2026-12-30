# ADR 0119 · Reuse native cash rules across immediate and dated delivery

Accepted 28 December 2026 for private PAPER and BACKTEST. Extends [ADR 0116](0116-local-cash-stream.md) and the [funded matching contract](../../../plans/2.5.0/evidence/engine/matching.md).

## Decision

Split native rule evaluation and sizing from the construction of a Spot action in the [native engine](../../native/myrmeon-core/src/strategy.rs). The original Spot path still builds its own action. A [covered binding](../../native/myrmeon-core/src/delivery/matching/program.rs) uses the common side, limit and quantity with explicit market terms. The input is a new closed schema. It accepts books and clock changes only. No caller supplies an order. Keep the original session format unchanged.

One strategy can observe several listings. Each strategy and listing pair has independent indicators and shares that strategy's funded assets. Call the native rule on each eligible visible book of the listing. Round size down to the declared step, check the order limit and use normal covered admission. Reserve in binding order before matching simultaneous arrivals against one pool. Queue ties use the input index and binding slot. A fill changes economic position at trade time. Only delivered free assets may fund the next action. A queued sale remains exposure until filled. Use the same [delivery calculation](../../native/myrmeon-core/src/delivery.rs) as portfolio valuation.

Bind the program, units, ordering and risk terms to the session. Reconstruct the full prior projection including decisions and states before continuing. The optional local Journal records the visible source, economic effects and report digest. A fresh database needs independently retained evidence.

[ADR 0120](0120-incremental-covered-programs.md) extends this decision with incremental input, listing calendars and an optional second program version. The following limits describe the original version.

## Limits

One native best-price rule per binding, up to 32 bindings and 512 decisions. No live route, dynamic callbacks, reported fees or unsupported order types. The finite input is known to the runner. Strategy evaluation consumes the current state and visible book only. The shared code does not imply identical settlement, admission or managed Worker protocols. A previous reader rejects the new schema. Keep its original configuration and evidence for rollback.

[Operator guide](../../LOCAL-CASH.md#run-one-program-on-several-markets) · [Measured scope](../../../plans/2.5.0/evidence/engine/program.md)
