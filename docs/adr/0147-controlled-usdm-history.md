# ADR 0147 · Discover missing USD-M executions on a closed fixture

Accepted 28 December 2026 for isolated LIVE_CONTROLLED accounts only. Extends [wallet funding evidence](0137-wallet-funding-history.md).

## Problem

Position and cash differences can establish that a local Journal is incomplete. They cannot identify the missing execution. A contract that has already closed may leave no position at all. Per-order requests derived exclusively from local obligations cannot find an absent order.

## Decision

Use a separate Runtime feature, `controlled-usdm-history`, behind the existing non-live controlled Binance recovery boundary. The synthetic account statement commits to a finite list of symbols and two canonical page digests per symbol. Collect order and trade arrays by symbol without a local order number. Include flat symbols and require every configured symbol. Read working orders and conditional orders. Re-read the account and reject any changed statement. Reject an empty or duplicate catalog, incomplete page, digest conflict or working order. Support at most 32 symbols and fewer than 1,000 rows per page for this private contract.

Compare by the configured account, venue and product, instrument, native order ID and symbol-scoped trade ID. Check the client ID only after identity has been established. Compare the local approved LIMIT, IOC, BOTH terms, reduction flag, state, execution quantities, prices, native occurrence when retained, fee and fee asset. If startup also has active per-order observations, preserve that separate evidence and mark the historical comparison unverified. It cannot safely join newly discovered bindings against the pre-apply ledger.

An unowned terminal row stays EXTERNAL. Preserve its symbol and native IDs in the recovery report. A conflict yields UNVERIFIED for the scan. Both results add a collection issue that blocks reconciliation. The check never installs, cancels, adopts or replays an order. An exact comparison adds no permission. Existing account reconciliation, stopped state, funding coverage and reverse inventory requirements continue to apply.

[ADR 0151](0151-controlled-usdm-execution-custody.md) adds a mandatory parent commitment for subsequent controlled builds. The following limits describe this original decision.

## Limits

The manifest is a local fixture extension. The same peer supplies pages and the statement. Their agreement cannot exclude a consistent omission from both when no local record survives. The protocol does not establish venue-wide completeness, independent custody, hedge margin support or liquidation behavior. Do not enable it against an external account. No production route, credential or default feature changed.

[Process evidence](../../../plans/2.5.0/evidence/engine/usdm-history.md) · [Procedure](../../TESTING.md#controlled-usd-m-history-comparison)
