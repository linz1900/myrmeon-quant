# ADR 0150 · Registered portfolios

Accepted for private simulation on 29 December 2026. Extends [0148](0148-registered-snapshots.md) and [0149](0149-delivery-clocks.md).

Adding the results of separate backtests can spend the same opening allocation more than once. Resolve the selected revisions, validate each profile and compile one ordered program in [Replay](../../native/myrmeon-runtime/src/local_depth/simulation/catalog/portfolio.rs). Retain each listing calendar. Require identical funding, source and cutoff. Restrict this first version to immediate arrivals and complete sequences starting at one. Use stable visibility order with the caller's declared member order for ties. Interleave distinct delivery clocks between books or beyond the cut.

[Core](../../native/myrmeon-core/src/delivery/matching/stream.rs) checks the joint calendar and decision limits before strategy execution. The [SDK](../../tools/research/myrmeon_datasets.py) checks active membership together in one catalog read before returning. Reordering, revising a member or changing mode requires a new selection. The selection digest identifies the requested inputs. The exported program digest identifies the exact Service fixture. Neither grants authority.

This keeps the existing program schema and historical readers. An exported program is a private snapshot. Later archive visibility changes cannot recall a copy. A durable owner requires its own reviews and evidence. See the [measured boundary](../../../plans/2.5.0/evidence/engine/registered-portfolio.md).
