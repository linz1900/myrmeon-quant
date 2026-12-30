# ADR 0026 · Keep recovery and observation limits independent

26 December 2026 · Accepted for private development. The paged native replay remains a controlled comparison. Extends [ADR 0024](0024-recovery-proof.md) and [ADR 0025](0025-order-identity.md).

## Question

How can a recovery distinguish a large event prefix, a full market registry and current venue obligations without dropping facts or widening authority?

## Decision

Keep three independent checks.

1. The Journal verifies the absolute durable prefix. Retain the configured event ceiling, epoch and sequence continuity, writer boundary and digest checks. A controlled experiment replays validated pages into a private Core, independently checks the writer watermark around reconciliation and exposes no partially replayed state. Keep ordinary native startup on verified full replay. The test reader installs no LIVE checkpoint.
2. The account observer allows 32 static claims in a static-only cut. When extensions exist, the existing combined limit is 576. These are registry counts, never a Journal limit. The observed totals in the startup diagnostics describe numerical capacity only. Check ticket installation against the map revision that receives it.
3. A recovery obligation includes a working order, incomplete terminal execution, pending fill or residual reserve. The Core maintains a derived index for residual-only rows and merges it with active and pending IDs. Use this selection to protect known liabilities on both sides of an observation. A pending installation prevents retirement even before a resident order exists. For expired flat rolling instruments with no outstanding settlement, redemption or order obligations, omit surplus details from the working watch cut. Keep every token identity and any detail needed by historical fills or tracked orders. A later reference can reconstruct the working set without changing ownership.

## Compatibility and rejected alternatives

There is no change to the Journal event schema, image schema, rolling authorization or supported series length. Rebuild the derived index from the original rows. The narrower active-order iterator continues to serve its previous callers. Unused space in one budget cannot be transferred to the other. Dropping retired identities permanently could make an outside order invisible. Raising the event ceiling alone would retain the full memory cost of every decoded event. A PAPER checkpoint supplies insufficient evidence for a LIVE switch.

## Evidence and review

[Windows validation](../../VALIDATION-2.5.0.md) records independent observations at 32, 33, 576 and 577 claims and a 288-window replay. A controlled paged trial reduced peak working set for the tested event profiles. It retained the existing absolute event limit. The memory numbers include the Core and its replay indexes. A bounded input page does not imply constant memory for all histories.

Before adopting the paged path outside tests, require writer exclusivity, complete local and venue obligation coverage, explicit failure behavior through a moving head, release-build resource measurements and compatible migration controls. Revisit the active projection before extending the authorization horizon or evicting persisted market history.
