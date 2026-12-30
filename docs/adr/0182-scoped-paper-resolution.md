# ADR 0182 · Scope simulated PAPER claim settlement to one outcome and run

Accepted 29 December 2026 · T3, M06 and RV5. Related to [native receipt validation](0157-redemption-recovery.md).

## Decision

The original simulated resolution names a time, rate and evidence. The instrument exists only on the economic leg. Preserve that Backtest format and ID. In [component-plan Replay](../../native/myrmeon-runtime/src/backtest.rs), a PAPER settlement additionally requires the configured outcome instrument, Polymarket venue, matching base and pUSD collateral. Select the in-process strategy snapshot and restore boundary for this path. A direct switch of an old unscoped Backtest request to PAPER still fails. The no-execution comparison and native order projection cannot use this path.

Use the same cutoff, simulated IOC matching, reporting horizon and full-obligation checks in both modes. The driver adds the actual logical run and timeline to the PAPER observation before naming the settlement. The [Core](../../native/myrmeon-core/src/prediction_simulated_settlement.rs) rechecks these fields, instrument and amounts before application and replay. Its PAPER identifier has a separate namespace. A supplied result is never valid for Live or LiveControlled. The independent finalized-receipt and reservation paths are unchanged.

## Limits

The caller supplies a synthetic outcome. The driver cannot establish its truth or discover a winner. The experiment has one primary outcome, one owner and zero redemption fee. No new external order permission or managed Service settlement path. See [the comparisons](../../../plans/2.5.0/evidence/engine/t3-paper.md).
