# ADR 0183 · Verify both outcome identities during resolution

Accepted 29 December 2026 · T3, M06 and RV1 · Related to [receipt verification](0157-redemption-recovery.md). [Simulated settlement](0182-scoped-paper-resolution.md) has separate evidence.

## Problem

The [resolution reader](../../native/myrmeon-runtime/src/polymarket/positions.rs) used CTF payout weights by outcome index and wallet balances by token ID. Swapping the token IDs could keep a valid total and associate the payout with the other balance. The receipt path already checked the collateral and both collections. The PositionManager reader checked individual positions only for determined payouts and did not compare both condition IDs.

## Decision

Read the two CTF collection IDs for index sets 1 and 2 at the same canonical finalized block as the existing observation. Use the [same token comparison as the receipt](../../native/myrmeon-runtime/src/polymarket/ctf_redemption.rs) with the backing selected by the registered negative-risk flag. Reject incomplete or inconsistent pairs, missing collection data and disagreement with either registered token. Order the receipt queries and returned resolution rows by the outcome indices. For PositionManager, verify both positions and their common condition even while unresolved.

A zero denominator or absent PositionManager result on a valid pair leaves the outcome unresolved. A read failure cannot be reported as a zero payout. The inspection performs two additional read-only CTF calls. It adds no operator approval, financial posting or new transaction. The reverted receipt path still needs no historical payout call.

## Limits

The [controlled checks](../../../plans/2.5.0/evidence/engine/outcome-identity.md) use local contract replies. This validates the provider's responses against the selected market. It cannot establish the truth of that market's labels or substitute for a finalized payment.
