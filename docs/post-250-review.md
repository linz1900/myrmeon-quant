# Desktop and trading changes after 2.5.0

## Follow-up review

[Contract confirmation](adr/0223-idle-contract-review.md) now survives consecutive empty decisions from a running strategy. The service still rejects a stale review after an intervening order, cancellation or financial change.

- First use. An empty library offers the packaged example. An empty report list links to Backtests. A failed read has a separate retry. Manual order entry links to account setup when no account is registered.
- Balance display. Settings expires the success indication and rejects mismatched or inconsistent balance evidence. See [desktop funding](desktop-funding.md).
- Controlled strategy execution. Both ordinary native loopback products verify the private desk owner. See [ADR 0222](adr/0222-controlled-desk-owner.md) for scope.

## Implementation status

All seven items below are implemented in the local candidate. The original observations and estimates are preserved under the dated review. See [validation](../VALIDATION-2.5.0.md) for checked scope. Nothing on this page establishes publication or installation.

| Area | Current behavior | Limits |
| --- | --- | --- |
| Strategy membership | [First activation](adr/0221-strategy-membership.md) admits one new account-funded strategy under the existing grant. | One unambiguous task and an already allowed instrument. No separate membership write to recover. |
| Receipts | [My contracts](manual-live.md) isolates damaged records by ID and refuses management through them. | Missing results remain unresolved. |
| Orders | Unknown entries use an account-wide read before local dismissal and paging. | One restart on a changed snapshot. A service without the filter cannot prove an empty list. |
| Market status | [Data sources](capabilities/Market-data.md) distinguishes reader activity from observations by account, symbol and channel. | A five-second local reception window cannot certify exchange freshness. |
| Datasets | [Custom setup](research-workflow.md#find-a-registered-dataset) searches all registered metadata, returns totals and offers retry. | Pages of 50 come from a new full metadata read on each request. |
| Connectivity | Settings identifies the public Binance Spot BTCUSDT query, active route and attempt time. | A single user-triggered diagnostic with no credential checks. |
| Build identity | About uses native build metadata, verified selection and file digests. | The extracted package identifies its manifest. Verifying an installed ZIP identifier requires matching history. |

## Original assessment

Development review, 31 December 2026 UTC. The [account balance change](adr/0220-account-funded-contracts.md) and [simpler results view](research-workflow.md) are implemented locally. The following seven proposals were recorded before approval. Estimates cover focused implementation and checks, excluding release qualification. They are approximate and independent of trading volume.

## 1. Add a strategy to an active grant · medium to high effort

A first strategy can start without a principal transfer. That confirmation can name only that strategy. [Funds & risk](../desktop/src/pages/lane/FundingForm.tsx) can name multiple strategies when creating a grant, but renewal retains the set. The [owner](../native/myrmeon-runtime/src/service/capital.rs) does not accept an ordinary in-place expansion. The [contract entry](../desktop/bridge/contract_funding.py) correctly rejects an unlisted strategy. This creates friction when the next strategy was unknown at setup.

Show the proposed addition in the next strategy's own confirmation. Bind the change to the current grant, generation, task and exact new ID. Keep the existing ceiling, expiry, strategies, holds and revocation semantics. A draft must never change permissions. Before shipping, test A running while B joins, stale review, repeated confirmation, a concurrent revocation and restart between authorization and activation. A's original orders and reservations must still reconcile.

## 2. Isolate a damaged contract record · 1–2 engineering days

Reproduced with isolated records. In [submitted](../desktop/bridge/operator_live.py), malformed JSON was isolated but a valid JSON array or a string in place of a book caused an exception and hid a neighboring healthy entry from [My contracts](../desktop/src/pages/lane/ContractManagement.tsx). Validate and handle each file independently, including stage and file metadata. Return a read-only row with the affected identifier. Verify that healthy entries remain visible and malformed records cannot enable any action.

## 3. Include older orders in Pending review · 2–4 engineering days

Code review found that the [reminder](../desktop/src/pages/lane/ReviewInbox.tsx) reads the first 25 rows and [My orders](../desktop/src/pages/lane/OrderActivity.tsx) filters a page locally. Pending orders can sit outside that page. Query unresolved entries before pagination with account and contract identity, a stable cursor and the existing local dismissal rules. Test a lone unresolved order in position 26, arrivals during paging, restart and a second account. Show one reminder and keep the order accessible without polling the venue.

## 4. Distinguish a running reader from current quotes · 2–4 engineering days

An isolated [reader projection](../desktop/bridge/operator_live.py) copied one timestamp to two symbols. [Runtime](../native/myrmeon-runtime/src/service.rs) reports a reader timestamp and aggregate gaps. The [directory calculation](../tools/research/myrmeon_markets.py) cannot establish fresh quotes for each binding from these facts alone. This is a display limitation. It establishes no execution failure.

Keep the [market overview](../desktop/src/pages/capture/MarketDirectory.tsx) free of symbol entry. Show the evidence scope and age in details. Test one current and one silent symbol on one reader, two accounts with different states and a stale feed. Missing symbol evidence must remain unknown.

## 5. Find every dataset · 1–2 engineering days

An isolated 201-entry catalog returned 200 rows without a total from [research_datasets](../desktop/bridge/workbench_bridge.py). [Custom setup](../desktop/src/pages/research/CustomSetup.tsx) can present failed reads like an empty list. Add a searchable, paginated catalog with a total and an explicit retry on failure. Verify item 201 is selectable and distinguish a failed read from a genuine empty catalog.

## 6. Explain the connection test · 0.5–1.5 engineering days

Code review found that the [settings probe](../desktop/bridge/workbench_bridge.py) checks only the Binance Spot BTCUSDT public ticker. [Settings](../desktop/src/pages/Settings.tsx) can retain an earlier result on a failed call. Show the tested source and time, clear stale success on error and reuse source-specific checks where available. A successful public ticker read must imply nothing about another source, personal credentials or order submission.

## 7. Identify the running build · 1–2 engineering days

Code review found a static 2.5.0 version in the [bridge](../desktop/bridge/workbench_bridge.py). [Installed selection](../desktop/bridge/installed_selection.py) already verifies the selected slot and launch metadata. Show verified running and selected versions separately, plus a short verified package digest when available. Test two builds with one version string, a pending switch and missing metadata. Never infer the running binary from a changed pointer alone.
