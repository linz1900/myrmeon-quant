# ADR 0221 · Add one strategy during contract confirmation

Accepted for the local candidate following 2.5.0. Extends [ADR 0220](0220-account-funded-contracts.md). The membership restriction in that decision remains in force for ordinary renewals and unreviewed submissions.

## Context

Account-funded books remove the need for a cash transfer, yet a strategy discovered after the first grant could not join its task. Replacing the grant would invalidate independent leases. A separate membership write could leave a new permission in place after an interrupted activation.

## Decision

The [desktop contract path](../../release/runtime/Myrmeon.py) identifies one existing task and includes the original grant digest, task and new strategy in `definition.add_strategy_v1`. The user reviews that addition in the same confirmation as the new strategy. The configuration digest binds the fields. A draft or preflight cannot add a strategy.

[Core](../../native/myrmeon-core/src/capital/strategy_addition.rs) checks the current grant and the exact first-generation account-funded book. The existing owner, instrument scope, grant generation, risk ceilings, expiry and peer strategy assignments remain unchanged. An explicit transfer or a previous book is ineligible. A single journaled activation covers the addition and the new book. Until acknowledgment, the existing confirmed grant remains authoritative. A duplicate can retrieve the same receipt. A concurrent STOP or revocation still closes the affected execution path. A durable activation is distinct from successful Worker startup.

The capital checkpoint uses `myrmeon-capital-state/7` when it contains additions for the current generation. It preserves the original commands and verifies them against receipts, membership history and intervening extensions during restore. A replacement grant preserves the reviewed names under its own proof. Earlier checkpoints without additions retain their previous format. The capital journal keeps its envelope and adds contract fields. Older programs cannot be assumed to replay these events.

## Scope and tests

The ordinary personal desktop creates one task. An unlisted strategy cannot choose between multiple tasks implicitly. Existing named strategies, explicit transfers and position handoffs retain their own approval rules. A general membership editor, removal of running members and widening instrument permissions are outside this decision. Revisit the design if the desktop supports multiple active tasks.

See the [Core cases](../../native/myrmeon-core/tests/capital_management/desk/account_cash.rs), [owner cases](../../native/myrmeon-runtime/src/service/strategy_addition_tests.rs), [operator guide](../desktop-funding.md#start-a-cash-strategy) and [controlled competition](../../tools/check_shared_quote.py).
