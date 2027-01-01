# ADR 0231. Review orders across disconnects, cancellation uncertainty and recovery

Accepted for the local 2.5.1 candidate. Extends [ADR 0230](0230-contract-closure-and-report-review.md).

## Decision

A queued placement keeps its original approval, deadline and reservation. Review the resources and sending rights required by that placement. An unrelated report, a read-only preview or a mark change alone cannot supply a refusal reason. Never revive a revoked approval.

- Continuous Worker sends bind the current session and its derived lease through the first write. EOF participates in the existing writer gate. Reattachment replaces the lease. Static native placements retain the originating input through the journal wait, including Worker protection legs and deferred exits. A consumed single-order handoff retains its distinct lifetime. Preview occupies the verifier and participates in shutdown draining without impersonating a credential change.
- Until the Service has applied an ambiguous attempt, keep the first write pending for an eligible reviewed placement. Preserve its original bytes and deadline. After matching the fact to the original attempt and checking the outstanding liability, review each surviving placement against current authority, funds, inventory, crossing and shared risk. A possibly sent cancellation retains the original order, including its ability to execute. Neither a lost reply nor a retry releases funds.
- For an installed Spot buy, account and strategy exposure include held inventory at the updated mark and installed obligations once. Reject insufficient evidence and limit breaches. An execution tick triggers revaluation even if no new proposal arrives. A gap on a known Spot instrument invalidates its execution book and pending placements. A different instrument keeps its own review.
- A restored partial can leave historical review individually. Match the native open remainder and all booked trades, including quantities, identity and economic amounts. Wait for the corresponding durable journal prefix and check the exact order revision. Reuse the existing partial-state correction when needed. Do not add a second fill or clear an independent account restriction. Signed one-way USD-M limit orders also require the current reverse open-order observation.
- Evaluate operator actions separately from Worker restart. Require the current operator, original ownership and the relevant permission. A reduction restricts opening. An exit also requires the active contract, its exit policy, resource proof and sending lease. An unclosed writer generation with uncertain cancellation history cannot issue a second cancellation.

## Evidence and compatibility

Keep admission refusals separate from installed orders. The local admission diagnostic is asynchronous. After installation, bind any detailed Service refusal to the causal release and writer evidence. Reconstruct the phase from verified replay for both Service and Gateway. A legacy release can lack this detail. Preserve uncertainty when evidence is absent. A venue rejection requires a venue response. No missing reply is converted into a rejection.

There is no new account mutex. Existing STOP, revoked authority, conflicting identity, unapplied observations, expired deadlines and unbounded shared liabilities continue to limit the operations that depend on them. See [candidate validation](../../VALIDATION-2.5.1.md) for the distinction between deterministic interleavings and package tests.
