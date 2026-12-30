# ADR 0099 · Reconcile a covered simulation across writer epochs

28 December 2026 · Accepted for the private, opt-in synthetic Journal only. Extends [ADR 0098](0098-dated-delivery-journal.md). Its original single-epoch APIs remain strict.

## Problem

One input can discharge four earlier obligations. A producer may die or lose the Journal before learning that its append committed. The next reader needs the original epoch boundaries as well as the resulting account evidence. Reusing a sequence under another epoch, substituting an incomplete account statement or allowing two writers to consume the same next sequence could change entitlement to the same cash.

## Decision

Keep the existing V1 experimental event envelope and absolute source sequence. Permit subsequent contiguous positive generations only through the new [reconciliation interface](../../native/myrmeon-core/src/delivery/matching/journal/custody.rs). Each observed epoch must contain at least one event. Event identity still includes the epoch. The causal reference crosses epochs and the economic clock, source prefix and financial revision continue. The one-epoch reader continues to reconstruct every row as epoch one, rejecting later generations. Application builds cannot append this experimental type.

An independent custodian supplies a pinned input, absolute end, terminal generation and digest of the complete ordered history with a scope-bound account statement. The [synthetic witness](../../../plans/2.5.0/harness/epoch_pg.py) precomputes expected digests outside the Rust process. It then verifies each observed database prefix before publishing that cut. Reconstruction binds the native venue, wallet and mode, complete coverage from the first row, orders including rejected and unfilled intents, fills, fees, pending pairs, realized sales and allocated ledger. No evidence match can substitute for execution authority.

The [guarded owner](../../native/myrmeon-runtime/src/local_depth/dated_pg/epochs.rs) also checks the physical row counts and all per-epoch watermarks in one read-only repeatable snapshot. A missing, additional, truncated or disputed observation blocks the whole tested pool. No correction or release is inferred. A successful comparison yields a report and supports only explicitly requested simulation of a later suffix under the same or next generation. A newly launched producer verifies its predecessor again before sending the simulation batch. The Journal serializes stream updates. After an unknown outcome, verify the durable rows before retrying the identical Journal message. A new order or economic event is never issued as a retry.

## Consequences and limits

The immutable per-input convention avoids moving any historical fact to the latest generation. The conservative coverage rule withholds all progress in this one pool on disagreement. A wider system needs evidence adapters that can independently prove narrower scopes, delayed fees, partial coverage, open ownership and the bounds of a disputed claim. Repeated or similar reports cannot substitute for such proof.

The fault hook is compiled only into the doubly gated library test and requires an explicit gate in the dedicated temporary Journal directory. Its purpose is to withhold a reply after the database commit and before the producer receives confirmation. The production protocol, Journal schema and trading defaults receive no new grant. Revisit before multiple independent funding authorities, empty-generation repair, an actual Worker restart, checkpoint migration or a production writer. Require [the wider recovery evidence](../../../plans/2.5.0/M-ENGINE.md#recovery-with-no-local-order-rows) first.

## Verification

[Epoch experiment](../../../plans/2.5.0/evidence/engine/epochs.md) · [Reproduction](../../TESTING.md#check-covered-writer-turnover)

[ADR 0100](0100-restore-covered-generations.md) defines the additional requirements for importing this observed history after whole-database loss.
