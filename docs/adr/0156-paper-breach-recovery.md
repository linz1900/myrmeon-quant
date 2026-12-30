# ADR 0156 · Recompute the first PAPER perpetual breach on Journal replay

29 December 2026 · Accepted for private development · Extends [ADR 0135](0135-perpetual-configuration.md)

## Context

A maintenance STOP can follow an operator STOP while an order is still outstanding. Another fill can reach the ledger after either STOP. Restoring the latest position therefore cannot establish what the strategy held at the first breach. A valid event envelope alone says nothing about that calculation.

## Decision

Keep the existing wire format. At the STOP sequence the [Core](../../native/myrmeon-core/src/paper_maintenance.rs) evaluates the recorded complete mark against the deterministic position order used during execution. Match the full STOP including the retained reason, time, policy, first failing strategy, signed quantity, posted margin, equity and rounded requirement. A fill reference must identify an installed fill for that instrument. Reject a second first breach at another sequence. Exact redelivery remains idempotent.

Apply the strict opening margin reader. Where a historical stream has only the breach policy, preserve that provenance and prevent subsequent policy replacement. For a snapshot, require an effective STOP and check the retained observation, strategy, signed quantity, policy, computed requirement and strict equity shortfall. Preserve later account facts. Only event replay can recompute the earlier equity from its original entry basis.

## Boundaries

[Controlled evidence](../../../plans/2.5.0/evidence/engine/perp-breach.md) covers local PAPER. No new operator step, automatic liquidation, payment from rate observations or permission to resume follows. A recorded mark cannot independently prove source authorization or freshness at receipt. The Service retains those checks. A separate pre-Journal stop file remains a distinct witness.
