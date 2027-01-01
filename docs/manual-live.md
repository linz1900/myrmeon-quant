# Manual Live contracts

## Read the submitted amount

For a budget buy, **My orders** shows the original spending limit in its currency. Filled shares and released money can change while that limit stays fixed. A quantity order keeps its quantity. If the exchange allowance is too small and the service proves that no bytes were sent, check the asset allowance in the wallet. The application does not change it. An uncertain result still requires checking the original order.

## After you submit

Open an account-bound single-order proposal or fill out an order ticket. Eligible drafts prepare market data automatically. Check the price, size and expiry, then choose **Confirm and submit** once. Registration alone never submits a ticket. Open **Receipt details** for the request reference. Use **My orders** for delivery and fills. Use **My contracts** for strategy status. An initial allocation or account activation is explicitly described when required.

A **Confirmed unsent** order can include the local reason in **My orders** and the associated contract. For example, a failed risk check says that the order did not pass the final check. It does not identify a shortage unless the service has evidence of one. Older records may have no specific reason. An **Unknown** result still needs the original order checked before any resubmission.

For unresolved history, follow **Review orders** from account settings or open **My orders → Unknown**. In the local candidate the prompt covers pending entries across the account and appears once per new local review. **Unknown** filters before pagination. Other order filters are page-local. The service checks the original request and contract. If the list changes during loading, the desktop starts over once and then offers a refresh. An older service that cannot supply the filter shows an error. **Delete** removes the local review task after confirmation. The original order remains in **All**, including its outstanding holds. It does not cancel a venue order. The desktop stores opaque markers in this profile. A change in execution, fees, reserves, released amounts, liability, cancellation or delivery can make that order appear again. Refreshing an unchanged record leaves it hidden. On upgrade the first matching snapshot preserves a previous dismissal and sets the baseline for fields the older version did not record. Unchanged held history has no periodic scan. Use **Refresh account connection** for an explicit fresh check. A Binance -2015 refusal can involve the key, allowed IP or product permissions.

In **My contracts**, an unreadable local receipt is listed by its identifier without action buttons. Other readable contracts remain available. A missing final result means the original submission may still be unresolved. Check that request before taking any further action.

After first activation the ticket uses the saved account settings. A specific first-order cap stays with that draft. A new ticket starts without that special cap. Submitted orders from the ticket, an import or an Agent proposal refresh the selected account's cached order and review lists. If an intervening trade changes the reviewed account, review the draft again before submitting it.

## Available balance

The account summary reports manual buying capacity before individual contract checks. A stopped gateway can still report cash. Open Balance details for desk and eligible strategy cash. Do not add the exchange balance to that total. During STOP or recovery with known order reserves, Funds & risk may still show a recently verified amount in read-only mode. This display cannot enable orders or transfers. If verification expires, refresh the account to check again.

## After an interrupted submission

Use the original request ID and review digest to read the existing result. A repeated confirmation of that request must not generate another submission. If its result is UNKNOWN, keep the ID, funding hold and fee allowance. A different economic intent uses a fresh review and can use the remaining verified resources. Even on the same instrument a new same-side order can be independent. A crossing price or a sale whose cost basis depends on an unconfirmed purchase can prevent submission.

The account's explicit STOP and the original grant still apply. An account refresh or completed history scan cannot authorize trading. Acknowledgement, partial fill, cancellation of the remainder and final posting are separate events. See [execution protection](execution-protection.md).

See [operator controls](wind-down-design.md) for order status, manual
cancellation and staged wind-down. A reviewed continuous contract may
opt into `wind_down.handoff_protection` when the user chooses Close and
stop. The workbench warns that a local interruption after cancellation
can leave the position unprotected. Existing contracts default to off.

## Pending capital-backed orders in 2.5.0 development

While a strategy placement is queued, a change in account risk can invalidate that placement even if the restriction clears before the gateway writes. A valid lease may remain usable for a fresh decision. No extra approval step is required by this check. Keep earlier uncertain attempts under reconciliation.

