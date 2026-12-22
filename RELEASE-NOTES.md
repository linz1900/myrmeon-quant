# Myrmeon 2.4.0

**English** · [简体中文](RELEASE-NOTES_CN.md)

Position transfers preserve lot costs and fees. The desktop distinguishes contract activity from unconfirmed orders and suppresses console windows for native status queries. Polymarket diagnostics now classify ambiguous replies without retrying the order. [Validation and limits](VALIDATION-2.4.0.md)

Personal accounts support a reviewed P1 handoff. Keep a compatible reader for Journals containing this recovery event. Fixed Python probe quoting in Windows PowerShell. See [ADR 0021 · Recovering a candidate switch](docs/adr/0021-candidate-maintenance.md)

**Cash strategies** · The desktop can activate a reviewed Python or Rust process on the native Worker. A registered Polymarket outcome can be used for the first grant. Transaction records use the selected account. Event review now shows one order at a time.

**Transaction records** · Account orders combine one-time and strategy orders for the current service, newest first, 25 per page. Expand a row to inspect fills. Binance and Polymarket check instrument precision on new orders. MCP can [draft a contract](docs/contract-generator.md) for review.

**Fee handling** · Omit `fee_upper_bps` on a manual ticket or continuous contract to use the registered reserve basis. On first setup Binance reads signed symbol commissions for the selected account and rounds the highest supported rate up to whole basis points. Polymarket uses the market schedule. A supplied contract ceiling is checked during review. Paper and Replay share simulation fee calculations. No fee query runs in the order dispatch path. Refreshing a Polymarket quote updates the draft, not an existing registration. Running accounts do not automatically replace registered reserves.

**Windows** · Order receipts now show delivery status separately from account connectivity. Eligible fixed GTC limits can proceed without a local book. The primary desktop Reader can reconnect and rebuild its book. See [order handling](docs/manual-live.md).

**Recovery** · Deploy Service and Journal together for [emergency recovery](docs/adr/0015-risk-journal.md). Preserve pending risk journal files. See [PostgreSQL setup](docs/postgres-service.md). Funding now distinguishes an exited service from an unconfirmed status.

**Database** · Journal and service use a paired idle probe. Test both binaries together. Automatic local database startup is pending.

**Account status** · Separate database and legacy-service notices, account strategy totals and on-demand historical P&L. Consumers of `strategy_performance` should request `--action status --performance historical`. [ADR-0014](docs/adr/0014-status-history.md)

For verified Binance Spot and Polymarket cash accounts, the owner may set, raise, lower or disable daily loss and drawdown limits individually on the account, Manual or a strategy book. Existing triggers survive edits. Resume requires separate confirmation. [ADR-0011](docs/adr/0011-owner-loss-controls.md)

[ADR-0012](docs/adr/0012-desk-cancellation.md) The owner can cancel an identified cash strategy order under its current contract, including after expiry, revocation or renewal of the same Grant. Cancellation reuses the service deadline, contract, allocation, grant generation, order revision and journal receipt. Automatic wind-down still requires a lease and approved exit terms. Group exit readiness checks the lease too.

Revolving books defer the buy fee for open units. When POL costs lack a conversion, settlement is pending or attribution is uncertain, net profit and return are unavailable and alerts pause. Reporting leaves principal, fee liabilities, settlement and transfer eligibility unchanged.


## Breaking change requiring account reinitialization

**Reconcile actual exchange state before resetting.** Stop previous writers and check balances, holds, outstanding orders, partial fills, positions, fees, unsettled claims and margin obligations. Do not cut over with unresolved exposure. Use an empty, isolated database and fresh approvals. Prior profiles, contracts, events and checkpoints are not imported. No existing data is deleted automatically. Follow the [reset procedure](docs/live-account-upgrades.md).

