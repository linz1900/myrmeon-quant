# ADR 0049 · Preserve the fee bound while a Spot order is missing

Accepted for controlled development on 27 December 2026. Extends [ADR 0045](0045-spot-order-reserves.md) through [ADR 0048](0048-empty-spot-writer.md).

## Decision

Keep the native order's last verified fee, price, quantity and observation time as historical evidence. For a priced order carried into a later cut, compute the fee required by its original debit terms and the highest applicable rate observed during its absence. Include the configured rate and valid maker and taker rates in both wallet samples. Count only fees charged to the debit asset. Keep the local ledger and native lock overlap calculation separate.

[Core](../../native/myrmeon-core/src/spot_inventory.rs) records the projection rule `MISSING_FEE_PEAK_V1` and binds a map of native identities to rate floors into the projection digest. A complete, current observation of the order can replace that floor. A cheaper wallet, a stale page or an incomplete scan cannot. Missing or conflicting evidence continues to prevent account admission. This is a diagnostic estimate of an open obligation. It does not book a new fee or trade.

## Compatibility and evidence

Keep unmarked records on their original calculation. After the rule enters a chain, reject a downgrade. A legacy snapshot cannot establish all intervening fee changes. Use the latest known wallet as a minimum, mark the history unverified and withhold the current estimate until fresh complete evidence. An upgraded reader is required for the new record. No production activation or automatic migration is implied.

The [fee and collateral checks](../../../plans/2.5.0/evidence/phase3/resource-fence.md#fee-increases-during-absence) demonstrate a previously hidden deficit. [The tests](../../native/myrmeon-core/src/spot_inventory_tests.rs) retain a pre-change projection digest and compare replay and restored images. The [three-book checks](../../native/myrmeon-runtime/src/service/rc4_books.rs) keep independent placement disabled pending complete execution and first-write evidence.