## Live accounts and order authority

**Breaking change.** Before initializing a new profile and empty Journal, stop all previous writers and reconcile actual exchange balances, holds, positions, open orders, fills, fees and pending settlement. Keep the old data offline. See [Trading account reset](live-account-upgrades.md). The application refuses incompatible records and never replaces an expired approval during order confirmation.

A manual ticket uses one `SINGLE_EXECUTION` request. The desktop, imported orders and operator CLI use the same native `PREVIEW` and `SUBMIT` operations. The preview binds the exact order to the account and its current authorization generation. Confirmation permits that order once. The Service records its request ID and sends it through the account's normal risk and order checks. It creates no strategy Worker for the ticket.

A `CONTINUOUS` strategy has its own program, authority, budget and Worker. Both kinds of request use the same account ledger, reservations, order management, Journal and reconciliation.

### When you need to confirm again

| Action | Your decision |
| --- | --- |
| Start a new continuous contract | Review the contract and confirm activation. Its Worker can act within those terms without asking you to confirm each signal. |
| Submit one manual ticket or an Agent proposal for a Live order or change | Review the exact request and confirm it in the desktop. A new proposal needs a new decision. |
| Inspect orders, fills or decisions | Read only. Opening history cannot start a Worker or release a stop. |
| Recover an interrupted account | Use Connect / restore account. Check the original order before submitting again. A waiting request from the previous process needs fresh review. Recovery cannot renew expired authority or clear a user emergency stop. |

The engine checks limits and current authority automatically. A refusal is recorded or shown to you. It does not ask for a second approval to override a risk limit. A Binance market ticket requires an explicit order cap. See the ticket settings below for the rules on inheriting account limits.

Open the installed desktop yourself. It uses the saved configuration and data roots.
No Agent or additional Windows login is required. Configure the account in Accounts
and the local Journal in `<ConfigRoot>/pg.json`. Personal receipts, pinned callbacks
and owner lanes live under `<ConfigRoot>/personal/`. Use the original workspace for
existing owners. The first-owner flow refuses a second owner on an active account.

Open Strategy center → Live trading. Its account strip uses the same current-account
result as Settings → Accounts. Choose the account explicitly on first use, even if only
one is listed. The desktop remembers a selection while the account remains listed.
If it disappears, choose again. Accounts that have never been
enabled are marked view-only. Choose Order for a market or limit ticket, Import
contract for a strategy or single order, My contracts for strategy controls, or
My orders for the selected account’s orders. Review shows a summary.
Only Confirm and submit initiates an existing operator handoff. A ticket's
initial receipt is in its details. Opening a new draft does not cancel an order.

### Reviewing live records in 2.5.0 development

Open **My contracts** and choose **Live trading records**. Select a run to inspect performance, positions, orders and fills, including fees. Strategy runs also show decisions. The history is read-only. It covers a strategy or manual book and can span contract versions. For a single order's original contract, start in **My orders** instead.

With an account selected, only its runs appear. Clear the selection to browse prepared records by their recorded account. Use **← My contracts** to return to the contract list.

### Finding the original strategy in 2.5.0 development

Select an account and open **My orders**. Personal tickets show `manual`. Strategy orders show the strategy name and, when available, the original contract version. A strategy named `manual` still carries a strategy label. Select the strategy link to inspect that order under **My contracts**. Choose **All contracts** to return to contract management. Order inspection is read-only. In the development version a filled order can still be inspected after a managed subscription expires and a later version takes over the same book. The order remains attached to the version that submitted it.

