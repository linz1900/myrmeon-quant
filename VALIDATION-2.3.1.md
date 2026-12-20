# Myrmeon 2.3.1 Windows validation

**English** · [简体中文](VALIDATION-2.3.1_CN.md)

G01 passed on 2026-12-20 using a synthetic spot ledger and loopback services. No real accounts were used and no orders went to a live exchange. See [TESTING.md](TESTING.md) for reproduction steps.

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

**Desktop phase 2B is under test.** The installed candidate predates these changes. Selecting the controlled Spot account in an isolated window showed 9,200 free, 800 managed and 1,200 allocatable, matching the service. Window and service evidence are separate below. See [UI-01](defect.md).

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
