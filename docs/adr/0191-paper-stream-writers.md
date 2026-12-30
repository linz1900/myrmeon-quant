# ADR 0191 · Exclude simultaneous writers to the same simulated records

## Amendment for paired PAPER writers

[ADR 0202](0202-paper-ownership-and-program-selection.md) supersedes the initial legacy-peer fallback and the absence of persistent namespace assignment below. The original session exclusion and physical tape checks still apply. Preserve this decision for earlier builds.


Accepted 29 December 2026. Applies to development builds of ordinary simulated PAPER. [Declared controlled pools](0152-windows-paper-pool.md) retain their own ownership rules.

## Context

The Service already holds a writer lease beside its status file. Two different directories can still read the same empty database stream before either Service commits a batch. Two simulator paths can also refer to one file. The configured account label does not uniquely identify a simulator or balance.

## Decision

- Keep the existing local lease. When [Journal](../../native/myrmeon-runtime/src/journal.rs) advertises `paper_stream_writer`, [Service](../../native/myrmeon-runtime/src/service.rs) requests `JOURNAL_PAPER_WRITER` before inspecting the head. Bind the reply to the Journal session and `domain:<risk_domain>`. PostgreSQL arbitrates once per connected session with `pg_try_advisory_lock` over a namespaced stream key in that database. This is distinct from the short append transaction. Refuse a competing owner and appends to a different stream on a claimed session.
- Reclaim on Journal replacement before accepting that connection. A Service that claimed a stream cannot downgrade on reconnect. An older Journal without the capability at initial startup keeps the previous behavior. The ready record exposes `paper_stream_claimed`.
- The [simulator](../../native/myrmeon-runtime/src/venue.rs) opens its trade tape and [market companion](../../native/myrmeon-runtime/src/venue/history.rs) through [single-writer handles](../../native/myrmeon-platform/src/durable.rs). Windows permits shared reads. Other platforms use a cooperative file lock. Releasing the handles or ending the database session releases the corresponding claim.

## Consequences

No persistent account assignment, schema migration, order-time query or new operator approval is required. Independent books can reuse a label. A free stream still requires normal recovery and history checks. LIVE adapters do not request this claim.

The session check covers collaborating versions and one database. It cannot identify two separate records representing the same economic wallet, fence an older writer or reconstruct history after loss. The file check follows the opened file. Neither check authorizes execution. See the [Windows comparison](../../../plans/2.5.0/evidence/engine/stream-writers.md).