In the original contract, select **Orders**, **Fills** or **Decisions**. Orders shows the number of orders with unresolved obligations, including filled orders still awaiting settlement. Fills shows the price, quantity, fee and currency. For multiple pages, choose **Calculate fees across all fills**. Totals are separate for each currency. A change of contract or Journal revision stops the calculation. If the order page predates the Service status, the Spot summary stays hidden. Select **Refresh history** to read both again. Expand **IDs** for the venue trade ID. Check the time label before comparing a fill with a statement. Decisions include accepted and rejected proposals. If a new Journal entry arrives between pages, select **Refresh history** to verify the contract again and return to the first order page.

If the original receipt cannot be verified, the view keeps the ownership recorded at order entry and marks the status unavailable. An external or unassigned row cannot be treated as a personal order. If the list is incomplete, check the account's trading records and original receipts before acting. The mixed list requires the registered personal account service.

### Personal requests and recovery

Manage the account from **Settings → Accounts** or the Live account strip.
Use **Connect / restore account** to reconnect the registered Service or start
its supervisor. The desktop verifies the current native service registration,
credential revision and approved configuration digest. Historical receipts
and launch markers cannot establish account ownership. Refreshing the page
only reads status. Recovery checks the Journal and exchange evidence before
accepting new risk. Check prior orders in My orders before submitting again.

If offline venue exports are absent, this recovery path requires a verified
Journal, a fresh matching account check, no outstanding responsibilities
and only proven-unwritten orders (or no orders). Missing evidence for a
sent order still blocks recovery. A maintenance stop must match its durable
record. Its release is journaled before sending can resume. User emergency
stops and other protection stops remain effective. Earlier binaries cannot
replay PERSONAL_MAINTENANCE_ENDED. Keep a compatible reader and never
replace a newer Journal with a backup.

If the configured trading database is unreachable, the account action says that
no new order was submitted by that recovery and asks you to start the configured
database and retry. It must not be read as proof that there are no old orders.
This source version does not launch a database script: a loopback address in
`pg.json` is a connection setting, not a trusted record that Myrmeon owns the
cluster. Authentication, missing database, permission and ledger/schema errors
are reported separately without exposing the password or connection string.
When venue evidence is missing, the blocked-recovery message names the missing
venue tape/terminal or account snapshot; a successful balance comparison does
not replace that evidence.

A normal maintenance STOP is separate from a user emergency stop. A supervisor
may exit a maintenance-stopped writer with incomplete recovery only after the
same maintenance reason is durable in the ledger, the auth generation matches,
both send gates are stopped, no events are pending, and the produced Journal
prefix equals the durable prefix with nothing retained. The replacement
supervisor starts stopped from the same Journal; it does not inherit send
authority. If the maintenance-end event is durable but the old stop file was not
archived before a crash (or was archived just before the crash), explicit
recovery validates that exact unstopped/sequence state before continuing.

中文入口为「设置 → 交易账户」或实盘页顶部账户行。只有当前账户的「连接 / 恢复账户」可用，
历史回执只供核对。查询不会自动恢复发送，恢复动作不会重发历史订单。已紧急停止时
不显示普通解锁动作。普通下单沿用账户已保存的限额和真实费率。价格带留空表示未启用。
升级前先核对交易所实际账户状态。旧授权和旧账本不能导入，详见[重新初始化说明](live-account-upgrades_CN.md)。

For a new account, review the opening balances and account policy first.
Account activation sends no order. Review the retained ticket against the
enabled account and confirm its instrument, units, price protection and expiry.
The service records a request ID before admission. Only resting GTC limit
orders can opt to wait until the deadline. During synchronization use
**Withdraw request** while it is not yet admitted. After admission, use Cancel on
the exact working order in My orders. Check the final status and remaining quantity.
For an already bound account, saved policy values come from the account service
and are shown read-only with their source. Explicit limits are preserved; a
missing policy value is not replaced with zero, infinity, a previous ticket or a
guessed fee.

A submitted request is a local receipt. Check My orders for delivery, fills or a refusal. Receipt details stay collapsed on the draft. Open My orders for current status. A disconnected feed and a disconnected account are shown separately.

