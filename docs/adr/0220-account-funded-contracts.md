# ADR 0220 · Account cash at order admission

Accepted in the development workspace after 2.5.0. Extends [ADR 0212](0212-shared-recovery.md) and replaces the upfront allocation requirement of [ADR 0217](0217-contract-cash.md) for new ordinary desk cash contracts. No in-place migration.

[ADR 0221](0221-strategy-membership.md) subsequently allows an explicitly reviewed addition during activation.

## Problem

Requiring a positive transfer before a strategy can run conflates accounting ownership with an order's use of cash. The free amount of a single book and the remaining principal budget can both differ from the balance available to a new order.

## Decision

A personal desktop cash strategy without an explicit initial allocation or a position transfer can use an account-backed book. The [review](../../desktop/bridge/contract_funding.py) binds a unique permitted task, a stable book identity, the order limit and the original grant. A first grant names one strategy and has a finite task ceiling. Its maximum is the minimum of the configured account cap, free desk cash and the applicable venue draw limit. The unbounded placeholder cannot authorize an unlimited grant. An existing grant must already name that strategy. A new grant and activation have distinct receipts even when one user confirmation covers both.

The [encoder](../../release/runtime/Myrmeon.py) binds account_task_v1 and shared_quote_v1 to the configuration digest. The [owner](../../native/myrmeon-runtime/src/service/capital.rs) and [Core](../../native/myrmeon-core/src/core_capital.rs) verify the book before activation. A new book has zero contributed principal. The activation event creates it without a transfer. A replayed confirmation returns the original receipt. Renewal preserves task, book and funding mode. The revolving book marker account_free_v1 is omitted for older records.

[Order admission](../../native/myrmeon-core/src/shared_cash.rs) reserves from eligible free quote in the same domain. It accounts for previous deployment, including other books sharing the task and manual exposure under the account ceiling. Fees, margin and unresolved obligations keep their original reservations. Journaled source amounts make a draw reproducible. Realized profit and loss stay with the strategy. A loss against drawn account cash does not imply a negative dedicated principal balance. Unpaid obligations still block reuse of the affected funds.

The desktop shows the owner's available balance on a current matched observation. The funding page also checks the financial revision. Neither the sum of book capacities nor a grant's unused allocation is an account balance. A strategy with zero initial principal has no meaningful percentage return on that denominator.

## Alternatives and scope

Automatic transfers would make the amount idle at activation depend on which strategy happened to start first. Removing the books would lose strategy-level accounting. Retaining the original books also keeps late fills attributable after expiry or termination. Explicit allocations, existing dedicated or shared contracts, inventory transfers, manual tickets and USD-M keep their own terms. Extending a running grant to a new strategy requires a separate design. A cash-only archive without draw history cannot reconstruct these orders. Older readers cannot be assumed to understand new records.

## Evidence

See [account book cases](../../native/myrmeon-core/tests/capital_management/desk/account_cash.rs), [loopback checks](../../tools/check_shared_quote.py), [validation](../../VALIDATION-2.5.0.md) and [operator instructions](../desktop-funding.md). Revisit the decision if grants gain mutable membership or a different settlement model.
