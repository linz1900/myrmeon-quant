# ADR 0081 · Read a sealed Spot archive in quarantine

Accepted on 28 December 2026 for private controlled development. Extends [ADR 0080](0080-controlled-spot-partial-terminals.md).

## Decision

A single manual contract cannot own the opening cash of multiple books. Preserve the original allocation split and suppress all order authority. An opt-in Service with both controlled fixture features binds `recovery.controlled_spot_archive_sha256` to its epoch record and the full Service configuration to its writer lease. Require the synthetic account, a loopback venue and a local Journal. No strategy grant, manual operator, automatic reopening or write-capable Binance adapter is permitted on that path. The first boot remains stopped. Other builds reject the archive configuration.

The [archive verifier](../../native/myrmeon-runtime/src/recovery/spot_archive.rs) reads a separately sealed opening, order receipts and ordered commitments. The account rows come from [leased reads](../../native/myrmeon-runtime/src/binance/watch/rv1_recovery_cut.rs). The reader verifies the account, both history indexes and the stable account-wide open set. Only creation time and cumulative quote may be absent on the open view. A present conflicting value fails. Neither a native alias nor matching cash is sufficient to establish ownership.

## Recovery

Only the first stopped import boot can register epoch one through an empty Journal append. Check the session, stream, epoch, zero prefixes and zero digest on its reply. A restart cannot synthesize a missing predecessor. Retain the first unassigned observation. On later starts validate the PostgreSQL chain against the independent Journal head. Compare the action, exact set of retired and paid native keys, funding and cumulative claims at each event. Stage at most one additional observation on a private copy. Check the ledger commitment before handing off to the ordinary Journal writer. An exhausted archive permits only blocked replay. Failure to verify the predecessor, input or configuration must never grant a retry permission to trade.

## Boundaries

The Gateway fixture takes a synthetic lease for its original placements. After the writer is terminated, the [parent probe](../../tools/check_spot_archive_service.py) keeps only the sealed funding and original receipts with the scheduling timestamp from that writer. It also keeps the commitment and isolated credential profile. A new compiler process builds the synthetic responses and replay commitments. Each replacement Service acquires its own read-only lease for the same account and credential revision. This design tests process loss once all acknowledgements have survived. It cannot establish independent archival custody, original Service durability or venue retention. A missing zero predecessor or lost first-quarantine epoch must leave the lane stopped.