- One request ID binds to one set of terms. Conflicting previews and receipts cannot take over the original order. Manual principal approvals and contract activation share a rollback-resistant clock. Replay checks the same principal constraints as submission.
- A non-quote redemption without a conversion marks the affected book’s result as partially valued. Old redemption checkpoints require reinitialization. Gains do not block transfers of verified free cash.
- [Cash books](docs/cash-books.md) retain the current grant and task limits. The owner can change the budget and expiry in a single review. Separate profit settlement, reinvestment policies and duplicate continuous cash contract principal are removed. Renewal preserves charged losses and cannot move funds or restart trading.
- Binance Spot and Polymarket share a desktop account opening. Manual retains funds and positions. Each manual request requires confirmation. Continuous strategies require a separate principal grant and contract confirmation. Funding alone cannot launch a strategy.
- After a cold start, recover economic state and orders. The writer treats previous time-limited static Live leases as closed, even if their deadlines appear to be in the future. New trading requires a fresh review. Receipts and restart commands cannot renew them.
- Expiry closes a specific generation across clock rollback and restart. USD-M retains its separate margin liability rules.
- Binance Spot, Polymarket and Binance USD-M use native manual requests for Live `SINGLE_EXECUTION`. Preview, confirm and reconcile by request ID. This removes the static single-order Worker path, review-time limit repairs and replacement of old operator approvals. Standalone single-shot strategy tests remain available in Paper and controlled simulation.
- Static continuous strategies cannot receive manual orders on their existing grant. USD-M shares the manual account identity and keeps fixed margin books outside cash funding. AI clients can only propose Live orders.

- [Desktop funds and risk](docs/desktop-funding.md) refreshes after submission. Periodic refresh defaults to off. Paper reads the receipt and account together. The desktop shows stop acknowledgements and refreshes the strategy state. Restarting the same version remains open. Simulation checks do not establish Live readiness.
- Controlled Spot accounts can return or split all eligible principal with statistics or untriggered loss limits enabled. Valuation refreshes after journal confirmation. Missing evidence or a latched breach still blocks funding. See G01 and the development log.
- Spot FIFO accounting now handles a complete earlier purchase received after a later one. Replays preserve the corrected lot order. Where an intervening sale prevents a safe reconstruction, reconcile the conflict before resuming.
- Personal orders expire at the deadline, including at the final send check. Registering a new market requires matching market evidence. USD-M margin tiers must cover the authorized range.
- Personal trades and strategies share an account ledger with separate accounting and permissions. Strategy budgets still require explicit review. Controlled allocation tests confer no Live authority.

# Myrmeon 2.3.0 for Windows x64

## Build 29

The workbench supports manual entry, Agent proposals and pasted contracts. Review and confirm personal orders in Myrmeon. Receiving a proposal sends no order to a venue.

- Added diagrams for order entry, real-time execution and incremental account updates.
- Removed the generated personal order-count limit. Explicit and unclassified limits stay in place.
- Eligible Polymarket personal accounts reconcile available cash against verified wallet evidence. External holds reduce capacity without creating strategy orders.
- Indexed order changes reduce repeated work on the execution thread. Recovery rebuilds derived indexes and verifies outstanding obligations.
- Optional Polymarket private notifications can wake existing order checks. They remain off by default.

Local verification covered simulated orders, partial fills, cancellation, restart and installation. No live funds were used. One Reader disconnect during restart testing remains under review.

## Build 28

