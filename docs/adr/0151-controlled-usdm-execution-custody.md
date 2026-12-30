# ADR 0151 · Retain the original controlled USD-M executions before response delivery

Accepted 29 December 2026. Extends [ADR 0147](0147-controlled-usdm-history.md) within the controlled fixture.

## Problem

After loss of every local order, the same synthetic query store could omit a trade from both its index and its pages. Comparing more reads of that store would not identify a consistent omission. Capturing only successful responses would also miss a committed order whose response was lost.

## Decision

The fixture sends an immutable serialization of each accepted order and trade to its parent before inserting the query record and choosing the response. The parent checks the original authenticated submissions, including the second response with unknown outcome. It commits to the fixed two-symbol universe, sorted orders and trades, venue, synthetic account, quote, risk domain and logical run before terminating the writer. Only the digest enters the replacement environment as `MYRMEON_RV1_USDM_EXECUTIONS`. Neither a restored SQL copy nor a digest supplied by the query peer can substitute for it.

The [reader](../../native/myrmeon-runtime/src/binance/recovery/usdm_history.rs) independently rebuilds the commitment after checking the bounded pages and stable catalog. Refuse a missing or different commitment with `USD_M_HISTORY_UNVERIFIED`. An exact match still requires the local fill, exposure, funding and account checks. Unknown owners stay external. No permission or ledger entry derives from the digest.

## Scope and compatibility

This changes the private `controlled-usdm-history` launcher contract. Pair the new driver and reader. Preserve old results with their original binaries. No durable format, default feature or production adapter changed. The parent and synthetic execution engine share a test process. The evidence survives writer loss and later query omissions, but cannot detect an execution never delivered to the parent by a faulty engine. Revisit before supporting an open-ended stream, a new catalog or a different trust boundary.

[Process evidence](../../../plans/2.5.0/evidence/engine/usdm-custody.md) · [Triggered child extension](0163-controlled-usdm-child-history.md)