For a registered market, a fixed GTC limit needs no local quote unless the account uses a price band or a spot buy needs a valuation for a position cap. Market orders and quote-based controls still need current market data. A continuous contract runs on its declared inputs after activation. Closing a tab does not stop the Worker. If the feed disconnects, wait for a fresh snapshot before relying on new signals.

If the desktop loses its connection, look up the original request before
taking further action. An unconfirmed write may still have reached the venue.
A restart restores the original ledger and checks venue evidence. A waiting
request from a previous process needs a fresh review. Missing evidence
keeps sending blocked. Recovery restores financial responsibilities. It
cannot renew a closed contract or authorize a new strategy.

### Reuse a personal account

After an acknowledged ticket choose **New order on this account**. Recheck
the account, market, side, time in force and limits. Price and size are
cleared and each ticket gets its own ID. For a new strategy use Import
contract and give it a distinct strategy ID. Confirm every new contract.
A recorded contract is a local commitment. Use My orders for venue status.

For desktop Binance Spot and Polymarket, Manual (`desk-tickets`) owns the
cash and inventory used by successive orders. In development after 2.5.0,
review the strategy, funding source, permitted amount, order cap and expiry
together. Omit `initial_allocation` for a new ordinary strategy that uses
account cash as orders are placed. An explicit initial allocation requests
a dedicated transfer. Open **Funds & risk** for first
authorization and the strategy list. Reusing the same book cannot debit
the principal twice or automatically replenish a loss. An active contract
blocks principal changes. A recorded expiry closes that generation even
after a clock rollback, replay or restart.

On expiry the original manual desk and authorized shared strategies can use settled idle cash automatically. The strategy book still shows its attributed cash until an order draws on it. Never add this figure to the displayed manual spending limit. Open orders keep their holds and fees. A late fill belongs to the original order. Check the new order separately and do not repeat the old request.

Keep the credential revision, product, settlement currency, fees, margin terms
and risk limits unchanged. For manual Binance Spot and one-way USD-M orders,
choose the symbol on the order form.
Use the same quote currency and account settings. The service validates the
symbol, binds the approved contract and journals the registration before
enabling orders. Each USD-M symbol stays with one strategy. A pending allocation
alone grants no trading rights. Manual tickets share the manual book.
A restart rebuilds registered routes from the journal and reconciles outstanding
orders before resuming. Check the original receipt if confirmation is lost.

For personal Polymarket tickets, select the next market and outcome on
the order form. Confirm that ticket to bind the outcome to the same cash book.
Delegated contracts retain their original instrument scope. External callbacks
require their original staged profile. Delegated lanes retain their controls.

Use Import Strategy with the full `myrmeon-manual-contract/1` envelope.
For optional static subscriptions, put `additional_markets` beside `execution`
during the initial review of a manual account or a static strategy. A Spot
or Polymarket desktop account opened from a continuous strategy requires
a single market. Each extra market creates a separate Reader.

- Binance Spot (up to 63 more symbols) accepts
  `{"base":"ETH","quote":"USDT","instrument":"ETHUSDT"}`.
- A static Binance USD-M strategy can specify the same fields plus a
  distinct `"strategy_id":"secondary"`. Each symbol has one fixed owner.
  Use compatible one-way cross-margin terms. The entire USD-M wallet is
  liable for losses. Review all assignments before confirming. USD-M manual
  accounts use the same order entry as Spot, but cannot transfer Manual
  principal to strategies or attach a continuous strategy after manual setup.
- Polymarket accepts up to 31 extra result tokens. Copy the exact
  `market`, `asset_id`, `outcome` and `tick_size` fields from each target's
  execution binding. Opposite outcomes and distinct periods have separate
  inventory. The initial list is optional for personal tickets. Automatic discovery and rollover use
  the separate interval-series contract and its own reviewed scope.

