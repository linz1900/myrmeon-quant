# ADR 0146 · Recover the economic history without its owner

Accepted 28 December 2026 for isolated PAPER. Complements [ADR 0145](0145-paused-journal-replacement.md), which still requires the surviving paused owner.

## Decision

A separate custodian fixes the digest of the whole canonical document before the original database disappears. Retain the program header, the original account and funding definition, each published head and boundary in order, full review snapshots for each installation and the SQL event envelopes. The caller supplies this digest independently. A digest found only alongside a file cannot establish the trusted last observation.

Replay in an isolated Service without a lane. Reconstruct every head from genesis, including the binding to deployment, program and Worker, any historical Journal replacements, receipt changes, explicit pauses, passive deliveries and stops. Select reviews by scope and request digest. Require one match and a unique reference across the store. Evidence of a past review is never usable as a current review. The historical check does not compare expiry to the reader's clock.

Only after all projections and SQL envelopes agree may the caller rebuild a different, empty, unadmitted test stream. Append regenerated events through the existing private Journal and verify each acknowledgement and readback. Reject a partial or previously used target. An offline inspection does not connect to the Journal.

## Consequences

The only successful disposition is FROZEN. Neither path creates local authority, a checkpoint for a running Worker or a resumable owner. Recovery reproduces the observed prefix. It cannot certify current ownership, prove the absence of later events, exclude concurrent writers outside the test or prove there was no historical revocation after a captured installation. A stopped account can post an earlier obligation without taking another decision. Keep unverified activity unresolved.

The complete JSON document is bounded by the existing 16 MiB limit. The private experiment retains every intermediate head and at most 128 input events. Larger histories and arbitrary venue statements need separate evidence contracts.

[Procedure](../../TESTING.md#recover-a-frozen-paper-history) · [Process observations](../../../plans/2.5.0/evidence/engine/frozen-custody.md)
