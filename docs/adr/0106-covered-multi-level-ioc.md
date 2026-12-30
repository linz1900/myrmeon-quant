# ADR 0106 · Multi-level IOC execution in covered simulations

28 December 2026 · Accepted for private synthetic BACKTEST and PAPER · Extends [ADR 0095](0095-covered-arrival-and-depth.md). [ADR 0196](0196-adverse-tick-slippage.md) adds explicit adverse ticks while preserving these original models.

## Problem

A single funded IOC can reach several prices. Applying the one-price delivery operation independently to each execution would rebind the fee rule and repeatedly charge an order minimum. Treating all prices as one average would lose individual native identities, FIFO cost and quote rounding. A second wallet for the new matcher would bypass holds already committed to a sibling or another product.

## Decision

Select `levels-ioc/1` explicitly within the finite `local-covered-session/1` input. Preserve `top-ioc/1` and its original report and fee behavior. Both paths share [the existing order queue and depth](../../native/myrmeon-core/src/delivery/matching.rs), the same [covered delivery owner](../../native/myrmeon-core/src/delivery.rs), DomainLedger, calendar and valuation. No instrument or venue name selects pricing. Only the new path accepts one through eight validated levels per side. It refuses a deeper book. Repeated absolute quantities cannot replenish consumed liquidity.

Bind one [fee order](../../native/myrmeon-core/src/fee_rules.rs) at admission. Its execution count is bounded by both supported depth and quantity in units of the listing step. For a buy, reserve the limit principal rounded up plus the conservative fee bound. If tick times step can contain a fraction of a quote atom, allow at most one additional atom per extra execution. A sell reserves only delivered inventory. Its limit is a price floor. Bind the fee basis using the largest representable execution price and require positive net proceeds on each actual sale. Arithmetic failure refuses the experiment.

A simulated trade key uses the order ID and execution ordinal. The existing delivery identity also binds mode, venue, wallet and listing. Apply the actual execution prices in order. Confirm only the incremental modeled quote fee on each execution. The existing delivery posts the money and attributes the lot fee once. Close the accumulator on full, partial, cancelled, expired eligibility or empty outcome. Keep per-fill commitments, the ordered delivery identities and the fee facts in the report. The owner checks the combined payables against the original hold. The complete transition must fit before it can be published. Reconstruct a prior prefix and compare its full result before processing additional inputs.

## Limits and reconsideration

Immediate confirmation is a property of this simulation. A delayed report, rebate, third-asset fee or correction after lot disposal needs separate accounting and evidence. There is one fee tier and no implicit switch from another product profile. One input can generate several deliveries. Retain the separate input, full report, experimental Journal and delivery capacity limits. The bounded simulation returns no partial result on error. The [tests](../../TESTING.md#multi-level-covered-execution) and [evidence](../../../plans/2.5.0/evidence/engine/levels.md) distinguish economic reconstruction from production authority or database recovery.
