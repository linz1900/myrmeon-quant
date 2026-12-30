# ADR 0185 · Verify the original fixed USD-M book before linking order history


Accepted 29 December 2026 for private development.

An additional fixed USD-M strategy book records a reviewed grant generation and an activation digest. Its funding preview omits the allocation and grant IDs. An existing static strategy account has no manual-order index. Looking up the latest contract by strategy could display the wrong book after replacement.

Use the original review and activation under the recorded lane to recover both IDs. Match the activation digest, command, strategy, contract and both generations. Before requesting the Journal page, validate the original configuration and current registered lane. Require the original contract and matching economics on the orders page. Only offer the read-only link from the selected strategy receipt. Verify the selected order again against Service STATUS before displaying settlement. Withhold amounts when Journal history trails the Service.

Keep `FULL_USD_M_WALLET`, fixed books, the existing review workflow and the manual-order boundary. This lookup needs no new approval or trading permission. Lost or conflicting records cannot establish attribution. There is no migration or authority to resume. See the [controlled comparison](../../../plans/2.5.0/evidence/engine/perp-receipt.md).
