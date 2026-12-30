# ADR 0133 · Require continuity in perpetual funding history

28 December 2026 · Accepted for the private Economic Core

## Context

The balance of a shared margin wallet can stay constant while a credit to one strategy offsets a debit to another. When the next statement drops both payments and includes two new transaction IDs for the same amounts, wallet equality alone cannot establish whether the history is complete. A prior wallet observation may have recorded either payment before the native funding query.

## Decision

Each new USD-M funding observation carries `funding_coverage` set to `native-overlap/1`. The [Core](../../native/myrmeon-core/src/account_observations.rs) checks the inclusive requested window. Each previously booked funding payment in that interval must appear with its original key. The original payment can come from the wallet observer or a native poll. Refuse a missing key, duplicate key, noncanonical native ID, malformed explicit owner or changed payment terms. Preserve the existing wallet, scope and unique owner checks. A rejected poll cannot post a staged payment, advance the cutoff or renew a proof.

A wallet statement with a malformed explicit funding owner marks the entire payment key disputed, even when another copy omits the owner. While a perpetual account has unresolved observations, the [realized performance view](../../native/myrmeon-core/src/performance.rs) reports `PARTIAL` and `PERP_ACCOUNT_RECONCILIATION_PENDING`. It withholds net profit. Readers can still inspect independently known gross trading results, fees and signed cash actually posted. Public rates do not post money.

## Compatibility and boundaries

Replay applies the declared rule to new observations. Historical unmarked events retain their prior posting rules. No past payment or checkpoint is rewritten. Unknown coverage versions fail replay. The new check scans retained settlements. It cannot establish that an event never observed by either reader exists, or prove the source's entire history. If the adapter cannot supply the known identity within the requested window, preserve the discrepancy. Do not match a payment by amount or time.

Failure of a native poll does not erase the last valid cutoff or convert a polling error into a wallet statement. Existing proof expiry and economic sequence checks still apply. A recorded wallet discrepancy is a distinct input. See [the controlled regressions](../../../plans/2.5.0/evidence/engine/perpetual-and-claims.md).
