# Myrmeon 2.3.1 Windows validation

**English** · [简体中文](VALIDATION-2.3.1_CN.md)

**P1 candidate** · Core passed 418 tests with 9 ignored. Runtime passed 658 with 25 ignored using polymarket-native and capital-controlled-fixtures. Desktop bridge passed 119, cash contract tests passed 57, MCP passed 236 and worker templates passed 5. The TypeScript build, 15 order and 17 funding checks in synthetic Chrome, contract import and return calculations passed.

The controlled Binance Spot peer received fills for separate Python and Rust process runs. A fresh Python callback placed one signed GTC buy for 5 shares at 0.02 on the loopback Polymarket peer. The order reached ACKED. A separate public-market draft went to a temporary inbox. A registered secondary outcome passed grant, activation and recovery tests in Core and a synthetic desktop flow. These separate checks do not establish live venue acceptance. No installation or interactive acceptance of this build.

Fee setup no longer requires a user-supplied rate. Runtime library tests with polymarket-native and capital-controlled-fixtures passed 653, failed 0, ignored 25. Simulation, backtest, scheduled replay, synthetic launcher, proposal archive and browser draft refresh checks passed. Automatic migration of a running reserve basis remains open. No live submit or fill was tested.

**Cross-market fee regression** · A first-market ceiling blocked a 500 bps Polymarket market on a 100 bps service. Native market review now reaches verification. All 16 personal request tests passed, including checkpoint recovery with a separate fee and a lower ticket ceiling. The synthetic launcher, four proposal tests, two public lookup tests and a controlled Polymarket activation and restart without a contract fee passed. The original live request was not resubmitted.

**Preview refusals** · A rejected preview without a request ID hid the local market fee ceiling. The launcher now identifies that refusal. Synthetic native tests retain mismatch handling for unrelated IDs and submissions. Source only. Cross-market fee policy remains open.

## Order dispatch and restart candidate

The core suite passed 414 tests with 9 ignored. Runtime library tests with `polymarket-native,capital-controlled-fixtures` passed 649 with 25 ignored. These are separate from the earlier execution-kit run. The full kit was not repeated on this tree.

Local TLS peers filled eligible fixed GTC orders without a Reader on Polymarket and Binance Spot and USD-M. The duplicate Polymarket request produced one post. The Binance strategy suite reconciled lost replies for graph, Rust and Python on both products and for TWAP, VWAP and iceberg on Spot. Two Spot strategies retained separate orders and balances after restart. All nine Polymarket graph, Rust and Python cases passed, including a crash before acknowledgement and a lost partial-fill response. Controlled callbacks used a standalone copy of CPython 3.12. A virtual environment launcher and a private interpreter failed Windows isolation.

A disposable PostgreSQL cluster retained its idle connection beyond 60 seconds. Offline STOP took effect in memory and persisted after reconnect. A second outage test preserved one waiting request and allowed another to be withdrawn. Neither sent an order. One Binance contract run saw stale fixture data under concurrent builds. An unchanged rerun passed. The cause is unconfirmed.

TypeScript, the synthetic browser receipt flow and 11 registration tests passed. The feed indicator detects missing Reader sessions. Instrument freshness is checked separately. Desktop acceptance, real venue delivery and live recovery remain open.

**Initial funding candidate** · 79 runtime, 117 desktop bridge and four proposal tests passed. Seven bridge cases use synthetic replies for first funding, stale balance, duplicate confirmation, reuse after loss and lost replies. The earlier execution-kit results below apply to an earlier tree. Desktop and venue acceptance remain open.

**2026-12-21 · Windows follow-up** · All 54 execution-kit groups have passing records on tree 73fa4f7. The runner verified the integrated source instead of applying the original patch and used an isolated target. The binary build resumed after Windows denied file replacement. The final expiry case passed separately after a transient projection assertion. The later packaging list adds the service guide and the expiry test now handles pending acknowledgement. Windows Tauri checks, 17 browser scenarios and an eight-check clean package smoke test passed. This is candidate evidence only.

**Candidate only** · 109 bridge tests and five recovery deadline tests passed. An isolated Tauri window using synthetic accounts showed a 6.25 strategy total, verified exit and an unknown service state. Six risk dispatch tests passed with simulated transport. A temporary PostgreSQL cluster accepted matching overlap and rejected altered provenance. Real Binance Spot and Polymarket credential observations on the earlier idle-probe build passed. No real submission, installation or publication.

## 2026-12-21 · Unreleased candidate follow-up

The installed account view returned `control_unavailable` and the recovery probe returned `RECOVERY_DB_UNREACHABLE`. A real Polymarket read succeeded independently. The candidate flagged both the unavailable local database and legacy service. A controlled Spot restart passed with zero order posts. No live migration, order, settlement, upgrade or publication was performed. [Test scope](TESTING.md)

