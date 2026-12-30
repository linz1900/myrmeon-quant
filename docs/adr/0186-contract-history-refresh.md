# ADR 0186 · Reopen a changed history section after an explicit refresh


Accepted 29 December 2026 for private development. Extends [ADR 0185](0185-static-perpetual-receipts.md) and applies to the shared original order view.

The first orders page fixes the stream, strategy version, durable prefix, event digest and financial revision. A stopped send gate can coexist with new Journal events. An unconditional reset to Orders on refresh can make a different section unreachable when every switch sees a new prefix.

Preserve the existing refusal to mix observations. When the first page of Fills or Decisions advances in the same stream and strategy version with no decline in financial revision, withhold its contents. Offer the existing refresh action. Re-read the receipt and selected Service order and start the requested section from its first page. Require the newly observed anchor or a later compatible one and coverage of the Service cursors. Carry no previous rows, balances, fees, totals or continuation into that page. A changed stream, equal prefix with a different digest, regression or changed continuation is outside this exception.

This affects only read-only presentation and the existing STATUS and HISTORY queries. See [the running USD-M comparison](../../../plans/2.5.0/evidence/engine/perp-receipt.md#running-service-and-moving-history).