A continuous supplemental strategy may carry its own `wind_down` and
a native exit rule reading `EXIT_REQUESTED`. Retrying a close consumes
the same contract's persisted attempt budget. Check residual positions
and unconfirmed orders separately. A verified scoped stop leaves the
other strategies running. A recovery restores responsibility first and
does not automatically re-arm a previously submitted order.

Manual sales use the settled inventory of the same book. Cash, positions,
fees and open orders survive consumption of the one-use authority. Reservations
and account limits determine whether another order may be submitted while a
previous order remains open. Expiry does not cancel a resting order. Use
My orders to cancel the exact order. The service checks ownership, revision, grant
generation, STOP and journal health. Cancellation still needs venue evidence.
Refresh the original result before changing or retrying that order. New contracts must fit the
approved window.
Stopping one strategy leaves the other books in place. Emergency stop
applies to the account. Neither operation implies a fill or cancellation.

If a strategy service exits, open its original contract in My contracts and use
**Reconnect and restore service**. For a personal account use the account card
described above. Keep the original directory and Journal.
For new desktop owners the review reserves paths for independent venue
evidence (`venue-trades.jsonl` and `venue-account.json` beside service.json).
The launcher does not generate these files or assume an empty account.
Missing or conflicting evidence keeps recovery blocked. The supervisor waits for the Journal
to acknowledge corrections. A recovered balance alone cannot authorize
sending. One-shot orders are never armed again. For shared accounts this
action restores the account service for reconciliation with sending stopped.
It does not restart the original strategy Worker or replace its checkpoint.
Strategy recovery requires verified state and separate sending authority.
Check the original receipt,
outstanding orders, STOP and sending authority before resuming.
See [recovery requirements](lane-operations.md).

### Read one personal receipt

For a task requiring trade evidence, use the installed Python with
`scripts/Myrmeon.py contract-status <receipt-id>` or `latest` when relevant.
An Agent may inspect relevant records on demand without a separate request
per receipt. Personal trade changes require a desktop proposal and the
user's own confirmation. The command reads the desktop status and available
order evidence. It never resumes a service. A missing reply cannot prove
rejection. Do not resubmit an unknown order.

### Optional Agent proposals

Before pushing any order, Agents must read the [order format and synthetic examples](../examples/manual-live/README.md) for the active installation and verify the requested order type and units.

1. Connect a client to the same DataRoot. With `live_proposal` access it can write a
   versioned order or strategy using `propose_contract`. Delivery stores a draft
   in `<DataRoot>/contract-inbox` without reading an account or starting execution.
2. In **Agent proposals**, refresh and open a draft. Inspect the source label
   and every field. Source labels in a shared workspace do not authenticate authors.
   Review creates a separate snapshot. Closing the Agent or archiving its draft
   cannot approve, edit or revoke that snapshot. Archive reviewed drafts yourself.
3. To request a change, share the relevant action references from **My contracts**.
   An Agent can propose a cancellation, reduce-only, managed exit or emergency
   stop. Opening the proposal reads current status. Confirm the specific action
   in the desktop. Stale contract or order revisions require a fresh proposal.
   You can still issue a direct emergency stop without waiting for a draft.
4. You can enter and manage orders yourself without an Agent. An approved
   strategy runs independently within its approved terms. Every new Agent
   proposal for Live orders or changes requires desktop confirmation.

These checks apply to Myrmeon interfaces. Arbitrary local programs running as
your Windows user may access that user's files and processes. Use the sealed
profile below when you need a separate OS identity. Never give an Agent your
personal control files, credentials or confirmation digest.

Choose a side and the desired execution method. The expiry uses local time.

| Venue | Immediate execution | Resting order |
|---|---|---|
| Binance Spot | MARKET by base quantity with a quote cap on buys, or a priced IOC/FOK | LIMIT GTC |
| Binance USD-M | MARKET by quantity on the reviewed primary ticket book, or priced IOC/FOK. Use reduce-only for an existing position | LIMIT GTC |
| Polymarket | FAK allows partial fills, FOK requires full execution. Specify a protective limit. Buy by total pUSD including fees, sell by shares | GTC by shares |

