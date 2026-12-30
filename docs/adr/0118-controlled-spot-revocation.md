# ADR 0118 · Close controlled Spot admissions at a witnessed revocation

Accepted 28 December 2026. Extends [ADR 0115](0115-controlled-spot-later-bid.md) for the stopped local observer.

## Decision

Accept one more measured funding/2 history. The original six capital events and four placements must precede an in-term revocation on the same grant. Require strictly earlier ACK times and admission revisions. The [Core reader](../../native/myrmeon-core/src/spot_capital_proof.rs) checks the seventh link and its zero-flow receipt against remaining principal. Exclude its head from every admission. Keep the original allocation, order ownership and reserves for settlement. Require later wallet and trade observations. Preserve the earlier profiles, including the three-ACK response loss.

The [independent parent](../../tools/spot_archive_custody.py) must confirm the retained prefix against the closed Journal before issuing the replacement input. Even a complete four-ACK prefix preceding revocation is insufficient. The existing two-ACK comparison remains available only under the verified matching three-ACK control or actual lost-response case.

## Consequences

No permission is installed. A compatible reader can still attribute historical fills. A previous reader refuses the new suffix. Do not truncate it for rollback. Expired grants, transfers and other suffixes remain outside this importer. A separate transfer under valid authority followed by revocation checks ordinary restart with the original Journal.

[Controlled evidence](../../../plans/2.5.0/evidence/engine/revocation.md)
