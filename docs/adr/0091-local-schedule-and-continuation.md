# ADR 0091 · Separate the cash schedule from the complete dataset

28 December 2026 · Accepted for the private, bounded local cash path

## Context

[ADR 0089](0089-local-cash-continuation.md) binds the entire input to each continuation. Using that same digest in an earlier trigger meant that changing the quantity in a later book also changed the first decision and order identifiers. The first execution and account state stayed equal. The differing identities prevented a direct comparison of identical prefixes.

## Decision

Keep two identities. The full byte digest remains the experiment identity and a mandatory input to restoration. In `local-cash-run/2` derive a separate decision schedule from the canonical contract. Keep the run, wallet, funding, ordered programs, mode, source binding, active terms digest and model. Replace the rows and horizon with null and the full catalog with the active terms digest. Include the model identifier `local-spot-quote-ioc/1`. The original normalized occurrence and visible cut still identify each decision. A changed active fee rule or strategy changes the contract. An unrelated later book, unused future revision or later valid closing horizon cannot change an earlier accepted prefix. Admission is still subject to whole-tape validation. An invalid input prevents the operation.

Report this second digest as `schedule_sha256` in `local-cash-result/2`. Continue to require the exact original request, result revision and trusted result pin. Matching a decision prefix never permits a checkpoint from another experiment. Keep `local-cash-run/1` paired with `local-cash-result/1`, including its original dataset-dependent identifiers. Version 1 remains a compatibility path. Changing identifiers there would break exact recovery. No product configuration, Journal row, checkpoint, strategy or external order format changes.

## Observed input and economic state

The [incremental reader](../../native/myrmeon-runtime/src/local_depth/incremental.rs) accepts one synthetic absolute book at a time with a caller-supplied visibility ceiling. It checks the original deadline and still-effective terms at observation. It advances only on a valid row. An invalid generation, occurrence, time, sequence or revision leaves the previous cursor intact. The first absolute snapshot can start at any positive sequence. The finite limit is 4,096 rows. A new generation needs separate reconciliation. The existing account-free historical inspection remains available for older observations.

A test-only [continuation](../../native/myrmeon-runtime/src/local_spot_probe/pg/fresh.rs) separately retains the input schedule and independent placement evidence. To compare interrupted and direct execution, use every economic event field except the writer epoch and its derived event ID, plus the full final ledger and the two relevant strategy states. Compare the complete events including those two fields between equal interruption schedules. The [read-only check](../../native/myrmeon-runtime/src/local_spot_probe/pg/frontier.rs) may recover an earlier observed state and receipt from verified evidence. The stopped Service and authorization paths remain governed by [ADR 0086](0086-stopped-paper-receipt-evidence.md) and [ADR 0088](0088-shared-paper-first-placement.md).

## Limits

Retaining a full-input pin for continuation deliberately excludes appending unknown rows to a previous CLI request. The separate process test knows the synthetic tape and exposes only the applicable row prefix to each local decision. It has no product Worker lease, live transport, real clock calibration or network subscription. Revisit the schedule contract before allowing multi-source joins, changing rule versions within an open order or extending this input protocol to other economic profiles.

[ADR 0116](0116-local-cash-stream.md) adds a separate incremental command. The fixed-tape continuation rules above still apply to the original commands.

[Historical comparison](../../../plans/2.5.0/evidence/engine/fresh.md) · [Procedure](../../TESTING.md#fresh-input-after-a-local-replacement)