- Added a visible Restore account action for personal accounts. Maintenance recovery checks the original ledger, private operator binding and current account evidence. Emergency stops stay active.
- Separated personal account defaults from order amounts and retained explicitly configured risk limits. Eligible manually priced resting limits no longer inherit a signal deadline. Market-dependent checks still apply.
- Added personal order timing diagnostics and overlapped connection setup with allowance checks. Validation used local fixtures. See [recovery and compatibility](docs/manual-live.md#personal-requests-and-recovery).


- Personal order tickets can wait for the first account check. Expired requests require a new confirmation. The desktop distinguishes account checks from order decisions and shows specific protection reasons when recorded.
- If a writer fails before it can establish how many bytes reached the venue, the service preserves the pending liability for reconciliation.
- New personal accounts submit reviewed requests directly to the native order service without a strategy Worker. Repeated confirmations use the original request ID. Existing owners keep their original Journal and approval scope. Validation used local exchange fixtures only.

- Personal order tickets support Binance Spot and USD-M market and limit orders, Polymarket immediate buys and sells with price protection, and resting limits. New personal accounts reuse one funded personal allocation across successive orders. Review local limits before submission and cancel an older resting order from its original Activity entry. Additional strategies use separate allocations. My contracts supports scoped STOP, cancellation and reconnection. Activity follows the selected contract across ticket generations. [Scope and recovery](docs/manual-live.md#reuse-a-personal-account).

- One desktop supports personal orders and strategy imports in the current Windows login. Sealed operator profiles remain optional.
- Agents can write order, strategy and change drafts with `propose_contract`. The desktop checks the selected contract and order revisions before applying confirmed changes. Existing grants are retained. Agents submit Live order requests as proposals even when an older execution grant exists.

- Trading records show localized order states, page filters, fill and transport
  timelines, and verified rejection categories. Open Decisions for local refusals
  before an order existed. In My contracts select a submitted contract
  and expand an order to review cancellation of its unfilled remainder. A fresh
  status and explicit confirmation are required. Refresh to verify the outcome.
  Journal views retain the first and latest 31 events per order and indicate
  omissions. Old records without specific evidence show an unspecified reason.

- External Python and Rust strategies can opt into individual order and
  fill notifications and retain bounded strategy state in checkpoints.
  Existing snapshot callbacks remain available. See [custom strategies](docs/custom-strategies.md).
- The source tree includes a local process benchmark in `tools/check_callback_performance.py`
  for callback round-trip latency and throughput. It measures synthetic
  messages with a resident process and excludes venue latency.
- Under the [RSI Charter](RSI-CHARTER.md), an explicit veto from the
  assigned Meta-Researcher pauses research on the current objective until
  the reviewer withdraws it or the user directs resumption. This coordination
  rule grants no control over orders or reconciliation.

The source candidate adds a Python Paper callback host and a three-route
Replay and Paper regression. It includes cost estimates, timed reduction
quantities, optional scoped cancellation during wind-down and offline
tools for linked exits and coordinated multi-leg reductions. See
[custom strategies](docs/custom-strategies.md), [operator actions](docs/wind-down-design.md),
[local order groups](docs/local-order-groups.md) and [schedules](docs/exit-schedule.md).
Service-managed exit groups persist through the economic Journal. Operators
can opt in to a sequential handoff of eligible resting exits during Close
and stop. A separate Paper process coordinates multiple simulated accounts
and recovers pending confirmations. No external account service receives
instructions from that simulator. Venue execution remains unverified.

Continuous strategies can vary the averaging period, entry test, position target or budget, and local stop and take-profit levels. Supported conditional orders can bind one approved parameter at submission. Existing resting orders keep their submitted terms. See [Adaptive decisions](docs/capabilities/Strategy-and-learning.md#adaptive-decisions).

The operator can prepare first-owner Polymarket, Binance Spot and single-asset one-way USD-M contracts. The default preparation does not start execution. Existing owners and recovery state are preserved.

See [First Polymarket connection](docs/lane-operations.md#first-polymarket-connection) for prerequisites, review and recovery. Local tests use simulated account responses. No funded trading was performed.

## 2026-12-21 · Fill ordering and Windows regression

Polymarket retains native fill IDs for deduplication. Recovery sorts verified fills collected together by block height and numeric log index. Polling orders only the receipts for one order in the current pass, still bounded to two transactions. Existing journal entries are unchanged. Live arrival across polls and orders, and correction after FIFO lots have already been consumed, remain unresolved. Identical principal commitments under every arrival order have not been demonstrated.

## Archive an unused Polymarket service · unreleased

Only the local wallet wizard can retire a reviewed legacy Polymarket opening. The same wallet gets a new credential revision with trading disabled. An independent new opening, Grant, allocation and strategy contract each need confirmation. [ADR-0013](docs/adr/0013-polymarket-handoff.md)

## Windows shutdown report polling

A temporary sharing violation on supervisor-report.json interrupted shutdown observation. The launcher now retries only the read within its existing deadline and verifies launch and command IDs. A test supervisor that already exited no longer masks the first error during cleanup. Six launcher identity checks passed. The USD-M restart, synthetic fill and shutdown rerun passed. All 54 accept.py stages ran in segments on Windows with PostgreSQL 16.15. The original package reported PostgreSQL 17.12. The final 12 stages used the corrected launcher and the same native build. The expiry case passed with durable expiry and explicit exit. Browser checks passed 16, manual replay passed 15 and Tauri IPC passed 5. This is an uninstalled candidate.


## Desktop account setup and connectivity

Authorize trading directly from the selected account in Settings. The first order or contract provides the market details. The desktop distinguishes exchange connectivity from local permission and follows the selected proxy. See [installation options](INSTALL.md).
