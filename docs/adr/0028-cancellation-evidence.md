# ADR-0028 · Cancellation authority and post-refusal evidence

26 December 2026 · Accepted for private implementation · Integration and release qualification open

## Problem

A placement, a cancellation command and a native write have distinct identities. An operator or strategy may receive the same response twice. A venue may explicitly decline a cancellation while the original order can still fill. An uncertain write may already have taken effect. Replacement of the contract must not silently move the order to another execution.

[ADR 0012](0012-desk-cancellation.md) continues to govern ownership, expiry and STOP. [ADR 0015](0015-risk-journal.md) governs dispatch acknowledgement. [ADR 0027](0027-terminal-evidence.md) governs the terminal and execution evidence needed for settlement. This decision extends the representation of refusals and the checks before another cancellation.

## Decision

Keep the installed order identity and reservation. Bind each request to its original decision or command and payload. Derive one attempt for the order and authorization generation. A duplicate command uses its existing receipt. A different payload under the same identity is a conflict.

|Latest cancellation evidence|Fresh request eligibility|
|---|---|
|No prior attempt, or proven unsent|Check current authority and the original order.|
|Started, handed off or possibly sent|Blocked. Observe the original order. An OPEN status alone cannot remove the uncertainty.|
|Exact Polymarket refusal|Blocked pending a separate native observation.|
|Refusal followed by a verified OPEN|Recheck eligibility for one new command. Never replay the old attempt.|

1. The writer records `CANCEL_REFUSED` only for a uniquely identified, explicit denial of that DELETE. A malformed reply after the first byte is uncertain. The writer fact carries the original attempt digest. A terminal can race the reply.
2. A separate read must prove the same resting order, live status, validity and exact booked history. A missing page, ambiguous execution, changed hash, competing terminal or absent proof prevents a retry. A fresh collector must distinguish the specific refused attempt from a generic OPEN result. A tape cannot grant new permission.
3. Core can record `CANCEL_REFUSED_OPEN` under a reserved proof writer. Its causal reference binds the refusal. Recheck the current attempt, order, account, native identity, booked cumulative, pending executions and remaining quantity when applying the observation. The proof cannot issue a new order or cancel anything. Neither transport record releases a reserve.
4. Validate operator receipts against mode, venue, product, account, strategy, original approval, command, generation and attempt history. An unrelated strategy cancellation must not count as a DESK operation. Rebuild derived eligibility from the same history on restore. Missing proof restricts admission.
5. For superseded orders retain the original contract, allocation, strategy, execution identity when applicable and grant generation. Check present authority independently. Explicit selection is required for historical management. A pending authority change, conflicting identity, unproved lineage or STOP keeps dispatch closed. No permission to place a new order or start automatic wind-down follows.

## Compatibility and limits

Existing `myrmeon-transport-fact/1` events are unchanged. New refusal kinds require a reader that understands them. When refusal receipts are present Core uses `myrmeon-core-state/6` without client ranges and `myrmeon-core-state/7` with them, including when there is also a terminal dispute. Otherwise the existing range and dispute version rules apply. Full and compact images retain their outer formats. Preserve prior operator receipts as written. Unprovable historical bindings stay restricted.

Storing a refusal as an ordinary handoff permanently loses its meaning. Treating it as proven unsent permits another write without a current observation. An immediate automatic retry risks cancellation after a change in control. The chosen sequence trades availability of the affected order for explicit authority. Verification reads must remain bounded, outside write locks and independent of the placement path.

See [development validation](../../VALIDATION-2.5.0.md#cancellation-evidence) for the distinction between tested component behavior and outstanding integration, replay and installation checks. Revisit before broadening supported venues, allowing any automated retry or changing the evidence required for historical management.
