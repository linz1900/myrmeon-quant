# ADR 0100 · Preserve observed generations across total database loss

28 December 2026 · Accepted for isolated synthetic covered sessions. Extends [ADR 0099](0099-covered-epoch-reconciliation.md).

## Problem

A newly created database can be empty even when the external account has four outstanding deliveries. A partial import can itself be internally consistent. Starting simulation at either point would lose the original obligations and could reuse reserved funds. Reissuing old transitions under the current generation would also change their economic identities.

## Decision

An [import plan](../../native/myrmeon-core/src/delivery/matching/journal/custody.rs) first verifies every archived event and the terminal account statement against the independently pinned boundary. It accepts only a destination that matches the original history exactly from its beginning. Return a bounded slice of the original envelopes, stopping before the next epoch. Do not synthesize an order, trade or delivery from a final balance. No old sequence or causal reference changes. A fully copied archive yields an empty batch.

Each [import process](../../native/myrmeon-runtime/src/local_depth/dated_pg/epochs/replacement.rs) reads the durable destination in a fresh snapshot and checks the observed head before appending. Recovery after a lost acknowledgement starts with another observed prefix. Never advance by the length of the last attempted batch. A partial prefix cannot expose a reconciled account. A verified complete prefix permits another inspection. Only after the surviving [observer](../../../plans/2.5.0/harness/epoch_pg.py) independently checks the replacement database may the guarded parent release a new simulated producer.

## Consequences and alternatives

Reprocessing a bounded archive costs more than accepting a local watermark. It detects damage in a later generation before exposing an earlier batch. A checkpoint alone cannot stand in for the absent order history. The observer must actually retain the verified old bytes across the loss. A fresh simulation or a hash generated beside a replacement file cannot take its place.

The hook for a lost Journal reply and the file handoff are test facilities. A real service would need independent durable custody, account-wide evidence, admission fencing and a separate activation decision. The local process barrier cannot establish these. Revisit before generalizing to a shared production database, empty generations, out-of-order history, rollover or a product migration.

## Verification

[Combined loss evidence](../../../plans/2.5.0/evidence/engine/reentry.md) · [Procedure](../../TESTING.md#restore-covered-generations-after-database-loss)
