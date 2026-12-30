# ADR 0196 · Price a covered IOC with adverse ticks

Accepted 29 December 2026 for local synthetic BACKTEST and PAPER. Extends [ADR 0106](0106-covered-multi-level-ioc.md).

## Context

A delay can change the reachable depth, the winning order and execution price together. An experiment also needs to isolate execution cost while retaining the same visible inputs, decisions, calendar, competing reservations and arrival times. Editing the tape would change what the strategy saw.

## Decision

Use an explicit model object with schema `levels-ioc/2` and a required nonnegative integer `slippage_ticks` fitting a 32-bit unsigned value. The [matching session](../../native/myrmeon-core/src/delivery/matching.rs) includes this object in the original schedule digest. Existing string models keep their prior interpretation. The reported-fee program and the registered catalog retain their own contracts.

Match the remaining displayed levels in price order under the existing limit. For each candidate add the tick cost on a buy or subtract it on a sale. Use the listing tick and wide integer arithmetic. Stop at the first shifted level that violates the limit or rounds below one quote atom. Preserve the existing prohibition on matches whose displayed value is already below one atom. Publish only the accepted prefix. Release unused holds and charge the existing fee policy against the execution price. Deplete the original displayed level only. Expose that price and the selected tick count on the corresponding simulation fill.

## Consequences

The new trade identity includes the selected model through the schedule and captures the adjusted economics. A zero-tick experiment can reproduce old cash flows while retaining a distinct identity. A prior result cannot be reused under different terms. One price step is a scenario assumption. It is neither a forecast of real venue behavior nor a change to trading approvals.

See [the Replay guide](../../LOCAL-CASH.md#model-adverse-slippage) and [the limit and settlement regressions](../../native/myrmeon-core/tests/levels/slippage.rs).
