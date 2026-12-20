# Live account upgrades and rollback

## Identify the original owner

Review an existing account in place. Match the environment, venue, verified wallet, product and responsibility scope, then check the credential revision, approved Service digest, Journal and current writer generation. Another API key, nickname or instrument can refer to that same wallet. If ownership conflicts or verification is incomplete, suspend new risk for that wallet and reconcile the discrepancy before proceeding.

Use one recovery owner and Journal per wallet and responsibility scope. Inspect `manual_operator`, `funding_source`, `strategy_grants` and `required_components` together. Use the rows below to verify evidence on that owner.

New preparations and new Live approvals must omit `capital_management`. Never edit an approved file to qualify it for a new review. Use a matching launcher and native build together.

| Reviewed account | What to verify |
|---|---|
| Personal | The desktop account review binds the manual operator, manual book, account watch and recovery configuration. Empty static grants alone prove nothing. |
| Fixed strategy | Match each original grant, strategy, program, funding limits and required Worker. Preserve the original recovery obligations. |
| Legacy dedicated pool | Verify the original approved `UNALLOCATED` source and keep its funding records, approval and scoped delegation. Do not create a manual balance or use the old configuration to authorize another account. |

For a new personal account use desktop account activation. Review strategy limits, task scope, reinvestment and expiry separately. Keep existing cumulative limits. A connection, restart or return of funds grants no additional spending authority. Do not assume automatic migration, revolving credit, permission to withdraw funds or simultaneous independent USD-M positions. Resolve product-specific restrictions before enabling a new operation.

The personal book (`desk-tickets`) remains under local operator control. The desktop will refuse a strategy draw from a personal Live account before consulting legacy grants. Keep using the original order ID for reconciliation. Do not switch the funding source or create a second account owner to retry.

Allocation, top-ups, splits, returns and separately confirmed activation from the personal book have been exercised only in the isolated Binance Spot `LIVE_CONTROLLED` fixture with quote-currency fees. An allocation receipt proves only the transfer. Contract preflight has its own expiry and must be followed by explicit confirmation. After an interrupted confirmation, query the original command. A recovered contract receipt does not restart a Worker. A persisted loss or statistics record can still block these transfers even when no threshold has tripped. Keep that record intact.

A fixture receipt grants no Live authority. Existing fixed programs retain their reviewed limits. Only the original approved pool can use the [legacy Live grant procedure](lane-operations.md#set-up-a-capital-managed-live-owner).

## Which files to keep

- **Approved configuration.** Keep the original bytes and digest for as long as an existing Service, reconciliation or an outstanding obligation depends on that approval. The original may contain `"capital_management": true`, `"capital_management": false` or no field. Even removing an explicit false can change the approved digest.
- **Duplicates and drafts.** The field alone cannot tell you whether a file is safe to delete. Once you verify there are no references to the copy and a trusted original is available, you need not keep the duplicate. Unused, unreferenced drafts need not be kept either. If dependencies are unclear, verify them before cleanup. The upgrade does not automatically migrate or delete these files.
- **Journal and ledger data.** The economic checkpoint also uses the key `capital_management` for persisted ledger state. Preserve that object and the Journal's `CAPITAL_MANAGEMENT_INSTALLED` records. Neither supplies a configuration option or grants authority to another wallet.

## Decide whether the previous build can resume

1. Reconcile opening balances, deposits to each book, actual returns, fees, losses, reinvestment, protection levels, open contracts and in-flight orders with the original Journal. Preserve command IDs and receipts. Record the last durable event and verify the previous writer has exited before replacing it.
2. In an isolated read-only rehearsal compare full replay with checkpoint plus all later events. Repeat after a second restart. Compare balances, outstanding principal, task totals, protection state, order ownership and receipt uniqueness. Stop on missing evidence or any mismatch.
3. Check Spot settlement order across the checkpoint boundary. A late purchase can carry the versioned `spot_fifo_before_v1` insertion anchor. Preserve the anchor where recorded and leave older events without it unchanged. Compare the ordered lots, remaining cost basis and realized profit after sales. An older reader that silently ignores the anchor can produce the same quantity with a different cost basis. Block rollback if the reader cannot honor these events.
4. Use the previous build only if it reads every persisted format and reproduces the complete current state. If a later event is incompatible, use a compatible build or fix forward. Never replace later funding or fill records with an earlier snapshot, repeat a settlement or resend an old order.

Keep reconciliation, report intake and eligible cancellation available while new risk is suspended. A program rollback cannot reverse transactions. These checks describe operator review and do not perform a migration.
