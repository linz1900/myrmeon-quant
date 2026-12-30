# ADR 0074 · Pause a shared PAPER decision with two acknowledged orders

Accepted for private development on 27 December 2026. Extends [ADR 0071](0071-shared-paper-pending-ioc.md) without changing the version 3 request scope. [ADR 0068](0068-shared-paper-restart.md) still requires all other installations to have completed their own STOP.

## Decision

Use version 4 pause and resume requests for exactly two unfilled, acknowledged Spot BUY IOCs from one accepted decision of the same deterministic snapshot Worker. The original contract, authorization generation, two distinct native IDs, approved order identities and reserved terms must all match. Check the decision sequence against the installation boundary by subtracting the number of installed orders from its accepted cursor. Neither order alone represents that decision.

[Pause](../../native/myrmeon-runtime/src/paper_shared.rs) stores both pending rows in proposal order in the original sealed checkpoint binding. [Recovery](../../native/myrmeon-runtime/src/recovery/paper_settlement.rs) reconstructs the exact pre-fill state on a private image. Each submitted order requires one full fill and terminal. An original delivery contributes two events. A recovered delivery also requires its matching tape observation. Accept either writer delivering both orders, or the first delivering one complete pair and the second recovering the other. Reject a missing terminal, duplicate order, unaccounted resource, unexplained event or incomplete account evidence. The original ledger replay remains the only economic application.

[Resume](../../native/myrmeon-runtime/src/paper_resume.rs) uses the version 2 settlement witness. Replay binds each event to its order before constructing the witness. The admission check validates the shape and uniqueness of the links. Both new approvals cover the digest of the full witness, including the ordered event pairs and the settled ledger. A request that exchanges two fill references changes that digest. A version 3 approval cannot authorize the pair.

## Scope

This path refreshes the economic snapshot while preserving deterministic model state. It does not synthesize callbacks. Arbitrary sets of orders, two separate purchase decisions, partially executed orders, delayed fee callbacks and simultaneous activation of other Workers remain outside this decision. There is no LIVE authorization or desktop action.

See [the procedure](../../TESTING.md#two-pending-orders-in-shared-paper) and [process evidence](../../../plans/2.5.0/evidence/phase5/worker-checkpoint.md#two-pending-orders-in-shared-paper).
