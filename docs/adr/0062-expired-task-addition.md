# ADR 0062 · Review one additional Task on an expired desk

Accepted on 27 December 2026 for PAPER and LIVE_CONTROLLED Core. The controlled credential owner also checks the review before reserving a generation.

## Problem

A higher desk ceiling or a longer term does not establish who may draw the money. A review of existing obligations alone would authorize different proposed recipients under the same digest. Recreating the desk to add another Task could reset returns, losses or turnover.

## Decision

Keep the existing AUTHORIZE envelope. When the number of Tasks increases, [Core](../../native/myrmeon-core/src/core_grant_replacement.rs) requires a durably expired, unrevoked desk, clear evidence, no pending posting and the exact next grant generation. Add one Task with one previously unassigned strategy. Preserve the account, total ceiling, existing limits, memberships and rotation permissions. Do not add permission to contribute further principal to this Task. A change to the desk ceiling requires a separate review.

Use the digest of canonical JSON with schema `myrmeon-desk-task-addition/1`. The field `prior_review_sha256` binds the existing replacement review including financial revision and contract impact. The field `next_grant_sha256` binds the full parsed grant serialized by [CapitalGrant](../../native/myrmeon-core/src/capital.rs). The [credential owner](../../native/myrmeon-runtime/src/credentials/capital.rs) and Core check the same terms. Preserve ordinary renewal and member review semantics.

The review supplies no cash or execution permission. Post a separate draw against remaining limits, and require its own confirmation. Keep the allocation and ledger of the first Task.

## Verification and limits

[Task expansion tests](../../native/myrmeon-core/tests/capital_management/desk/task_expansion.rs) cover changed terms, wrong review, excess funding, retry, replay and retained financial history. See [G3 evidence](../../../plans/2.5.0/evidence/phase4/authority.md#review-of-one-additional-task). Revisit before active expansion, mixed limit changes, multiple new owners or LIVE. The [connected bridge](../../../plans/2.5.0/evidence/phase4/authority.md#connected-task-addition-and-lost-allocation-reply) used native confirmation and a separate lost-reply funding operation. Desktop interaction remains unqualified.
