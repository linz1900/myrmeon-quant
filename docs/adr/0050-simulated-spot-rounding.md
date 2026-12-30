# ADR 0050 · Allocate simulated Spot consideration across fills

Accepted for development on 27 December 2026. Refines [ADR 0001](0001-fixed-point-precision.md) and [ADR 0018](0018-market-fees.md) for ordinary simulated Spot fills.

## Problem

A multi-level buy could lose a unit of principal in the simulator, accumulate an extra unit of debt in Core and overcharge the fee. A sale could then fail despite sufficient original funding. [Two exact examples](../../../plans/2.5.0/evidence/phase6/replay.md#spot-rounding) reproduced the discrepancy.

## Decision

Use a single cumulative calculation for each simulated Spot order without a buy budget. Sum exact price times quantity products at 16 decimal places. Convert the cumulative principal to eight decimal places, rounding up for buys and down for sells. Round cumulative quote fees up from the exact product sum at the configured rate. For base fees use the cumulative quantity. Allocate the difference from the preceding rounded totals to each fill. Preserve the positive executable quantity and consideration checks.

[Paper simulation](../../native/myrmeon-core/src/simulation.rs) and [scheduled Replay](../../native/myrmeon-runtime/src/backtest_execution.rs) carry that fill's principal in `gross_quote`. Core checks it against the earlier order fills. A Paper venue can charge less than the registered ceiling. Check its cumulative fee against that ceiling. Backtest uses the configured rate. Keep native trading, budgeted orders, prediction markets and perpetual settlement on their existing paths.

## Compatibility

Retain replay of simulated orders whose fills all omit the amount. Reject mixing old and explicit consideration within the same simulated order. A wholly legacy-shaped sequence is still interpreted by the legacy calculation. This preserves old evidence but cannot identify an omitted amount on a first legacy-shaped fill. Updated writers and readers must be deployed together. Do not treat a successful synthetic run as an installation or upgrade test.

Reconstructing prefix totals from previous fills adds work on highly fragmented orders. Large-depth performance and packaging remain open. See [the Core controls](../../native/myrmeon-core/src/simulation_rounding_tests.rs) and [scheduled checks](../../native/myrmeon-runtime/tests/replay_scheduled_execution.rs).
