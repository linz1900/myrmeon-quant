# ADR 0174 · Missing simulator acceptance

Accepted 29 December 2026 for private Replay. Extends [ADR 0117](0117-offline-cash-audit.md) and [ADR 0097](0097-local-committed-reconstruction.md).

Preserve the existing strict audit. A separate read-only [receipt review](../../native/myrmeon-runtime/src/local_depth/simulation/committed/inspect.rs) handles a single lost acceptance from the simulator response. Bind the input, visible row count, exact Journal and ordered placement commitments to the original independent witness. Require the remaining response to match the observed tail. Use only the recorded order acknowledgment for that logical order. Compare the full reconstructed response to its placement commitment and the full staged replay to the durable stream before describing any pending effects or returning a projection digest.

A final transport handoff without either copy of the acknowledgment proves an outstanding obligation only. Replay the bound Journal and check the original approval and open handoff. Report the observed executions as external and unattributed with no financial result. Retain the freeze across the experiment. A repeated client identifier, same ticker or matching fills cannot establish the origin. Conflicting evidence or multiple gaps refuse the review.

The mechanism cannot advance a live cursor, commit receipts, freeze or release funds, establish freshness or authorize a Worker. A trusted parent still needs to preserve all independent commitments. An earlier proven prefix is insufficient for resumption. See [operator limits](../../LOCAL-CASH.md) and [controlled checks](../../../plans/2.5.0/evidence/engine/offline-cash.md).
