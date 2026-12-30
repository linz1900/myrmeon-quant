# ADR 0153 · Retain transaction identities for a closed prediction fixture

Accepted 29 December 2026. Extends [ADR 0144](0144-prediction-log-comparison.md).

## Decision

Two otherwise complete index reads can omit the same execution after loss of the original order. For the closed loopback comparison, a trusted test parent records the original transaction hash and canonical receipt digest before terminating the Service. The dedicated `controlled-claim-custody` feature requires that parent input on each controlled history scan. The launcher supplies `MYRMEON_RV1_CLAIM_RECEIPTS` with a versioned account, funding wallet and list of original commitments. Bound the document to 24,576 bytes and the union to 128 distinct transactions. Reject empty, duplicate, malformed, missing or differently scoped commitments.

[Recovery](../../native/myrmeon-runtime/src/polymarket/recovery_history.rs) adds original transactions to discovery even when both indexes are empty. Query each unique transaction, require the original digest and verify the actual receipt, canonical block, finalized range, wallet and registered exchange. Require wallet fill evidence for each transaction. A newly discovered transaction outside the closed set also fails the comparison. The parent supplies no ownership or amounts to the ledger. Keep the existing comparison of both indexes, the unresolved external fill and the independent refusal on disagreement.

## Limits

Scanning more pages from the same indexes cannot repair a consistent omission. The independent parent retains an earlier observation of the synthetic peer. It cannot prove an execution unseen at capture or establish an open-ended history. The feature is disabled by default. Pair it only with a matching controlled fixture launcher. No new production RPC method, persistent schema, settlement, grant or trading capability is introduced. A broader source of independent receipts and finalized outcomes would require a separate review.

[Process evidence](../../../plans/2.5.0/evidence/engine/claim-custody.md)
