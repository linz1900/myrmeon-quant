# ADR 0121 · Isolated program Worker

28 December 2026 · Accepted for private Windows PAPER and BACKTEST. Extends [ADR 0120](0120-incremental-covered-programs.md).

## Decision

The legacy native route builds a Spot action. Representing a dated security or currency exchange as that action would lose its admission and delivery semantics. Use the existing native rule engine inside the strategy executable. Transfer unrounded intent through a separate [local protocol](../../native/myrmeon-core/src/delivery/matching/program/peer.rs). Keep the only authoritative ledger, calendar, execution pool and risk checks in the owner.

After checking the header and any retained history, send the binding definitions, source identity, horizon, prefix and reconstructed private states to a [pinned sibling process](../../native/myrmeon-runtime/src/worker/covered.rs). The install excludes events and account allocations. One frame carries the current cut and individual account views for the affected bindings. A clock carries neither a cut nor a view. The Worker observes its own indicators, applies warmup and returns proposals. One process runs all bindings in the experiment, so state separation is logical.

The owner independently reconstructs the exact expected response and consumes the checked peer sizes. Admission returns ordered outcomes. The Worker acknowledges the receipt with updated state digests. An observation, proposal, receipt and acknowledgement form a digest chain. Only a successful exchange permits a cursor. The last step additionally requires a clean close. No retry through an inline fallback. A deliberate restart reconstructs earlier inputs locally and installs the resulting states. Only subsequent frames cross the process boundary.

The opt-in [Journal](../../native/myrmeon-core/src/delivery/matching/journal/incremental.rs) can bind a fresh peer for one new frame after checking every retained row. Preserve existing projections and witness checks. The process test additionally retains peer markers. An economic cursor alone cannot prove a Worker participated or that a particular executable handled history.

[ADR 0122](0122-covered-paper-pause.md) adds a separate controlled Service owner for these peers. The original inline and child profiles remain unchanged.

## Limits

Replay verifies the same native rules twice, trading throughput for deterministic checking. The Worker runs built-in bounded programs only. Its acknowledgement covers the admission disposition and private state. Economic durability needs the separate Journal commit. The stdio profile cannot start an external route or grant permission. Keep Service tickets, managed checkpoints, authorization and independent source custody as separate requirements.

[Tests and limits](../../../plans/2.5.0/evidence/engine/program-worker.md) · [Procedure](../../TESTING.md#isolated-program-worker)
