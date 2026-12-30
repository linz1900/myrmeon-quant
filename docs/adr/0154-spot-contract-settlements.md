# ADR 0154 · Spot settlement by original contract

29 December 2026 · Accepted in private development · Extends [ADR 0140](0140-contract-history.md)

[ADR 0164](0164-spot-origin.md) extends the original attribution boundary for traceable transfers and charges.

## Decision

A replacement may use the same strategy and allocation. Account balances and the latest strategy totals cannot establish which contract paid for a lot. Use the verified original activation and order set at one Journal revision. For contract-scoped Spot order pages, the [native reader](../../native/myrmeon-runtime/src/history/contract_economics.rs) joins scoped trade identities and original order references to recorded settlements. Aggregate checked amounts by asset across the complete selection before pagination. Reject conflicting or missing settlements. Sales use recorded net proceeds. Their cash effect belongs to the selling contract even when FIFO consumes an earlier contract's lots.

Report remaining quantities only for surviving lots in this strategy book that reference an original buy. Show fill charges and reserved assets separately. The presence of shared settlement debt is a book warning. Leave shared funds, other charges and transfers unallocated. Do not relabel manual or external activity.

The [desktop](../../desktop/src/pages/lane/contractPage.ts) accepts earlier responses without this optional field. Verify scope, precision, stable page totals and the selected order against its separately observed status before displaying the summary. A later sale elsewhere in the book can change holdings while this order remains unchanged. Require the order page to cover the Service durable prefix and any reported economic sequence. A missing comparison calls for a refresh. The summary is read-only and adds no Journal event, checkpoint revision or send authority.

[ADR 0158](0158-terminal-contract-status.md) defines the selected read after a managed order leaves the open-order index.

## Cost and evidence

The projection scans the selected fills, Journal and lots at each order-page read. Admission and execution do no extra work. Reconsider indexing if long histories make that cost unacceptable. Extending attribution to transferred lots, later charges or other products needs an independent ownership link and compatible history readers.

[Two versions](../../../plans/2.5.0/evidence/engine/contract-spot-history.md) covered late fills, FIFO, a successor sale fee and six fresh PostgreSQL reads in a debug window. The window used synthetic status. A separate [embedded debug window](../../../plans/2.5.0/evidence/engine/contract-spot-history.md#embedded-window-and-history-freshness) verified stale history and refresh with synthetic status. The same host read one active contract from a running Service. Replaced contracts against that Service and a rebuilt optimized product remain open.
