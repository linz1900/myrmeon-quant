# ADR 0209 · Preserve independent evidence across registration, sale and PAPER recovery

Accepted on 30 December 2026 UTC. Extends [0206](0206-controlled-spot-isolation.md), [0207](0207-native-client-session.md) and [0208](0208-reviewed-paper-events.md). Their legacy profiles remain readable.

[0210](0210-independent-spot-limits.md) extends the native placement decision with bounded same-pair and cross-pair limits. The historical proof formats remain readable.

## Problem

A local history count cannot establish native coverage. A database snapshot can omit both a used range and its matching epoch. Replaying a callback can repeat a financial effect or trust an unreviewed state. Each case needs an independently checkable boundary before any fresh order.

## Decisions

1. Require original account evidence and bounded signed history for the native route. [Portfolio reconciliation](../../native/myrmeon-core/src/independent_portfolio.rs) conserves cash, lots, transfers and actual fees. Keep every unresolved reserve and charge unmatched exposure against spare resources. A single continuous Spot sale requires new evidence at admission and a current permit through the first write. Do not assign ambiguous orders by similarity.
2. Keep the namespace. Bind every range to immutable slots through the Journal. The [independent account record](../../native/myrmeon-runtime/src/binance/frontier.rs) advances only against its predecessor. Lose the tail on takeover. Visible orders alone cannot prove the ceiling. A tag can suggest a historical slot but carries no control authority. A fresh scoped approval remains specific to one strategy even when a sibling advanced the writer generation.
3. Pair a pinned Python or Rust process with a bounded deterministic transition. The [projection](../../native/myrmeon-runtime/src/worker/reviewed_events.rs) selects original observations and the Service reconciles checkpoints, overlaps and prior deliveries. Keep the original approval through holds and a proved zero-byte attempt. [Later callback checkpoints](../../native/myrmeon-runtime/src/paper_resume/unsent.rs) must follow the ordered Journal and matching session frames. A later first fee consumes the original hold once in the economic ledger. The callback has no posting authority.

## Trade-offs and verification

These decisions trade availability for verifiable history. Requiring independent original records rules out recovery from a sole stale snapshot. The one-second sale proof and bounded callback windows reject slow or incomplete cuts. An actual loss of the Service cannot substitute for a reviewed pause. Revisit these constraints with independently supported recovery evidence, compatibility tests and an explicit authority model. Arbitrary external effects remain outside the callback contract.

See [operating limits](../controlled-execution.md), [custom strategy recovery](../custom-strategies.md#recovering-a-user-defined-paper-strategy) and [joint evidence](../../../plans/2.5.0/evidence/engine/12-joint.md).