G01 passed on 2026-12-20 using a synthetic spot ledger and loopback services. No real accounts were used and no orders went to a live exchange. See [TESTING.md](TESTING.md) for reproduction steps.

## 2026-12-20 · POLY-01 Personal principal and contract limits

[ADR 0010](docs/adr/0010-prediction-principal.md) extends personal principal operations, reuses redemption postings and restricts active contract top-ups.

Passed 96 Core tests, 79 operator_sim tests with one manual performance check ignored, 88 desktop bridge tests, 43 desk tests, TypeScript and headless funding checks. Synthetic LIVE covered eight principal actions, nine recovery boundaries, restore before acknowledgement and retries with original IDs. Paper simulated two strategies with 100 and 50 shares of one claim. Fees totaled 0.03 pUSD. Combined balances were 1054.97 after full payout and 904.97 after zero payout. Checks included per-book results and limits, duplicate receipts, a reservation checkpoint plus tail and full replay. Active contracts reject new top-ups even when flat.

Tauri window checks used a synthetic account. Manual free was 101.12345678 and the maximum was 98.10845678. Preview rejected 99. A fixed test clock caused the initial preview of 90 to expire. With the clock corrected, bridge preview succeeded and showed 11.12345678 remaining. The desktop reproduced this preview. It was cancelled without submission. The subsequent limit label correction passed bridge and headless checks. Earlier read-only bridge checks returned pUSD and one covered asset from the running service. No real account writes, service restart, production installation or publication.

## 2026-12-20 · Local Windows upgrade

Installed 2.3.1 candidate desktop-d6efe8d from source d6efe8d. All eight clean-environment smoke checks passed. The desktop shortcut opened the new window. The desktop executable, trading service, funding bridge and MCP server matched their build or source hashes. A fresh connection using the configured DeepSeek Harness stdio command initialized and listed 56 tools. Existing clients need to reconnect. No in-app Harness conversation was tested. No GitHub Release or Live orders. PAPER-01 and full desktop acceptance remain open.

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

## Revisions and scope

| Artifact | Commit |
|---|---|
| Source tested for G01 | `29c17a1613ec8acd85ed18ab8196ceef68e1e91f` |
| Windows installer | `8cf1359edad3239ab35e188119adfd2aa9113523` |

Only documentation and the packaging file list changed between these commits. Inspect the changes with `git diff --stat 29c17a1 8cf1359`. Run `git diff --exit-code 29c17a1 8cf1359 -- native tools/check_desk_funding.py` to verify that the native sources and scenario driver match. The results below apply to the source tests and controlled debug binaries. They do not establish that the installed release binaries passed the same suite.

| Rust tests | Passed | Failed | Ignored |
|---|---:|---:|---:|
| Core library and integration tests, 27 suites | 371 | 0 | 9 |
| Selected Runtime library tests | 249 | 0 | 3 |
| Gateway and replay integration tests, 5 suites | 49 | 0 | 1 |
| Total | 669 | 0 | 13 |

The Runtime filters excluded another 408 tests. Ignored cases include manual measurements, environment-specific tests and evidence generation. In [command order](TESTING.md), the five integration suites passed 6, 12, 8, 14 and 9 tests. The second suite ignored one test. The service, control client and supervisor passed offline compilation checks with and without controlled fixtures. Compiler warnings remain.

## Simulated fills and recovery

- A received 80 and paid a closing fee of 0.008. It could return all 79.992 or split the balance equally between B and C. After A reached zero and received another 19.998, daily loss remained 0.008, unit NAV was 0.9999 and drawdown was one basis point. Account equity was 9,999.992.
- B bought assets worth 10. At the synthetic best bid, B's equity was 39.996 after the split or 40 after a full return and reallocation. Both paths showed zero daily loss before and after restart.
- An open position, a daily loss of 0.008 or a drawdown of one basis point each blocked full returns and full splits. Replay and snapshot recovery preserved these restrictions. Day rollover tests used a deterministic clock.
- After the funding journal acknowledged the transfer, further transfers waited for the valuation acknowledgment. Restarting from the durable prefix alone produced `INCOMPLETE_RISK_PREFIX` and blocked further transfers.

## Seven process scenarios

These scenarios ran separately from the Rust counts above. They exercised the native control client, journal and temporary PostgreSQL cluster with synthetic funds. The Rust service simulation covered fills with fees.

