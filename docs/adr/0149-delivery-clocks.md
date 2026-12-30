# ADR 0149 · Delivery after a frozen market cut

Accepted on 29 December 2026 for local simulation. Extends [ADR 0148](0148-registered-snapshots.md).

## Context

A fresh observation may produce a fill whose value date is later than the final book. Moving the observation cutoff could expose new quotes and trigger a decision. Counting subsequent settlement checks against the original tape limit can leave a full tape unable to post its last obligation.

## Decision

Recheck the original scoped capabilities and regenerate the exact dated strategy using the frozen input. Before adding any clock, require pending deliveries and no queued arrival. The [core](../../native/myrmeon-core/src/delivery/matching/catalog.rs) replays the historical clocks and verifies the complete previous report against an independently retained digest. It uses the existing CLOCK transition with no external Worker. A repeated final time returns the same report. A new time must increase and the history must still have an outstanding obligation.

Preserve the initial program digest. After the first clock, use the canonical digest of a local-delivery-clocks/1 document with program and clocks_ns fields as the input identity. Extend the ordinary event prefix once per actual clock. The original program keeps its 1 MiB and 1,024-event bounds. A separate list allows 1,023 increasing times. Refuse a last slot that leaves any delivery pending. A rejected request publishes no new prefix.

## Limits

This is isolated recomputation. The caller retains the trusted selection, previous digest and clock history. There is no external high-water mark, durable claim, automatic scheduling, fresh trading permission or guarantee against choosing a different historical branch. A pending arrival needs an execution path with actual market evidence. See [the comparisons](../../../plans/2.5.0/evidence/engine/dataset-delivery.md).
