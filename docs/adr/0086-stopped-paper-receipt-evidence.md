# ADR 0086 · Show an unresolved PAPER receipt while stopped

Accepted on 28 December 2026. Extends [ADR 0074](0074-shared-paper-pair.md) for the existing shared PAPER checkpoint.

## Context

A real first sale can be accepted and filled while the next proposal still refers to the old position. The second proposal is rejected. If the Service stops before delivering the refusal, the surviving Worker image can still contain that proposal. Its last accepted cursor belongs to the sale. The rejected receipt carries a predecessor sequence. Neither sequence proves that the Worker consumed the refusal.

## Decision

Inspect the stopped installation once, without starting a Worker or opening a suffix store that might repair files. Bind the earlier pause and sibling, exact launch record, both recorded approvals, confirmed account witness, installed code, session, checkpoint, pending proposal, last accepted decision and restored Core outcomes. Attach the report to the unchanged detached row only. A different row cannot acquire the observation by reusing a display name.

A match reports a blocked receipt, the original economic epoch end, Worker input and accepted decision separately. Delivery and the last economic callback consumed by the Worker remain unknown. A failed match with incomplete evidence yields a generic block. A missing observation does not establish success. Preserve the original command replies, used grants and clean pause requirement. The report is calculated in memory and is never a new checkpoint, receipt or executable session.

## Limits and alternatives

Replaying the proposal could sell twice. Treating a submitted approval pair as a pause would bypass the prior owner. Deleting the pending entry would assert delivery without evidence. Keep all three operations unavailable. This reader can inspect only the two retained verified epoch ends. Revisit delivery when a non-sending consumer can prove its own identity and persist the exact response and cursor atomically. First admission and first actual write after a genuine pause retain separate review requirements.

[Service observation](../../native/myrmeon-runtime/src/paper_resume/receipt.rs) · [Process evidence](../../../plans/2.5.0/evidence/engine/worker.md)

[ADR 0101](0101-witnessed-paper-refusal.md) adds an isolated receiver when a test supervisor directly witnesses the withheld frame. It leaves this ordinary Service decision in force.
