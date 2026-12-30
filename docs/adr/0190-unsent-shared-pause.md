# ADR 0190 · Resume one explicitly paused PAPER strategy after risk refusals

Accepted 29 December 2026. Extends [ADR 0068](0068-shared-paper-restart.md) for a version 2 shared Spot pause. [ADR 0189](0189-shared-reservation-recovery.md) continues to apply to pending installations.

## Context

A risk check can reject every placement before transport, leaving no venue terminal to collect. Requiring a positive terminal count in this situation permanently blocks a later reviewed launch. An empty export also occurs after an interruption with unknown outcomes, so it cannot authorize execution on its own.

## Decision

[Recovery](../../native/myrmeon-runtime/src/recovery.rs) records `paper_unsent_coverage` separately from venue terminal coverage. The [proof](../../native/myrmeon-runtime/src/recovery/paper_unsent.rs) requires at least one original order and full replay of the ledger. For each single Spot IOC, match the accepted proposal and receipt, installation, original risk refusal before writer start and release of the same reservation. Multiple strategies may interleave their decisions. A later refusal can precede an earlier order's release. Join by original identity and attempt and require distinct writer records.

The simulator tape must be empty, with a verified companion and no terminal. An independent account statement must reconcile. Checkpoint-only evidence, missing installations, mixed outcomes, previous handoff, unresolved orders and incomplete history cannot qualify. Keep the original economic recovery result and venue coverage diagnostics independent.

Only the [version 2 shared resume](../../native/myrmeon-runtime/src/paper_resume.rs) accepts this proof with zero terminals. Preserve the original sealed pause and durable epoch end, completed sibling stops, two Service replacements, fresh execution book and existing Worker and Gateway approvals for one target. A new input may produce a new decision. A historical receipt cannot launch a second Worker. There is no automatic retry, simultaneous launch, conversion of an emergency STOP into a pause or change to LIVE.

## Compatibility

The diagnostic is additive. No Journal format, approval or saved pause changes. Earlier diagnostics without the field cannot qualify for the zero-terminal case. [ADR 0192](0192-mixed-paper-history.md) adds a separate proof for books containing both venue terminals and risk refusals. See [verification](../../../plans/2.5.0/evidence/engine/paired-resume.md).
