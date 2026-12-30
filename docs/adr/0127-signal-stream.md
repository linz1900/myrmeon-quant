# ADR 0127 · Interleaved reference and trading books

Accepted on 28 December 2026 for private local simulation. Extends [ADR 0096](0096-local-signal-and-account-revision.md) and [ADR 0116](0116-local-cash-stream.md).

## Decision

The single comparison in a finite signal run remains bound to its first target. Use a separate [stream contract](../../native/myrmeon-runtime/src/local_depth/simulation/stream/cross.rs) for successive observations. Pin the program, declared units, two origins, reference configuration, explicit target identity and one funded strategy before receiving books. The target selects the existing spot rules. A reference uses either the [session reader](../../native/myrmeon-core/src/local_series.rs) or the spot reader with an independent native symbol. Each reader checks its own identity, generation, continuity, revision, scope and deadline. Advance by visibility time, with frame order breaking ties.

A new reference replaces any unconsumed sample. The next target consumes that opportunity, even for a false comparison, closed session, stale value or risk refusal. No other target can consume it again. Derive amount and price from funded cash and the target book. Only target inputs advance the funded Worker, admission and simulator. A reference can change valuation coverage. If the last target bid expires while inventory remains, withhold mark, equity and profit. Preserve cash, inventory, fees and cost.

Keep full continuation identity distinct from the causal schedule. Bind each decision to the visible observation, preceding schedule, execution identity, ordered book and consumption flag. The complete header and canonical input chain remain mandatory on restart. Rebuild the two readers, rule, previous decisions, responses and consumed liquidity from the original prefix. [Audit](../../native/myrmeon-runtime/src/local_depth/simulation/restore.rs) compares the supplied history and checkpoint with a separate Journal replay before any new submission. The caller retains the latest pin independently. A matching older cursor and older pin cannot establish recency.

## Limits

This [comparison](../../../plans/2.5.0/evidence/engine/signal-stream.md) uses one native EMA rule and synthetic input. No external route, order ticket, new authority or format migration. The observer advances incrementally. Full cursor encoding and canonical input hashes still scale with the visible prefix. A durable owner, larger histories and platform parity require separate evidence.
