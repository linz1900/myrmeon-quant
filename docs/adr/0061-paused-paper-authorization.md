# ADR 0061 · Authorize a paused PAPER strategy after recovery

[ADR 0068](0068-shared-paper-restart.md) adds a separate version 2 experiment for one target with stopped siblings. The version 1 decision below remains exclusive.

Accepted on 27 December 2026 for the exclusive continuous PAPER prototype. The [controlled tests](../../../plans/2.5.0/evidence/phase5/worker-checkpoint.md#interruption-at-resume) exercise explicit pause and fresh authorization after two full owner replacements. This record confers no operational permission. Retain [ADR 0052](0052-paused-worker-commit.md), [ADR 0057](0057-managed-paper-catch-up.md) and [ADR 0060](0060-repeatable-clean-paper-restore.md).

## Observations

The [PAPER lifecycle](../../native/myrmeon-runtime/src/service_lifecycle.rs) supports installing a replacement version and reopening a sealed STOP for inspection. The inspection request can update the registry expiry. The original grant deadline therefore needs independent preservation. Replaying an old command can return an old success receipt without launching a session. Neither result proves current permission.

The [ordinary restart command](../../native/myrmeon-runtime/src/service.rs) advances the authorization generation and may reopen the entire Gateway. The [capital owner](../../native/myrmeon-runtime/src/service/capital.rs) excludes desk-funded strategies from automatic relaunch. The [paused comparison](../../../plans/2.5.0/evidence/phase5/worker-checkpoint.md#original-artifact-in-the-paused-contract) uses different modes for accounting and strategy execution. Exclude those modes from any combined grant.

## Decision and acceptance criteria

Use one ordinary PAPER strategy in an exclusive lane with a continuous deterministic built-in program, a local simulated venue and the ordinary Journal. Reject single execution, shared or manual books, capital-managed contracts, interval trading, external callbacks and model adoption in this experiment. Preserve support for these configurations on their existing paths. A shared lane needs independent Gateway authority before any partial reopening.

1. Record explicit pause intent and bind it to the installation, contract generation, original grant expiry, strategy definition, account and book. Close the strategy fence before capturing a verified final file and suffix. Bind the durable revocation, Worker exit, applied economic watermark, accepted decision, input cursor and Journal position to the same pause. Failed storage, an ambiguous earlier STOP or a later emergency command must leave the strategy blocked. A STOP reason cannot supply pause intent.
2. After two complete Service replacements, require fresh one-use confirmation for this pause, approved definition, writer, stream, current epoch and expected and target generations. Persist the attempt and approval consumption before launching a candidate. An interrupted confirmation cannot create a second candidate or renew the grant. Inspection remains separate.
3. Start a new authenticated session and preserve the original checkpoint. Isolate it from market input, callback and settlement queues, offline accumulation and proposal admission. Refresh the authoritative account snapshot at a verified durable head. A built-in strategy keeps its prior model state and decision cursor. Verify the new file and economic boundary together. A socket acknowledgement alone cannot advance the watermark.
4. At the final owner handoff verify the exact session, latest pause and revocations, unexpired rights, original obligations, external account coverage, current execution source and drained Journal head. Any intervening event invalidates a stale head. Reconcile before retry. The Core, Gateway, approval, registry and candidate must agree on the target generation. Retain the fence on any disagreement.
5. Supply one new market cut after handoff. Verify the resulting accepted decision in PostgreSQL against an uninterrupted control. Interrupt delivery and retry the same identity. Require one receipt, one economic effect and no repeated transport handoff. An expired grant, lost approval, later STOP, conflicting owner or changed source must prevent admission.

## Remaining qualification

The experiment cannot qualify a shared Gateway, an independent capital release, Python or Rust event callbacks or LIVE activation. Those need separate controls including the full [RV5 matrix](../../../plans/2.5.0/PLAN.md#rv5-paused-fills-and-worker-state). Maintain the distinction between a fresh account witness and a replayable historical cut.