| Scenario | Observed result |
|---|---|
| Default split | A transferred 300 to B and 500 to C, leaving zero. A retry left one split event. |
| Split with account protection | After a cold restart, B and C returned all funds and A could receive funds again. Equity was 10,000 with zero daily loss and drawdown. |
| Statistics-only split | Splitting, restarting, returning funds and reusing A preserved the valuation basis. |
| Activation | After a lost acknowledgment, a cold restart recovered the original receipt. Only one worker started. |
| Lifecycle | Top-up, full return, reallocation, renewal, revocation, return to origin and a second cold recovery passed. |
| Late renewal | Repeated late renewal requests left the grant revoked. |
| Expiry | Expiry blocked an ordinary return. A separately confirmed exit restored the original balance of 10,000. |

Coverage excludes the full Runtime suite, live exchanges, sustained database outages, full migration and rollback rehearsals, and end-to-end desktop automation. Live trading permissions remain unchanged. See [2.3.0 validation](VALIDATION-2.3.0.md) for the previous release's scope.

## Outstanding scope from the original plan

**Desktop phase 2B is under test.** The installed candidate predates these changes. Selecting the controlled Spot account in an isolated window showed 9,200 free, 800 managed and 1,200 allocatable, matching the service. Window and service evidence are separate below. See UI-01.

**Additional evidence with acceptance still open**

- Offline Live checks were layered. Synthetic manual inventory, fees and order identity survived a grant, allocation, top-up, split, return, revocation, exit and replay. Missing fee evidence, mismatched binding and strategy activation attempts were rejected. No real account transfer or order was made. Full Live integration remains unverified.
- A controlled window rejected 1,201 and accepted 200. A separate 970 × 650 English window returned 800. After reopening and aligning an outdated fixture runtime script, the original receipt matched 10,000 free, 0 managed and 2,000 allocatable. Zero orders. This restarted the desktop while the service stayed up.
- Paper bridge checks used temporary PostgreSQL for three contract modes, mismatched approvals, original-ID deduplication, writer recovery and economic recovery with 0, 1 and 2 approvals. STOP and the send generation were unchanged. Isolated Tauri windows exercised prepared single, managed single and continuous Paper contracts. Each fixture recorded one simulated BTCUSDT buy of 1 at 101. Refresh after the first durable event replaced HISTORY_DURABLE_PREFIX_UNAVAILABLE with the fill row. No real orders or installation. The desktop rechecked the same ID after expiry at 17:10:58 and showed a recorded decision. The simulator recorded one fill. A restarted writer without the original deadline still requires matching authorization for this lookup.
- Migration evidence covers 13 ledger samples, 103 event cuts and 30 processes for six legacy approval cases. One old refusal sample differed from its own replay by an empty book and digest. Launchers and inspection results cannot be mixed across versions. Migration power loss and installation rollback remain untested.
- The controlled scheduler completed one zero-increment settlement with no bridge process running. A new bridge read the sequence and schedule. T17 resolved queue contention for returned books. Tail latency regression remains possible.

| Scope | Evidence and gaps |
|---|---|
| 41 tracked issues | 34 were last recorded as passing focused checks with integration pending. A01, A03, A04, A07, A09, A10 and G01 have follow-up evidence within their stated limits. |
| Existing screens (2A) | All four groups have source changes covering manual order switching and payment caps, order and cancellation states, account observations and backtest cancellation. Full interactive acceptance is pending. |
| F01–F03 | Overview verified in a window. Protection and contract checks need paired interactive cases. |
| F04–F06 | Controlled bridge verified allocation, top-up, return and split with no orders. Full desktop scenarios are pending. |
| F07–F09 | Controlled bridge verified a 30% policy, zero-profit handling, a 100 to 90 threshold change and refusal to loosen it. Delegated selection and full window checks remain open. |
| F10–F12 | All three Paper modes ran in windows. Remaining gaps include denial and interruption cases. |
| U01–U08 | No complete sign-off across rotation, draft isolation, profit, protection, simulation, stop and recovery, reconnect and usability. |
| T01–T27 | Partial backend evidence exists without case-by-case sign-off for all 27 groups. Gaps include the full T17 performance matrix and T18 and T27 migration and rollback exercises. |

The rows overlap. Missing evidence does not establish missing functionality. Adding these counts would overstate outstanding work.

<a id="owner-controls"></a>

## 2026-12-21 · First owner protection checks

Independent unreleased candidate following `6ad9c8a`. Published 2.3.1 retains its original validation scope. [ADR-0011](docs/adr/0011-owner-loss-controls.md)

Windows native control and protection tests recorded 99 passes, zero failures and one ignored test (`v06_history_curve`). The 48 post-revocation operations covered two products, three scopes (account, Manual and strategy) and two metrics (daily loss and drawdown). Each combination set 2, raised to 3, lowered to 1 and disabled that metric. There were zero sends, no new contracts and authority stayed revoked. Separate checks covered editing and disabling a triggered limit, retaining the lock on replay, and independent recovery.

