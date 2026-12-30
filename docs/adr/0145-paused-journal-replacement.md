# ADR 0145 · Replace a lost Journal while paused

Accepted 28 December 2026 for the private dated PAPER experiment. Extends [ADR 0123](0123-covered-service-journal.md). The freeze in [ADR 0124](0124-publication-inspection.md) remains in force.

## Decision

A changed database identity must still fail normal reopen. Permit an explicit, one-shot replacement under the controlled Service features only. Require exclusive ownership of the original lane and pool, a genuine paused head, every local boundary, a separate caller pin over the head, boundaries, SQL event array and target identity, and a different independently initialized cluster. Refuse a missing record, an unpublished boundary, a stop signal or a previously admitted target.

Use the existing program and its declared rules to replay the inputs. Re-evaluate the last installed segment in process to reproduce the receipt and pause seal. Verify passive postings and the complete economic cursor. Compare the regenerated domain envelopes with the retained archive before admission. Never interpret a supplier row as an instruction to place an order.

On the target, establish empty genesis and append regenerated events through the existing Journal protocol. Check every acknowledgement and read back each prefix. Recheck the independent document, head and boundaries before publishing a REPLACE boundary and a paused head. A cut before publication can strand a newly admitted target even with no events. Keep it isolated. A cut between boundary and head publication still freezes the owner.

Preserve consumed references, input and receipt positions, generation and pause. Clear the deployment and active reviews. Require a fresh target deployment and a new resume and gateway pair bound to the current paused head before starting a Worker. Settlement can invalidate an unconsumed pair.

## Scope

The common operation needs no ticker or venue switch. It requires a supported dated program, a bounded complete history and the original local management files. The independent pin is a trust input. Local locks do not coordinate multiple machines. A physical database copy can share the source identifier. No arbitrary stream import, automatic resumption, production restore or release change follows.

[Process evidence](../../../plans/2.5.0/evidence/engine/paused-transfer.md) · [Procedure](../../TESTING.md#replace-a-paused-paper-journal)
