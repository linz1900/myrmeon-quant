# ADR 0164 · Spot inventory after a book transfer

Accepted for private development on 29 December 2026. Extends [ADR 0154](0154-spot-contract-settlements.md) for identifiable lots and charges.

## Decision

Use the original contract's verified buy fill keys at the order page's replay cut. Read open lots across books, preserving the cost and the unconsumed share of the entry fee as recorded by the ledger. Bound remaining quantities by original fills. Count outgoing and returning transfer legs across the original book boundary only. A repeat crossing counts again. A sale can remove the lot while its transfer history survives. Receiving an old lot gives the recipient no new purchase. Partial sums use checked fixed point and never combine unlike assets.

Keep the original fill movement and fee fields. Total recorded charges include a separate posted entry fee only when the original order and scoped fill both match. A matching wallet disclosure supplies no second debit. Keep a pending quote hold in reserves until posting. Display the shared book's outstanding settlement amounts separately. They do not prove that an individual contract owes that sum. Unlinked account expenses stay outside contract totals.

The [projection](../../native/myrmeon-runtime/src/history/contract_economics.rs) scans lots and transfer legs on demand for selected purchases. There is no change to trading, storage, authorization or recovery. The [reader](../../desktop/src/pages/lane/contractPage.ts) accepts old responses without these optional fields. When present it checks canonical amounts, duplicate assets, local quantity agreement, fee coverage and settlement flags. See [verification and cost limits](../../../plans/2.5.0/evidence/engine/origin-and-control.md).