For Polymarket enter a numeric market ID and load the public market, then
select the outcome. The desktop checks the public order book identity and
displays its timestamped local snapshot, tick and available fee ceiling.
The limit price and order size stay blank for personal review. If public
discovery is unavailable, paste the original market metadata and confirm the outcome,
tick and fee ceiling. Budget buys reserve fees before checking the minimum.
For an initial Spot sale enter the verified inventory cost. The ticket can
allocate zero quote cash for this sale. Leave cost blank for a sale from an
existing ticket book.

Optional `limits.ticket_settings` on the first confirmation sets
`min_order_notional`, `max_in_flight_notional` (decimal strings),
`max_open_orders` and `price_band_bps` (integers). The optional price band defaults to off (JSON null). An explicit numeric
zero allows no deviation. Personal accounts use the available balance and
reservations independently of the ticket budget. An explicit order-count
limit remains in force across orders and restarts. Leave the count blank to
inherit. The first ticket accepts counts from 1 through 4096 and a band from
0 through 10000 bps. An existing account count of zero blocks new orders.
A positive position cap still requires a valuation for a Spot buy, even when
its digits match a historical default for another field.

On an existing account a single order may use `limits.inherit_account_limits`
set to true. Omit capital, position limits and ticket settings in this form.
A priced order may include a separate `max_order` or leave it absent. Review shows
the account policy independently. For every Binance MARKET order, specify a
positive `max_order` below 999999999999999999.99999999. This caps quote payment
before fees for a Spot buy. For Spot sales and USD-M it limits the order
valuation and cannot guarantee a fill price. A Polymarket FAK or FOK buy
still requires its explicit all-in pUSD budget. Inheritance cannot open an account.

In a managed Polymarket personal account with no user capital cap, two
independent, verified wallet cuts can update free quote cash. A transfer
does not create trading profit. Reservations, external holds, unresolved
orders, incomplete evidence and existing inventory incidents still constrain
trading. Strategy allocations and accounts with explicit or unknown limits
retain their own policies. An initial wallet reading is not a perpetual budget.

A proposal delivered by MCP and a pasted contract both need your review in
Live trading. Without MCP, copy the complete JSON, choose Import Strategy,
paste it, review the terms and confirm. Check Trading records before retrying
a request whose outcome is unknown.

Each reviewed account policy field records its source as EXPLICIT, DEFAULT
or UNKNOWN. A new ticket has no default local minimum. Explicit account
limits and venue minimums remain in force. If a minimum exceeds the allowed
ceiling, the order cannot execute. No ticket can repair an old template
or silently lower a reviewed minimum. A rejected preview leaves the draft
editable. Verify the original receipt after a submitted or uncertain attempt.

For an external project import the contract JSON, then use the private desktop
picker to select the matching .py source or compiled Windows .exe if the artifact
has not already been staged. Import verifies the contract digest and saves
the exact file without executing it. The workbench does not build arbitrary
projects or install dependencies. Changing a file requires a matching new
contract. The research MCP has no access to this picker or confirmation.

Paste either a SINGLE_EXECUTION or CONTINUOUS connection intent, or a composed
strategy request. The workbench recognizes the contract fields locally. Fill only
missing market metadata, budget, fee ceiling or expiry. Polymarket market metadata must be
the actual Gamma object. Composing a strategy alone does not supply these facts.
Review resolves the account and runs the existing native validators. Confirm
performs the existing single authorization and dispatch sequence directly from
the desktop. A digest or a pasted approval record never counts as confirmation.

The desktop supports Polymarket, Binance Spot and single-asset,
one-way Binance USD-M contracts. Use Accounts
in the desktop to configure credentials once. Specify the account ID in
the contract or choose it during review. A unique match can be selected automatically.
Never put keys, passphrases or a credential file path in strategy inputs. Common
credential field names are rejected before storage. This check cannot detect
every possible secret embedded in free text.

