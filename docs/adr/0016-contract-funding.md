# ADR-0016 路 Confirm initial funding and activation together

[简体中文](0016-contract-funding_CN.md)

[简体中文](0016-contract-funding_CN.md)

Accepted for the desktop candidate. One user decision can span multiple journal entries. Account permission alone never implies an allocation.

The [desktop coordinator](../../desktop/bridge/contract_funding.py) binds the account, strategy, amount, grant and expiry to the reviewed intent. It uses the existing owner lock, funding reviews and private control commands. A first grant covers one strategy. Existing scopes are preserved. ALLOCATE opens the book and draws from Manual. A matching book skips both funding commands. The strategy uses the normal native preflight and activation receipt.

Keeping separate receipts allows recovery by command ID when a reply is lost. A confirmed transfer survives a failed activation. Reversing it automatically would introduce a second unapproved movement. The desktop can continue a pending review when the same draft is opened. An unknown command remains unresolved until its original receipt is available.

[Regression tests](../../desktop/bridge/tests/test_contract_funding.py) simulate native replies. Revisit if the native owner offers an atomic combined operation.

## 2026-12-22 路 Position takeover (TRANSFER_POSITION)

An existing holding can be handed to a continuous strategy without new cash. `TRANSFER_POSITION`
is a capital command: the server resolves explicit source books and fixed-point quantities, moves
only free FIFO slices with their original fill reference, cost and unamortized entry fee, and
either reuses a zero-deficit destination book or opens a zero-principal allocation. One journaled
capital event is the atomic boundary; pending/ACK/receipt/replay rules are unchanged. A transfer
creates no cash, principal, profit or spending capacity; historical realized P&L stays with the
original book. Cross-book fill quantity and fee totals are validated on restore.

The desktop previews any needed grant renewal, the transfer and activation together. Activation accepts available transferred holdings without new cash. Each step has a separate receipt. A failed activation does not undo or repeat a confirmed transfer.

The desktop previews grant renewal when needed, transfer and activation together. Available transferred holdings allow activation without new cash. Each step has a receipt. A failed activation does not reverse or repeat a confirmed transfer.
