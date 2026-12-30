# ADR 0101 · Receive one witnessed PAPER refusal without a trading lease

28 December 2026 · Accepted for private controlled fixtures · Extends [ADR 0086](0086-stopped-paper-receipt-evidence.md). The [first placement rules](0088-shared-paper-first-placement.md) remain in force.

## Problem

A strategy may have a pending decision even when Core already rejected it. The last saved Worker state cannot distinguish a frame held by the writer from one consumed just before the process died. Re-evaluating the proposal risks a second sale. Granting authority to the next process would bypass the pause requirement.

## Decision

Leave ordinary Service recovery stopped. A separate [test supervisor](../../tools/paper_held_rejection.py) can prove the narrower case. It captures the exact held frame, live process identity, installed code, session and sealed checkpoint while the transport barrier is closed. It requires the final non-clean EOF image to match the captured bytes with just the next generation and its recomputed seal. It confirms the loss of the writer and Worker, the original registration, both spent reviews and the absence of a new pause. It pins one request outside the disposable receipt directory using the first stopped replacement's observation and the original epoch read from PostgreSQL.

The [receiver](../../native/myrmeon-runtime/src/worker/held_rejection.rs) runs in the same Worker binary with both controlled fixture features. It takes a directory lock, verifies the request, decodes the checkpoint copy and checks the complete nine-row interruption against the confirmed head. It recomputes both original decision identities, matches the exact pre-socket frame and reuses the stopped Service checks. Only the one pending refusal can enter the [shared receipt transition](../../native/myrmeon-runtime/src/worker/receipts.rs). A conflict leaves both private maps intact. The receiver constructs no strategy engine and has no connection to a Service or Gateway.

Write the exact refusal, the emptied pending set, the request identity and the separate cursors to one non-executable document with the existing durable replace and readback routine. Require an initially empty slot for the first publication. A read never initializes it. Require exact prior bytes on retry and compare the supervisor's retained result digest on the second replacement. A second writer cannot publish over a result. An interruption before save can repeat private matching. The single durable publication is the externally visible effect.

## Consequences

The input checkpoint keeps its last processed input and accepted decision. A separate cursor names the frame received by this isolated owner. The original delivery and last consumed economic callback remain unknown in the Service. Neither the resolution nor its digest is a pause, authorization, executable state or input for Service recovery.

Trust is limited to the surviving parent with exclusive custody of one fixture directory and the observed writer barrier. An operator-supplied digest, a copied directory or a deleted history cannot establish that custody. Ordinary users cannot use this test path to repair a session. The proof does not cover arbitrary layouts, machine power loss, independently lost custody, or callbacks racing an authorized handoff.

[Process evidence and outstanding work](../../../plans/2.5.0/evidence/engine/receipt.md) · [Test procedure](../../TESTING.md#witnessed-paper-refusal)