The workbench manages only its own submitted contracts. It can inspect status,
stop opening risk, request a scoped cancellation, start a previously approved
exit or stop sending. See [operator actions](wind-down-design.md). The form
cannot edit, replace or re-arm an existing contract. The desktop records
the attempt before dispatch.
Select 2–16 receipts to [check exit evidence or review a group exit](wind-down-design.md#check-several-contracts).
**Check selected exits** and **Review group exit and stop** only read status.
**Confirm group exit and stop** starts a one-time sequence in the private
workbench. Keep the panel open until the requests finish. Each native service
continues an accepted exit independently, even after the panel closes.
An uncertain result needs
inspection of the original receipt and Journal. Never change the request ID to
test whether an earlier submission succeeded.

## Contract interface

The [versioned JSON interface](manual-live-contract.schema.json) separates strategy,
execution binding, limits and validity. Use schema myrmeon-manual-contract/1.
Put the exact native compose request under strategy, or supply single_execution
with id and exact adapter order. The account is optional when one account matches
unambiguously. Neither scripts nor expressions in arbitrary JSON fields are run.
Strategy calculations remain in the native manifest and program.
See [custom strategies](custom-strategies.md) for standalone Rust, the compiled Rust registry,
the Python Replay driver, trusted operator callback and native export path.

### Binance

Set execution.venue to binance and product to SPOT or PERP. The instrument
must equal base followed by quote. The manual form recognizes this execution
scope in a compose request. Specify both assets explicitly. A reader venue
such as binance-usdm identifies a feed and cannot replace the execution venue.
Supply expires_at. For opening terms and strategies, supply max_order and
positive max_position_notional in quote units.
Tickets and continuous strategies may omit fee_upper_bps. Binance reads
account commissions for the symbol at first setup. Polymarket uses the market
schedule. Review checks any explicit strategy ceiling against the reserve basis.
Refreshing a draft does not reprice existing orders or change registered reserves. A single execution takes a fixed quantity,
side and either MARKET without price or time in force, or LIMIT with
price and GTC, IOC or FOK. USD-M also accepts a boolean reduce_only. A continuous contract carries the
exact native request with matching reader bindings and supported depth.

Supply limits.capital only for a single execution with opening terms or a PERP strategy. Continuous Spot and
Polymarket strategies use the approved book. Omit limits.capital and execution.inventory.
See [Cash books](cash-books.md). Single-ticket opening inventory requires quantity and cost evidence. The first-owner USD-M path
requires a flat account and explicit initial_margin_bps and maintenance_margin_bps.
The latter must be positive and no greater than the former. Existing owners
must use their own recovery path. See [exit samples](../examples/manual-live/README.md).

Use decimal strings for prices, quantities and money. Use integer basis points
for fee_upper_bps and an expiry with timezone. Native validation checks market
identity, units, fees, funds, order semantics and the pinned strategy digest.
The parser never supplies an unknown fee, price or financial limit. Unsupported
schema versions, products and adapters produce an error. Selecting a different
market requires its real metadata and a new review. Parameter changes must be
recompiled and validated as a new strategy version.

## Optional sealed operator profile

This section applies only to separate-login deployments. Import files manually
there. The sealed desktop does not consume the shared Agent inbox. Its manual
orders use the same native request flow. Use a separate static continuous
strategy setup when needed. The sealed profile cannot attach a strategy
to a manual account.

Use a separate Windows operator identity, with research running under a local
standard Windows account. Keep account credentials and private Journal and
contract files in the operator identity. Use a fresh operator profile. Stop
prior writers and follow the [reset procedure](live-account-upgrades.md)
before using the same exchange account with a new profile.

Under the operator Windows login, initialize a fresh profile using the candidate
package and its verified SHA-256. Initialize-OperatorWorkspace.ps1 takes
PackagePath, ExpectedSha256, ResearchUser and Python. Python must be owned by the
operator or installed in a protected system directory. The script restricts the
new profile and program to the operator and SYSTEM. It refuses the same research
identity or an administrator research identity. Local administrators can take
ownership of Windows files. This profile cannot isolate such an administrator.

Configure the operator's own account using the existing Accounts window. Place
the existing approved loopback PostgreSQL connection in the profile's pg.json.
Keep passwords in private operator storage. No research MCP grants, approval files
or live control configuration are copied into the profile. There is no network
approval service or new financial authority type.

Open Start-OperatorWorkbench.ps1 yourself in that Windows login. It launches the
private workbench with explicit roots. The manual control bridge checks the
effective Windows identity and private file permissions before reading contract
data or importing the execution helper. It refuses operation within a Windows
process job, which could otherwise let the parent end all descendants. It does
not publish manual contract contents through MCP. Share selected read-only
results with research explicitly when useful.

## Runtime independence

The operator workbench calls the existing native supervisor directly. It does
not submit through a Codex task, tool call or MCP. After dispatch, the supervisor
owns the engine processes and the Journal owns durable state. Closing the
workbench does not issue STOP or cancellation. Engine failures, authorization
expiry, STOP and financial uncertainty retain their existing semantics. This
does not configure Windows startup or guarantee operation while the computer is
off. Reuse the existing supervisor recovery flow after an OS restart.

Check this Supervisor's READY report against the approved components.
A manual account requires the Journal, Service and Reader. A static strategy
also requires its Worker. Check economic restoration and send authority
separately. A blocked report stops the launch check. Readiness alone says
nothing about fills. See [Python isolation](python-worker-isolation.md).

For local acceptance run `tools/check_supervised_execution.py` with
`--bin-dir` pointing to the native build and `--pg-bin` pointing to
PostgreSQL. On Windows set MYRMEON_TEST_ISOLATED_PYTHON to a direct
interpreter. The runner needs pg8000. It supplies a synthetic reviewed
request to launch_reviewed and a temporary profile. It does not click
the desktop confirmation button or test the production exchange.

## Validation scope

Tests use synthetic accounts and an isolated local process. No exchange account
is contacted and no real order is sent. A mock identity test verifies application
checks. It does not prove a two-user Windows deployment. A real two-login ACL,
credential and service lifecycle acceptance is required before advertising full
installed isolation. Existing installed accounts and contracts are unchanged.

### Personal ticket scope

Manual orders are limited by free funds, settled inventory, existing
reservations and the applicable account limits. Each order retains its
own quantity, limit or spend. The native engine checks each ticket cap and the account guard together, including quantity-only market orders. Market estimates cannot guarantee a fill price. Existing account ceilings never increase on reuse.
A smaller ticket does not withdraw or reallocate the original principal.

For registered Polymarket outcomes an additional_markets row can include
fee_upper_bps. Each registered market is checked against its own fee ceiling.
Static multi-market configurations reserve conservatively at their largest confirmed ceiling.
A newly registered ticket market uses its own verified fee basis even if the first
market had a lower rate. A fee parameter is not the final charge.
A manual Polymarket ticket can also select a new outcome without
preloading it. The reviewed ticket binds the token, price grid and fee ceiling.
The engine checks opening inventory and orders, journals the binding, then
waits for a matching account observation before admitting the ticket. The new
outcome uses its own reserve rate. The account budget and existing limits still
apply. A ticket cannot extend a current grant or transfer another book's assets.

Recovery reconstructs the outcome map before resuming order observations.
It requires the original Journal and account evidence covering every outcome.
Reconnecting never resubmits an old ticket. Keep the service and Journal files.

## First account check

Refresh the original receipt while an account check is pending. A request that expires before dispatch needs a new confirmation. After any possible write, reconcile the original order before considering another request.
