# ADR 0192 · Verify each refusal and terminal in a shared PAPER pause


Accepted 29 December 2026. Extends [ADR 0190](0190-unsent-shared-pause.md) only for the mixed history of a version 2 shared Spot pause. The existing empty-tape rule still applies to fully unsent books.

## Context

A strategy can have a filled order and a different order refused for risk before transport. The first order has a simulator terminal. The second cannot have one. Counting all orders against the number of venue terminals leaves an otherwise reconciled book unable to resume after an explicit pause.

## Decision

[Recovery](../../native/myrmeon-runtime/src/recovery.rs) computes `paper_mixed_coverage` before incorporating new observations. On a complete replay, partition the original orders by logical identity. The [refusal check](../../native/myrmeon-runtime/src/recovery/paper_unsent.rs) requires the original admission, installation, pre-write risk refusal, matching release and no remaining obligation for every refused order. Each other order needs its own original simulator terminal under the existing identity, cumulative quantity and last-fill rules. Require at least one order of each kind and consume every witness once. An unmatched terminal or an order whose outcome remains unknown cannot qualify.

Publish a positive result only with a verified simulator companion, complete independent account history, clean reconciliation and no external, pending or unresolved liability. The fully refused and all-terminal flags keep their previous meaning. No persisted event or permission changes.

[Resumption](../../native/myrmeon-runtime/src/paper_resume.rs) recognizes mixed proof only for the settled version 2 shared pause. Keep all existing epoch, sibling STOP, private checkpoint, approval and gateway checks. A fresh market decision receives its own identity. The original decision is never retried. A plain STOP, a crash or a missing order disposition grants no new authority. Pending settlement variants and LIVE are unchanged.

## Consequences

The check runs on full PAPER replay, outside the order submission path. Checkpoint-only, archived or unverified inputs cannot use it. Earlier diagnostics without the new flag retain their prior behavior. See [mixed history verification](../../../plans/2.5.0/evidence/engine/mixed-resume.md).
