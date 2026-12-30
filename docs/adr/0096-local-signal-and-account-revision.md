# ADR 0096 · Reference observations and funded decision revisions

28 December 2026 · Accepted for synthetic Replay and PAPER. Extends [ADR 0092](0092-bounded-local-cash-extension.md) and preserves [the historical schedule](0091-local-schedule-and-continuation.md).

## Problem

The same rule should observe a security, currency or ordinary spot market without access to funds. A reference signal must never supply a target price, depth or capability. Recovery must identify the visible reason for a decision. A separate problem surfaced when a rejection moved the Journal ahead of the financial revision. The old experiment used the last accepted receipt position as the proposal predecessor and could reject the next valid decision.

## Decision

Use a closed, native comparison with declared units and periods. The [observer](../../native/myrmeon-runtime/src/local_depth/simulation/signal.rs) reconstructs a private state from one bounded reference history. Its standalone output permits observation only. An explicit funded run requires one account strategy with exactly the same program digest, independent simulation rights, a named target and a matching first availability time. It consumes the opportunity on the first target row even if risk refuses it. A missing target still validates the route, listing revision, allocation, units and program. Its cash-only report has no price, decision or order.

The decision schedule binds the target contract, explicit execution identity and visible observation chain. Full continuation identity additionally pins the complete input. This prevents a later schedule notice or unseen target row from naming an earlier decision. The same pure transition reconstructs the first predicate and subsequent no-order decisions during [restore](../../native/myrmeon-runtime/src/local_depth/simulation/restore.rs). Only target observations advance the funded actor. Its accepted receipt cursor remains distinct from both observation sequences.

For `local-cash-run/3` and `local-signal-run/1`, [proposal construction](../../native/myrmeon-runtime/src/local_depth/simulation.rs) binds both predecessor fields to the current financial revision of the staged account. No mutable economic step intervenes between the view and the proposal. Preserve versions 1 and 2 for exact historical reproduction, including their cursor limitation. Begin a new experiment to change versions. Reinterpreting an old Journal or weakening the admission check would change independent historical evidence.

## Consequences and review

[ADR 0127](0127-signal-stream.md) adds an opt-in stream with separate source clocks and repeated opportunities. The finite contract below retains its first-cut behavior.

The [reviewed comparisons](../../../plans/2.5.0/evidence/engine/signal.md) include a financial revision of one when the accepted Journal cursor is two, a valid new order, a rejected signal with no retry, altered reference history, missing target depth and old executable refusal. This is a single opportunity at one synthetic clock instant. Revisit time alignment, signal consumption, causal references, stale authority and delivery before continuous routing, multiple actions or durable callbacks. The observer has no transport. No existing native dispatch allowlist, persisted product format or LIVE capability changes.
