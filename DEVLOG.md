# Development log

**English** · [简体中文](DEVLOG_CN.md)

Entries are in reverse chronological order. See the [defect register](defect.md) for reproduction steps and regression coverage.

## 2026-12-20 · Local Windows upgrade

Installed 2.3.1 candidate desktop-d6efe8d from source d6efe8d. All eight clean-environment smoke checks passed. The desktop shortcut opened the new window. The desktop executable, trading service, funding bridge and MCP server matched their build or source hashes. A fresh connection using the configured DeepSeek Harness stdio command initialized and listed 56 tools. Existing clients need to reconnect. No in-app Harness conversation was tested. No GitHub Release or Live orders. PAPER-01 and full desktop acceptance remain open.

## 2026-12-20 · Paper restart assessment

Added [same-version Paper restart](defect.md#paper-01) to the [roadmap](ROADMAP.md). Inspected desktop controls, activation checks, installation version checks and cross-service recovery prerequisites. This assessment changed documentation only. No strategy was reactivated.

## Paper receipts and strategy stops

Paper returns the account view and receipt in one read. Pending operations use their original ID and the same verified request context. Each read obtains capital and runtime status once, without caching across requests. Preview and confirmation retain separate checks. Live APIs are unchanged. An unreadable prior review leaves account data visible with funding actions disabled.

After a strategy stop, the desktop reloads the installation or current version and shows the acknowledgement inline. Stopping a strategy leaves existing orders, positions and the lane intact. Verify the stop acknowledgement and worker exit separately.
Stopped strategies show “How to restart”. The current desktop directs reactivation through the agent workflow. Approval must match the latest stop. A completed one-time contract cannot be replayed.

QA 7 desktop observation confirmed one stop, clean worker exit, the stopped heading and replacement control. A separate headless component using the real bridge and local simulator confirmed once and filled once. One original-ID view issued one capital read and one runtime read without a second receipt request. A separate writer restart test showed no repeat placement. Live trading, reactivation and the full plan were not validated here. No installation or publication.

## Open orders, positions and settlement

Automatic refresh is off by default. Choose 5, 10, 30 or 60 seconds in Settings or refresh manually. Open orders, positions and settlement use the lane list. After three seconds the display identifies a historical snapshot without starting another read. Zero open orders can coexist with a position. Missing history cannot prove an empty account.

Funding submissions reuse the receipt and refresh affected data even on rejection, partial completion or an unknown outcome. Unresolved receipts can trigger up to four automatic follow-up checks by original ID. These checks never resubmit the command. A manual order submission reads the first page of Activity so opening it immediately can reuse the query. Previews and discarded drafts do not trigger a submission refresh.

The QA 4 candidate built successfully. Synthetic IPC tests covered default-off, enabling five seconds then disabling, receipt reuse on success and rejection, partial completion, timeout, original-ID checks and manual order Activity reuse. All 80 bridge, 42 desktop Python and three Rust funding tests passed. The proposal copy now distinguishes confirmation from archiving. Live trading and full desktop acceptance remain unverified. No upgrade or publication.

Historical QA 3 results for the removed polling path. In isolated QA 3, 40 warm local snapshot round trips measured 3.68 ms median and 4.23 ms maximum, excluding rendering. Eight Paper bridge tests passed. A headless component test observed three reads in 4.9 seconds, none during 3.2 seconds hidden, expiry and an immediate read on return. Window opened for user testing.

## 2026-12-20 · Prepared Paper refresh and stop

A fixed-capital prepared Paper contract shows its configured limit, not a spendable balance. Refresh checks the visible records, funding and receipts. Unavailable durable history remains unverified even if this is the first run. A missing or null stop reason uses the operator default. An explicit blank reason is rejected. Strategy stop requires Paper permission. Confirm the strategy acknowledgement separately from worker exit.

The first isolated fixture lacked Paper permission. In a new authorized fixture the stop returned STOP_ACK and strategy_stopped=true, with worker_exit_confirmed=false. Tests passed for 79 bridge cases, 10 funding component groups and prepared Paper replay after writer restart. No production grant changed.

## 2026-12-20 · Funding dialog responsiveness

The funding host retains up to two idle bridge processes. Each request resolves its own scope and authority. Failed calls are never replayed. The dialog distinguishes preview, confirmation and lookup. Waiting ends after 30 seconds without cancelling a possible write. Check the original ID. A matching terminal receipt updates a pending dialog. Closing an idle dialog no longer repeats both reads.

Two local synthetic runs compared a fresh process per call with a reused process. Median preview 563 to 203 ms, first confirmation 637 to 284 ms and status 477 to 142 ms, seven calls per method per run. These are bridge timings, not end-to-end display latency. Nine component groups and three host funding tests passed.

## 2026-12-20 · Forward recovery and interrupted confirmations

ADR 0009 supersedes direct downgrade as the recovery target for new LIVE writes. In isolated Core tests, seven synthetic LIVE principal events were restored from eight offsets across three processes. All 24 final states matched byte for byte. 168 retries returned original receipts, 24 changed amounts with reused IDs and 23 damaged or out-of-sequence inputs were rejected. Thirteen duplicate deliveries left the state unchanged. The manual balance of 9,550 plus A 350, B 0 and C 100 reconciled to 10,000. This did not exercise physical storage failure or a real venue.

Controlled Spot lifecycle with disposable PostgreSQL passed two cold recoveries, historical retry, interrupted renewal, revoke, reviewed exit and another cold recovery. The original desk recovered 10,000 with zero order posts. This is separate from the synthetic LIVE Core case.

In isolated Tauri windows, a 30% policy seeded at 125,000 ms settled once while closed. Sequence 4 and the next time 17:47:10 matched the Journal after reopening. Increment was zero. A first daily loss limit of 100 previewed no immediate trigger. The same value was refused and tightening to 90 advanced revision 3 to 4. An over-limit allocation of 1,201 was refused. Double-clicking 100 funded B once. Immediate close during its return left 100 in B on the first read and the fixture balance assertion failed. Delivery was not established. In a separate run with a delayed confirmation response, closing during a return of 800 and reopening showed the same durable ID, 10,000 manual and zero managed, with zero orders.

Controlled strategy risk preview reuses native valuation on a temporary book. Only a boolean initial trigger is accepted. Missing evidence remains UNKNOWN. Existing write permissions are unchanged. Native focused tests 20, bridge suite 78, desk suite 42, Tauri funding tests 3 and TypeScript passed.

## 2026-12-20 · Split preview and rollback limits

Do not downgrade blindly after new LIVE funding writes. In isolated Core tests fafa11e rejected both full replay and snapshot-only reads twice each after a synthetic LIVE allocation of 800 from 10,000. Candidate reads succeeded. Fifteen earlier and Paper samples crossed both builds. No production data or installed binaries were tested. A compatible recovery build or forward repair and service-level verification are outstanding.

Controlled desktop, no orders. A 31% policy exceeded the 30% limit and was refused. Saving 30% for 24 hours showed 86,400,000 ms and the next day’s schedule. Two B targets were refused. Splitting A’s 800 into B 300 and C 500 left A 0, managed total 800 and manual cash 9,200. The preview now labels the change as source allocation principal. Four English/Chinese split and return renders, TypeScript and seven component groups passed. The revised label still needs a window recheck.

Synthetic bridge with mocked native transport rejected stale confirmations after six changes including stale valuations and revisions. The earlier first-limit preview returned UNKNOWN. The subsequent native preview returned NO in the controlled window. Delegated risk selection was denied.

Strategy summaries now show an account restriction or account protection lock alongside the strategy state. The restricted account with an unlocked strategy passed a headless component check. No permission changed. Six approval samples passed 30 isolated reads across fafa11e and the candidate with stable hashes. This does not clear the LIVE rollback failure.

## Paper recovery in the desktop

Paper recovery previously hid the action with no matching approval. In isolated Tauri windows, zero approvals disabled the action, one was preselected without consumption and two required selection. Choosing the second and checking the original ID yielded usage [0, 1], STOP=true, PARENT_STOP and zero sends.

## 2026-12-20 · Paper receipt lookup

Prepared Paper lookup could keep showing ARMED after execution permission expired. For a verified Paper operator, DECIDED now matches the original execution, digests and native arm deadline without renewing execution rights. Removal of the grant permits receipt lookup and denies a new preview. The desktop rechecked the same ID after expiry at 17:10:58 and showed a recorded decision. The simulator recorded one fill. A restarted writer without the original deadline still requires matching authorization for this lookup.

Isolated Tauri windows exercised prepared single, managed single and continuous Paper contracts. Each fixture recorded one simulated BTCUSDT buy of 1 at 101. Refresh after the first durable event replaced HISTORY_DURABLE_PREFIX_UNAVAILABLE with the fill row. No real orders or installation.


## 2026-12-20 · Personal principal and Paper contracts

- [ADR 0007](docs/adr/0007-desktop-funding-reviews.md) limits personal Live principal operations to private Binance Spot accounts with verified original service, credential revision, wallet identity and fee evidence. Renewal extends existing terms only. Maximum reinvestment is zero. Trading, contracts and delegation require independent authority. Offline synthetic checks covered Core, credentials, Runtime and bridge. No real account was accessed.
- [ADR 0008](docs/adr/0008-paper-capital-approvals.md) records Paper approvals. Paper bridge tests passed for prepared single, managed single and continuous contracts, and economic recovery. Restarting the writer on the same temporary database produced no duplicate order.
- Addressed the T17 queue for returned books and added exact vectors and replay for T06, T11 and T22. The controlled desktop covered a top-up, refusal, full return and receipt after reopening. See the [user guide](docs/desktop-funding.md) and [validation record](VALIDATION-2.3.1.md). UI-01 remains open. No installation or publication.

## 2026-12-20 · Desktop funding integration

Added the account overview, strategy books, protection and review screens to the strategy center. Tauri accepts named business operations. The original account service checks requests and records postings. Paper contracts have separate checks. Added five bridge modules to the runtime manifest.

The isolated desktop showed 9,200 free, 800 managed and 1,200 allocatable for the selected controlled Spot account, matching the service. Controlled bridge tests covered grants, allocation, top-up, return, split, profit policy and tighter limits. The balance returned to 10,000 with no orders submitted to the simulated peer. See the [validation record](VALIDATION-2.3.1.md). UI-01 remains open. These changes have not been installed or published.

## 2026-12-20 · Engineering documentation and delivery

[Architecture](https://github.com/linz1900/myrmeon-quant/blob/main/ARCHITECTURE.md) · [Decisions](https://github.com/linz1900/myrmeon-quant/blob/main/docs/adr/README.md) · [Roadmap](https://github.com/linz1900/myrmeon-quant/blob/main/ROADMAP.md) · [Testing](https://github.com/linz1900/myrmeon-quant/blob/main/TESTING.md) · [Validation](https://github.com/linz1900/myrmeon-quant/blob/main/VALIDATION-2.3.1.md)

- Documented six design decisions in English and Chinese. Instrument validation (PREC-01) and the desktop Funding and Risk workflow (UI-01) remain open.
- The local Windows candidate was built at `8cf1359`. All nine native binaries matched and all eight clean-environment smoke checks passed. Commit `26814ac` added the precision issue. The repair branch was fast-forwarded into main. No GitHub Release was published.

## 2026-12-20 · 2.3.1 candidate · Controlled spot funding

- `73cd83f` added simulated trades, replay and reinvestment with account and strategy loss limits enabled.
- `4450b53` added process scenarios for statistics and account protection using loopback services, an isolated database and synthetic balances.
- `29c17a1` checked current risk evidence and refreshed valuation after journal confirmation released cash. Daily losses, drawdown, cancellation evidence and outstanding obligations still apply.
- 371 Core, 249 selected Runtime and 49 gateway/replay tests passed. Thirteen were ignored and 408 other Runtime tests were filtered out. Seven process scenarios passed. Real venues and perpetual funding rotation were outside scope.

## 2026-12-20 · Earlier changes

- `df450ac` and `101d05c` handled out-of-order spot fills and conflicts with settled sales.
- By `b742d90`, manual trading and strategies shared the account ledger. Omit the dedicated pool switch from new configurations. See [account upgrades](docs/live-account-upgrades.md) for historical approvals and rollback.
- `beb395a` published all twelve spot latency runs and their measurement boundaries on both home pages.
