# ADR 0105 · Verified Python event delivery during a PAPER pause

28 December 2026 · Accepted for private controlled tests only · Extends [ADR 0104](0104-paused-input-continuity.md) and [the callback comparison](../../../plans/2.5.0/evidence/engine/callback.md).

## Decision

An internal observer can record a delivery while strategy code misses it. Checking the final position, last event and number of fills would also miss a skipped intermediate order terminal. Permit one event-dependent experiment in a disposable shared PAPER owner. The ordinary Service retains its existing exclusion of external strategies for this transition.

The original Worker and the candidate must agree on enrollment, registered strategy, program, manifest, stream, original session and epoch. [The controlled receiver](../../native/myrmeon-runtime/src/worker/paused_fills.rs) checks an exact four-rule composition, the event subscription, pinned callback source, host and SDK, test interpreter and a staged temporary profile. The two allowed plans differ only in the fill count required to close. The [callback](../../tools/research/paused_fill_count.py) retains each fill and terminal position in order, with a distinct identity for each fill. Only a subsequent market evaluation returns the count. This fixture assumes trusted local files and interpreter. It provides no sandbox or attestation for arbitrary code.

Before releasing a checkpoint, [the test Service](../../native/myrmeon-runtime/src/paper_observer.rs) reconstructs the original callback cursor from verified Journal history, checks the sealed original engine and predicts the entire resulting engine. The Worker uses its actual Python process to apply the four selected rows to staged memory. Account and observer publication follow successful delivery. The Service verifies the account, engine, input history, receipt and observer together. It separately pins the callback register for rechecks on a newer pending proposal and after an empty decision. Publication does not transfer a lease. Keep both approvals, writer checks, current risk, executable depth and sibling isolation.

[ADR 0108](0108-paused-native-partials.md) adds an independently enrolled five-event comparison for a partial execution. The four-event profile stays available as a control.

## Alternatives and limits

Copying the final account would erase the distinction between the two policies. Trusting the new Worker's own digest would allow an incomplete event history to confirm itself. Replaying an arbitrary external callback could repeat its effects. The independent prediction is practical only for this bounded, deterministic reducer. It adds private verification work and requires a fresh test build when pinned bytes change.

See [the process evidence](../../../plans/2.5.0/evidence/engine/fills.md) and [test procedure](../../TESTING.md#paused-python-fill-policy). Reconsider broader enrollment only with independent outcome comparisons, safe retries and complete ownership evidence across partial fills, delayed fees, duplicates, other owners and service loss. Preserve [the unresolved receipt restriction](../../../plans/2.5.0/evidence/engine/receipt.md) and the existing single-Spot boundary.
