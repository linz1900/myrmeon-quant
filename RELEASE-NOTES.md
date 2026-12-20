# Myrmeon 2.3.1 for Windows x64 (unreleased local candidate)

**English** · [简体中文](RELEASE-NOTES_CN.md)

- [Desktop funds and risk](docs/desktop-funding.md) refreshes after submission. Periodic refresh defaults to off. Paper reads the receipt and account together. The desktop shows stop acknowledgements and refreshes the strategy state. [Restarting the same version](defect.md#paper-01) remains open. Simulation checks do not establish Live readiness.
- Controlled Spot accounts can return or split all eligible principal with statistics or untriggered loss limits enabled. Valuation refreshes after journal confirmation. Missing evidence or a latched breach still blocks funding. See [G01](defect.md) and the [development log](DEVLOG.md).
- Spot FIFO accounting now handles a complete earlier purchase received after a later one. Replays preserve the corrected lot order. Where an intervening sale prevents a safe reconstruction, reconcile the conflict before resuming.
- Personal orders expire at the deadline, including at the final send check. Registering a new market requires matching market evidence. USD-M margin tiers must cover the authorized range.
- Personal trades and strategies share an account ledger with separate accounting and permissions. Strategy budgets still require explicit review. Controlled allocation tests confer no Live authority.
- The `capital_management` dedicated pool mechanism is deprecated. Omit the field from new configurations and activate new personal accounts in the desktop. Keep the approved bytes and digest while an existing Service, reconciliation or outstanding obligation relies on them. Journal and ledger records remain independent of this setting. The upgrade does not automatically migrate or delete old configurations. See [which files to keep](docs/live-account-upgrades.md#which-files-to-keep).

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
