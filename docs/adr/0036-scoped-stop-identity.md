# ADR 0036 · Contract identity on scoped STOP

26 December 2026 · Accepted for private development · Extends [0015](0015-risk-journal.md) and [0020](0020-cash-worker.md)

## Decision

A strategy tag can refer to a replacement. The latest Gateway record for a tag cannot answer older command retries. A LIVE capital owner can exist without the Paper lifecycle manager. The Service therefore retains the scoped command index reconstructed from the revocation log.

The operator status exposes a digest of the active capital target including mode, scope, account, domain, venue and the recorded contract. The desktop compares the current generation to the one saved with its original book, including when a native replacement reuses a contract ID. It ties the command ID to the original receipt, contract, strategy, reason and target. It sends the digest through the existing run envelope. The Service compares the exact `myrmeon-capital-stop/1` object immediately before applying the stop. A replacement under the same tag fails that check. A free tag alone does not prove original ownership. A direct emergency command without a run binding stops the current holder of that tag, including a replacement. It has no capital identity in the log and cannot attest to a contract-specific request. The account-wide emergency path remains separate.

For a new request the Gateway closes send authority before persistence. The revocation row carries optional target and command digests. An identical retry with matching, durable evidence returns only the original scoped stop fact. Changed content or ownership conflicts. When storage was unavailable, a retry checks the in-memory gate and all previously persisted records before completing persistence. An existing matching row is synchronized again. An absent row can be appended once. An unverifiable log leaves the operation degraded. A replay does not certify Worker exit, clean final state, order cancellation, settlement or authority release.

If multiple writes were interrupted, reconcile their missing log rows in command order before acknowledging the combined restriction set. A verified complete last JSON object may receive a missing line separator. A partial object requires recovery. On restart apply verified revocations. Repair a missing tag only when the latest capital binding matches the recovered contract. An extra tag, contradictory evidence or an unverifiable missing restriction leaves the lane blocked. Legacy rows still restrict sending but cannot prove a capital contract receipt. Preserve the original log. Older services cannot fulfill the new run binding. Do not fall back to a bare tag after rejection.

## Trade-offs

An in-memory command index grows with the revocation log. Compact it only when historical IDs and proof survive replay. A new ID on every retry or a scan of disk before every STOP would respectively permit duplicate appends or delay the gate. Reconsider the two-file repair when those facts share a durable transaction. [Controlled tests](../../../plans/2.5.0/evidence/phase5/scoped-stop.md) cover separate Runtime and bridge boundaries.
