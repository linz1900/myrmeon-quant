# ADR 0173 · Contract history by product

Accepted 29 December 2026 for private development. Extends [ADR 0164](0164-spot-origin.md). The [native projection](../../native/myrmeon-runtime/src/history/contract_economics.rs) uses the same original ownership and Journal cut for all three products.

A prediction buy creates a claim lot. Later sales, transfers or redemption can reduce it. Show posted fill movements and fees separately from surviving original shares across books. Do not infer payouts or assign redemption receipts from the book balance. Perpetual fills record margin added and released, realized P&L before fees and actual charges in settlement currency. Report realized P&L less fees as the movement. Treating posted collateral as a loss would misstate results. Avoid attributing a shared position, funding or unrealized P&L to a contract.

The native result labels the product. The bridge compares the service domain and the desktop compares selected status at the existing coverage cut. Earlier replies without a product are Spot only. Personal and unassigned orders receive no inferred binding. This is a read-only response extension. Current execution eligibility, approval and Journal formats remain unchanged. Revisit shared result attribution only with durable ownership evidence. [Checks](../../../plans/2.5.0/evidence/engine/contract-ledger.md).