Workspace logs are under `work/qa/`. Native results are in `owners-final.log`. The funding bridge passed 69 checks (`bridge-final.log`), desktop checks passed 57 (`desk.log`) and Tauri passed five (`tauri-final.log`). Form checks (`form.log`), 11 returns checks, tsc and Vite passed. Vite emitted a 616.17 kB bundle size warning.

Desktop interaction used a separate Tauri application identifier, the actual funding page, IPC and Python bridge with synthetic account `acct-sim` and a native service double. The double initially decoded UTF-8 as GBK, resulting in UNKNOWN. The original identifier was retained and the corrected double was tested in an independent run. Strategy A daily loss changed from 2 to 3 with a Chinese reason, original-ID reconciliation and independent disabling verified. A separate final UI run switched from the default account to Manual and set 8. The preview showed `strategy:desk-tickets`, the operation was durably recorded, and the account and strategy A stayed unset.

Desktop account submission, recovery, disconnection and full F/U coverage remain untested. Production end-to-end operation, real orders, installation and publication were outside this run.

## 2026-12-21 · Dynamic cancellations and profit evidence · Unreleased

[ADR-0012](docs/adr/0012-desk-cancellation.md) Each market covered personal cancellation while active, expired, revoked and renewed, plus automatic cancellation. The simulated writer received each original order ID once and nothing before acknowledgement. Personal redelivery did not send again. Stale revisions, wrong contracts and wrong principals failed. Group readiness stayed false without a lease. Automatic cancellation waited for both journal acknowledgements.

All 97 capital tests passed, including open positions, POL and pUSD redemption fees, duplicate reports, recovery and replay. The 69 bridge tests, TypeScript and Vite passed with a 616.47 kB bundle warning. The profit notice and cancellation were not exercised in the desktop window.

A cancel request preserves reservations and confers no trading authority. Fills can arrive until the venue confirms cancellation. STOP, identity conflicts and pending ownership changes still apply. Replacement contracts, cancellation across restart and disposal of positions filled after expiry remain open.

## 2026-12-21 · Fill ordering and Windows regression

Polymarket retains native fill IDs for deduplication. Recovery sorts verified fills collected together by block height and numeric log index. Polling orders only the receipts for one order in the current pass, still bounded to two transactions. Existing journal entries are unchanged.

Live arrival across polls and orders, and correction after FIFO lots have already been consumed, remain unresolved. Identical principal commitments under every arrival order have not been demonstrated.

Clearing SystemRoot caused TLS setup to fail before the mocked socket in five Windows route cases. A paired check reproduced the cause. The test preserves that variable while isolating proxies and intercepting the connection. Production networking is unchanged.

Windows results include 413 core passes and nine ignored (97 capital checks included), 101 control and protection passes and one ignored, 51 Polymarket transport and receipt passes, and 107 bridge passes (69 funding checks included). All four runs had zero failures. Both profit notice languages passed rendering checks. See core-all.log, combined.log, chain.log, bridge-all-final.log and form-last.log.

## Archive an unused Polymarket service · unreleased

Isolated credential tests passed 40 with one ignored. Coverage includes an occupied writer, unavailable observations, nonempty orders or positions, retention of the other account, old revision rejection and an independently approved new lease. The wizard has not been run against a real account. [ADR-0013](docs/adr/0013-polymarket-handoff.md)

The expiry check failed once on 9149856. A diagnostic rerun observed a blocked ordinary return with no state change and a successful explicit exit. The revised test waits for durable grant expiry before comparing projections and reports refusal and state differences separately. The original failure did not identify which assertion failed.

## Windows shutdown report polling

A temporary sharing violation on supervisor-report.json interrupted shutdown observation. The launcher now retries only the read within its existing deadline and verifies launch and command IDs. A test supervisor that already exited no longer masks the first error during cleanup. Six launcher identity checks passed. The USD-M restart, synthetic fill and shutdown rerun passed. All 54 accept.py stages ran in segments on Windows with PostgreSQL 16.15. The original package reported PostgreSQL 17.12. The final 12 stages used the corrected launcher and the same native build. The expiry case passed with durable expiry and explicit exit. Browser checks passed 16, manual replay passed 15 and Tauri IPC passed 5. This is an uninstalled candidate.

The desktop funding page in the isolated 9149856 Tauri harness moved 800 of 10000 to A and back. The native loopback service recorded five distinct commands and no orders. Reopening the window retained the 900 daily limit at revision 4. The console archival flow was tested with synthetic input and a simulated wallet. Cancellation preserved both registrations. Confirmation increased revision 1 to 2 and left sending disabled. No real account was archived, authorized or traded.


## Desktop account setup and connectivity

The follow-up Windows candidate passed 110 desktop bridge tests, seven native observation tests, synthetic account activation and recovery checks, account display and funding form tests, and the desktop release build. These checks do not establish exchange order permission or desktop acceptance. The earlier full regression applies to the previous candidate.
