# ADR 0022 · Reserve client identifiers before sending and verify the shutdown boundary

26 December 2026 · Accepted design for isolated development. Production activation is pending.

This extends [ADR 0004](0004-journal-as-economic-evidence.md), [ADR 0015](0015-risk-journal.md) and [ADR 0021](0021-candidate-maintenance.md). Their Journal, emergency and narrow maintenance rules remain in effect.

## Evidence and decision

A controlled Binance Spot peer accepted an authenticated GTC and reported no fills. The writer was killed before receiving the response. With four events in PostgreSQL, two independent restores from that prefix and a trade tape saw no order and would both have allocated the same client ID. In the acknowledged control, nine events preserved the order and its cash hold. See [the isolated crash test](../../native/myrmeon-runtime/tests/support/venue_tail.rs) and [validation scope](../../VALIDATION-2.5.0.md). This experiment says nothing about whether an operator's service reopened.

A contiguous prefix proves the local facts through D. Separate evidence must establish which identifiers are safe to issue, which venue obligations exist and which producer inputs the outgoing owner processed.

## Session identity

Keep the account opening, credentials, namespace, risk domain and execution history unchanged. Under the exclusive writer lease, start closed. Require a verified bound on all prior allocations, including missing legacy tails and stale restores. An unproved bound prevents new allocations in that namespace. The highest visible order cannot establish the bound.

Reserve a half-open range in the existing Journal against the verified stream, opening, epoch, predecessor, D and digest. Record the recovery anchor, format and immutable historical bindings. Resolve a lost acknowledgement by verified readback of that exact event. Only confirmed disjoint ranges may feed the shared in-memory allocator. Preflight all identifiers in a batch before mutation. Exhaustion must never wrap, saturate or silently change encoding. Keep the exclusive upper bound distinct from the replay cursor. After replay retire the unused tail before starting a new writer.

A tagged identifier narrows the set of historical candidates. Resolve a strategy slot within its range to the original contract, generation and book. Preserve manual request evidence separately. Require independent order-specific proof for attribution. An observer can copy a tag. An unassigned native order remains an account obligation even when it has no fills. No uncertain order or cancellation may be replayed as a submission.

## Draining and recovery

An authenticated shutdown operation closes the ordinary gate before waiting. Bind it to the specific writer, boot, domain, authorizing generation and effective STOP. STATUS reports progress. Emergency STOP overrides maintenance. Completion requires all of the following.

1. Every queued or claimed write has an outcome. Every economic producer stops scheduling work and confirms its final position behind its data. Outstanding reads, partial batches, rejected publication, failed workers and new input invalidate an incomplete boundary.
2. Service applies the accepted facts or durably carries each unresolved obligation with sufficient identity for a successor to query it. Check archive reads, deferred batches and the Core outbox.
3. Verify the contiguous digest and released copies through the final close. A range-bearing session records the used ordinal, upper bound, producer positions, reason and obligations. D must cover that record. A missing proof or timeout requires unclean recovery.
4. Supervisor verifies the same identity and boundary for either exit. Only a verified maintenance handoff may carry remaining liabilities. Recovery must query both the local unresolved set and independent venue inventory with overlapping history. A clean local close gives no assurance about future fills.

Preserve both manual durability barriers, protected and single execution requirements, interval release and the existing approved emergency path. No additional synchronous per-order persistence, new global trading lock, historical scan or network call on ordinary admission. Keep timing defaults until matched measurements and failure controls support a change.

## Controlled implementation boundary

The [order identity extension](0025-order-identity.md) records the account-wide controlled reader and the limits on matching an existing local reserve. The earlier single-order evidence remains a compatibility case.

The first [external order reader](../../native/myrmeon-core/src/external_order.rs) handles one standalone, zero-fill Spot limit buy in a fixture that explicitly certifies the account, complete inventory and a stable wallet cut. The authenticated observation is keyed by account, native account UID, venue, product, instrument, native ID type and native order ID. An optional client ID carries no ownership authority. Preserve EXTERNAL attribution and OPEN execution state independently in the existing recovery event and snapshot. The evidence contributes one financial revision with no fill or ledger transfer. Repeated identical evidence is inert. A different observation needs further reconciliation.

Recognize collateral already locked at the peer once. Apply any additional principal and fee requirement against the free balance at the same cut. Keep new reservations, placement and clean release fenced. These controlled wallet completeness fields have no assumed equivalent in a real account response. Do not extrapolate this proof to multiple orders, fills, settlement, sales, unregistered instruments, futures or token markets.

A Journal can return a conflict and then advertise the digest of an identical final event while a preceding event differs. Require an accepted append over the transmitted range. A contradictory history or a validated session's digest conflict disables progress by that writer. An ordinary disconnect retains the verified prefix and pending copies for identical retransmission. [Journal regression](../../native/myrmeon-runtime/tests/journal_batch_ack.rs).

## Alternatives, compatibility and rollout

Renaming an existing namespace breaks opening identity. A per-order database barrier changes the latency and availability of ordinary execution. Relying on writer count alone misses asynchronous reports. A second ledger would split responsibility for the same money. Keep the existing EconomicCore and Journal.

Deploy readers before enabling writers. Legacy streams retain their original rules. Fence an incompatible reader as soon as the first reservation is written, even when no order follows. [Forward recovery](0009-ledger-forward-recovery.md) applies after any new economic record. No automatic restore from an older database.

Revisit activation after mixed-version replay and checkpoint tests, stale-restore fencing, reverse inventory with a second crash, emergency precedence, real process drain and installation tests. Keep a missing venue interval restricted. Passage of a fixture test does not authorize production use.
