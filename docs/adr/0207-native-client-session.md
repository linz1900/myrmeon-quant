# ADR 0207 · Register strategy slots on the existing native namespace

Accepted on 30 December 2026 UTC. Extends [ADR 0204](0204-paper-range-renewal.md) for opt-in synthetic Binance Spot and USD-M writers.

## Decision

A prefix change would break account identity. A highest observed order alone misses unconsumed reservations and lost attempts. Require a trusted exclusive bound from the closed synthetic peer and a matching Journal history. The [session owner](../../native/myrmeon-runtime/src/service/client_session/native.rs) validates static grants, opening allocations, generation, manifest and program before sealing the generation. Only durable, confirmed intervals enable allocation. On takeover retire the unused tail. A verified clean first legacy epoch can migrate without changing any decimal bytes.

Bind each slot in TAGGED_V1 to a book, version, generation and immutable activation digest. Allocate across all slots with one account cursor. Preflight a batch in memory and extend asynchronously. The [Core index](../../native/myrmeon-core/src/client_range.rs) returns candidates. A tag alone grants no posting, cancellation, claim or send authority. The original order and independent native identity remain necessary.

## Consequences

Reconciliation can reject a stale, incomplete, open or unsupported history before rotating ownership. A successful takeover remains subject to the original stop and fresh authorization policy. No fallback after rejection, truncation, wrapping or automatic retry. Static bindings avoid per-send Journal writes. A different adapter, longer prefix or dynamic contract lifecycle needs its own coverage and binding evidence. See [B1 and RV2](../../../plans/2.5.0/evidence/engine/11-native-tags.md).
