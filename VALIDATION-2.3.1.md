# Myrmeon 2.3.1 Windows validation

**English** · [简体中文](VALIDATION-2.3.1_CN.md)

G01 passed on 2026-12-20 using a synthetic spot ledger and loopback services. No real accounts were used and no orders went to a live exchange. See [TESTING.md](TESTING.md) for reproduction steps.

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

**Desktop phase 2B remains open.** The strategy center lacks the Funding and Risk page. The desktop executable hash matches the preceding local 2.3.1 candidate. G01 actions ran against controlled services. See [UI-01](defect.md).

| Scope | Evidence and gaps |
|---|---|
| 41 tracked issues | 34 were last recorded as passing focused checks with integration pending. A01, A03, A04, A07, A09, A10 and G01 have follow-up evidence within their stated limits. |
| Existing screens (2A) | All four groups have source changes covering manual order switching and payment caps, order and cancellation states, account observations and backtest cancellation. Full interactive acceptance is pending. |
| F01–F03 | Funding overview, protection details and contract preflight lack an integrated entry point and paired success and rejection evidence. |
| F04–F06 | Desktop allocation, splitting and top-up remain undelivered. Return to source is also missing. |
| F07–F09 | Profit policy, settlement and protection changes lack complete desktop workflows. |
| F10–F12 | Paper recovery, continuous activation and single-run execution lack acceptance evidence for both outcomes per action. Check existing Paper controls separately. |
| U01–U08 | No complete sign-off across rotation, draft isolation, profit, protection, simulation, stop and recovery, reconnect and usability. |
| T01–T27 | Partial backend evidence exists without case-by-case sign-off for all 27 groups. Gaps include the full T17 performance matrix and T18 and T27 migration and rollback exercises. |

The rows overlap. Missing evidence does not establish missing functionality. Adding these counts would overstate outstanding work.
