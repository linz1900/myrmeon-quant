# 2.5.1 validation

Historical log names and paths under `plans/` refer to the internal verification workspace. The public source tree omits those private records.

The Windows research release uses the UI-KIT-08 archive verified below. The local upgrade passed the installer smoke check, retained the preceding installation and opened the new desktop with the original profile selection. The release checks used separate test profiles. No trading authority was enabled by the upgrade procedure.

## Candidate scope

Scope covers the adopted UI proposal, [task and exit identity](docs/adr/0228-exit-and-task-identity.md) and [MCP authority](docs/adr/0229-mcp-observation-and-control.md). This is a local Windows candidate. Installation, tag publication, real trading, live balance queries, live client reconnects and third-party feed interoperability are outside these checks.

## UI-KIT-08 order review

[ADR 0231](docs/adr/0231-order-reservations-and-recovery.md) covers the sixth review findings and the [targeted checks](TESTING.md#order-review-and-refusal-provenance). All log names here are relative to `plans/2.5.0/work/ui-kit-01`. No personal profile, real exchange, account credentials, installation or publication is used.

### Local release archive

All 19 targeted invocations returned zero for `source/evidence/release/ui-kit-08/dist/Myrmeon-2.5.1-windows-x86_64.zip`. SHA-256 is `ba7f2b41c997b233e3988e8586ec6f675ee892656a07501850741fdffdd28258`. The optimized Windows build used Rust 1.100.1, interval, Candle CPU and polymarket-native. The build record contains no test feature. The input digest covers 1,550 files. See `desktop8.log`, `release8.log`, `package8.log` and the separate build records in `source/evidence/release/ui-kit-08/build`.

Each name below identifies a `pkg-<name>-8.log` file. The program tree came from the verified archive. Native venue tests used local synthetic peers and dedicated temporary databases. The two desktop runs used the Windows application with separate profiles, WebView data and actual window automation. The synthetic first order was prepared before the window submitted B.

| Driver names | Observed behavior |
| --- | --- |
| identity, bridge | All 1,756 members matched the extracted tree byte for byte. Twelve native executables and the desktop matched build records. Eleven packaged operator bridge tests passed with synthetic control. |
| desktopok, desktop8 | Imported and reviewed B on the desktop. On success B installed at 88, started at 89, handed off at 90 and was acknowledged at 91, with one B POST. Under insufficient allowance only A reached the peer. My orders showed A working and B confirmed unsent with the Gateway phase and an allowance explanation. |
| cancelunknown, cancel, reports | B installed at 11 before A's cancellation became uncertain at 12. A kept 0.11 and released zero. B wrote at 13 and was acknowledged at 15. Duplicate submission added nothing. Also verified a reviewed cancellation retry after refusal and independent B delivery across a partial fill and cancellation. |
| partial | After restart A was held and unknown. Once the matched open remainder was visible, A returned to partial with 2 of 5 filled, 0.0684 reserved and zero held identifiers. One fill, original fee and one cancellation of the remaining 3. |
| hidden, lost, admission | B reached the peer once under hidden A and under an order/trade query outage. A remained unknown with 0.11 reserved. A duplicate did not write. A subsequent synthetic STOP rejected C at admission with STOP_EFFECTIVE and the matching review digest, with no third installation or peer order. |
| deadline8, allowance8 | Service deadline expiry and Gateway allowance shortage remained distinguishable after restart in both request and account activity. No second POST. Reader disconnect messages coincide with deliberate supervisor shutdown in the restart fixtures. The outage controls intentionally fail reads. |
| lifecycle, renew, reuse | B activated after A retired. Tested extension of the original grant and reuse under a new generation with a single peer POST. |
| waiting, cold, exit | Waiting terms and identities survived recovery. Withdrawal and duplicate protection preserved a single eligible delivery. A cold restart required review with no automatic sends. Separate controlled Spot and perpetual exits each made one attempt, reached flat and recorded a durable stop. |

The controlled exit round trips and the in-process scoped operator cases are distinct. The archive checks do not establish a full USD-M manual restart, a real fill or the cause of 07a. These verification runs preceded installation and publication.

### Baseline and development checks

- `pkg-cancelunknown-old8.log` and `pkg-partial-old8.log` use the prior UI-KIT-07 archive. A lost cancellation response retired B at sequence 13. Independently, a booked partial with 2 of 5 shares remained held after restart even when its remainder became observable. Both diagnostics passed after substituting a development Service (`probe-*-08a.log`).
- `probe-deadline8-08b.log` and `probe-allowance8-08b.log` distinguish two refusals through journal replay. The STOP driver initially compared a machine code to the entire human-readable reason. The corrected check requires the exact code and the matching reason suffix (`probe-admission-08d.log`). Substituted programs cannot establish archive behavior.
- `lifecycle-runtime-08b.log` exposed two incorrect positive assumptions about cancellation after an unclosed epoch. Preserve the uncertain tail as a negative control. With explicit operator resumption, test B's new acknowledged order under the restored contract while A remains unknown. `lifecycle-runtime-08c.log` passed 177 with the explicit writer soak ignored. `core8c.log` passed 30 position, perpetual and disposition checks. `core8unit.log` passed the cancellation predecessor index replay and checkpoint test.
- Post-change review found two additional paths. A mark update had depended on the next order admission. A static native Worker could also bypass continuous capital lease checks. Regression coverage must include the real market dispatch and the originating Worker session.
- The old `first-unknown-07a.log` remains unattributed. The new refusal evidence is prospective. The asynchronous admission diagnostic can be lost on abrupt exit. A snapshot without the matching journal cannot prove a detailed rejection.

### Final component review

The dispatch path now checks the actual execution mark before installing the book. A scoped gap invalidates that instrument. Static native orders carry their original Worker input through journal release and the writer gate. Independent re-review found no remaining issue on those two paths. No new account lock was introduced.

In `lifecycle-runtime-08d.log`, both entry regressions passed. The loopback TLS peer failed when Windows reported a locally aborted connection (10053) while reading an incomplete TLS record. The test peer now accepts that exact Windows abort alongside EOF and reset. It still fails on any application byte. Dispatch still requires zero bytes with proven non-delivery and release, or exactly one encrypted byte with an unknown outcome and retained funds.

`lifecycle-runtime-08e.log` records 181 passing targeted runtime tests, zero failures and one separately invoked writer stress test. The separate run of the same test binary (`writer-soak-08.log`) passed 300,000 in-memory starts and handoffs across Spot, perpetual and prediction products with four writers, 600,000 ordered facts and zero in flight at shutdown. This isolates the writer and provides no exchange latency estimate.

The targeted tests include the following deterministic cases.

| Area | Evidence |
| --- | --- |
| Worker and preview | Continuous EOF before processing closure, sibling survival, same-ticket replacement, consumed single with STOP, static Worker admission and first write, rejected preview across first uncertainty, real revocation. |
| Cancellation and limits | Ambiguous placement and cancellation, applied and unapplied attempts, opposite-side conflicts, cumulative exposure, no extra admission between ticks, stale mark and an unrelated gap. |
| Recovery | A held partial survives a mismatched proof. Legacy ACK and unknown corrections wait for their own durable receipt. A fixed one-way USD-M synthetic order checks missing, conflicting, stale-epoch and matching reverse observations. The observer time limit is exercised separately. |
| Operator | New epoch B after operator resumption, reduce-only, cancellation on drain, duplicate, STOP, wrong principal, changed binding, renewed hold and uncertain cancellation history. No exit fill is implied. |
| Refusals | Verified causal release, legacy shape, invalid attribution, replay of personal and Worker orders and no installation for refused admission. |

A full USD-M manual Desk opening is unavailable in ordinary controlled provisioning. The USD-M tests use isolated in-process evidence. The exact Worker disconnect interleavings, static protection and exit variants, price update and operator permission cases are not all driven in the packaged window. No test flag or alternative provisioning route is added to the distribution.

## Closure and report revalidation

[ADR 0230](docs/adr/0230-contract-closure-and-report-review.md) covers the two follow-ups. The isolated driver uses the ordinary package CLI, private Control, Worker, Service, Journal and a loopback native peer. No external account or deployed profile is involved.

In `plans/2.5.0/work/ui-kit-01`, the previous archive failed B preflight after A retired (`pkg-lifecycle-6old.log`). A separate delayed installation demonstrated B installed at 9, A partially filled at 10 and B retired without sending (`pkg-reports-6olde.log`). Early driver attempts delayed a request instead of an installation or used an incompatible cursor context manager. Those runs are excluded. Development Service probes subsequently exercised retirement, grant renewal and partial fill with cancellation. The first same-ID probe reused the Worker version and correctly failed. Version v2 passed. These probes used a development Service alongside earlier binaries and cannot establish release behavior.

The two Core integration targets in `position-06a.log` passed 22 tests, including a held Spot buy valued at 100 plus an installed buy for 100. Both strategy and account limits of 199 denied that order. An exact 200 and a distinct instrument passed. These are deterministic source checks.

After the second and third reviews, `lifecycle-runtime-06k.log` records 107 passing filtered runtime tests. The earlier compile failure in 06h and two failing cases in 06i are superseded. The mock writer now models a second first-byte check after WouldBlock. A transport that does not retry reports a zero-prefix risk restriction. The targeted tests force a report during Journal acknowledgement, below the outer dequeue check, before the first byte and during the mock syscall. They cover a retained authorization, interleaved local credits and debits, stale input, cancellation, STOP, scoped release, an expiry and retirement status after reloading the revocation log and Core state. The reload is a state reconstruction, not a process restart. `lifecycle-core-06c.log` records three passing Core unit checks. `position-06b.log` repeats the 22 passing Core integration checks.

The desktop work used synthetic bridge calls, Chromium with simulated IPC and TypeScript checks. The bridge checks covered account stop, identity, account orders, controlled desk and scoped stops. The revised scoped stop suite included 11 cases. The final `strategy-stop-6.log` reported eight passing scenarios, including a reused contract name, receipt-only account stop and independent emergency controls. The desktop release executable was rebuilt with SHA-256 `d24a7ac341e7fd6c8584abf5550cb953297512a2c3abd0d9381a42e9ed4804c4`. These checks do not exercise a native window or a live service.

The fourth review changed the ordering of the pending-input check, scoped the economic close and accepted a second authenticated command as the sole owner of the same economic end. `lifecycle-runtime-06l.log` and the final `lifecycle-runtime-06m.log` each record 107 passes of the filtered suite. The final run includes a claimed B awaiting its first write, A stopped with its own UNKNOWN and reserve still held, and B writing once using its original lease. Both STOP orderings require a verified retirement before and after the stop log reload. Cases inside tests are not separate test counts. The timing of a registration precisely inside a predicate was reviewed in source, not instrumented in the release binary. The initial-stop restart lease was checked in source with separate scoped restart and writer regressions. The combined restart and late registration interleaving was not forced in an installed client.

## UI-KIT-07 candidate and remaining investigation

The fifth review covered the first transition from a handed-off order to a bounded UNKNOWN, the handoff to a reviewed successor on the same closed book and a matching reason on an unrelated account stop. The last filtered native run, `lifecycle-runtime-07b.log`, passed 111 tests, including the original Worker lease, detached and closed Worker cases. The earlier 110-test run did not contain the last Worker test. The handoff and same-reason counterexamples were forced in source tests. UI-KIT-06 was held before packaging.

UI-KIT-07 is a local, ordinary Windows 2.5.1 release build. ZIP SHA-256 is `ad83a68aadd41dab0e2031b0f5852999de28992e0fd7bbd33143028345df2370`. The locked Rust 1.100.1 build used interval, CPU Candle and native Polymarket. The native digest over 668 files was `fc88b0e4a90e8f6f6904e7e9c58304b324aa5737c4dddcc8045519a71cb73811`. The candidate digest over 1,545 files was `d41130365e6ae15e038610dbd8c0c26fcf62ac10ccdfb2803e96fd19feb21fbd`. See `source/evidence/release/ui-kit-07` for build and distribution evidence. All 1,756 ZIP members matched the extraction, 12 native executables matched the build records, and the desktop matched the UI-KIT-06 executable above.

All ten planned checks returned zero. Logs under `plans/2.5.0/work/ui-kit-01` use the pattern `pkg-<name>-7.log`.

| Checks | Direct result |
| --- | --- |
| identity, bridge | Archive verified. Eleven packaged bridge tests passed with a simulated control endpoint. |
| lifecycle, renew, reuse | Verified A's retirement before B, grant extension in the same generation and reviewed activation of the same name with a new Worker version. Each scenario produced one successor POST. |
| reports | B installed at 9 before A's two-unit fill at 10. A's remainder was cancelled. B was acknowledged once, including after a duplicate submission. |
| cancel, waiting, cold | A refused cancellation followed by a confirmed open order supported a second reviewed attempt and one terminal release. Two waiting requests retained distinct terms. Selective withdrawal left one transmission. Cold restart preserved the original terms for review with zero sends. |
| exit | Controlled Spot and perpetual exits each used one attempt and a durable stop, with both positions flat. The perpetual proof was first deferred. |

### Extra check on first uncertainty

The ACK loss driver drops the loopback reply after accepting A while B waits for its installation. Both are buys on the same instrument. The driver requires the Journal to show the first acknowledgement observation between B's installation and its transport. The two modes have different scopes.

- Only A hidden. The earlier archive failed in `first-unknown-05f.log` with a matched account observation, about four seconds left and only A received. UI-KIT-07 passed in `first-unknown-07q.log` and `first-unknown-07s.log`, the latter with a 3.8 second delay before B. A remained UNKNOWN with 0.11 held and zero released. The peer received A and B once each even after submitting B again.
- Order and trade queries unavailable. In `first-unknown-07a.log` the peer received A alone. B was installed at 8, A's unknown observation recorded at 9, and B proven unsent with a release at 11. The initial temporary fixture did not retain the reason reference or timing of the refusal. Later observed passes include `first-unknown-07b.log` through `07f`, `07h` through `07p`, and `07r`. The rebuilt driver records transport evidence and remaining time. The failure remains unexplained and blocks an unconditional acceptance claim. In `07g` B reached transport before the observation and the ordering assertion failed. That run is excluded. The earlier `05a` and `05b` setup failures and `05c` with a promptly recovered A are also excluded.

No real accounts, new desktop window interaction, installation, tag or publication are covered by this verification. A loopback receipt demonstrates delivery to the controlled peer only.

### Sixth review and the missing 07a refusal evidence

The regular UI-KIT-07 binaries were unchanged. The original `first-unknown-07a.log` only recorded the ZIP identity, submit result, final states, Journal event names and counts, and a peer count with A's hold flag. Its disposable database and per-run transport files were removed by normal fixture cleanup. In particular, event 10 lacks the writer identity, causal reference and wire digest in the surviving output. There is no proof of a first byte for B. The original observation cannot distinguish a local seal from a gateway refusal. A being UNKNOWN before B was released does not establish causation.

The response-loss driver now selects B's transport by its own order identity, records the writer and refusal evidence on failure and checks both hold amounts. Trials used private loopback peers, separate temporary PostgreSQL clusters and the same verified ZIP. These were separate account fixtures running concurrently. A and B shared one account in each fixture. The initial stress runs (`first-unknown-r6a0.log` through `r6a3`, `r6b0` through `r6b5`, `r6c0` through `r6c5` and `r6d0` through `r6d5`) did not reproduce a spontaneous refusal. The d runs varied the timing of the lost response. This cannot establish absence of a timing defect.

| Final run in plans/2.5.0/work/ui-kit-01 | Injected condition in addition to query outage | What distinguished the result |
| --- | --- | --- |
| first-unknown-r6g0.log | Set B's deadline to 0.7 seconds before the delayed installation | Service sealed B locally. The causal reference matched DEADLINE_EXPIRED and the remaining budget was negative by 306 ms. |
| first-unknown-r6g1.log | Synthetic peer returned zero allowance for B | Gateway refused B with EXCHANGE_ALLOWANCE_INSUFFICIENT and over four seconds remaining. |
| first-unknown-r6g2.log and r6g3.log | No extra refusal, immediate drop and 0.32 second delay | A remained UNKNOWN with 0.11 reserved. B reached the peer once, including after a duplicate submit. |

Both negative controls reproduced all five original output lines exactly, including the eleven Journal event types in order. They deliberately changed different inputs. Neither explains the historical event. An earlier control attempt (`r6e0`) exceeded the database wait and never reached the target state. It is excluded. The final controls used the original 0.85 second installation delay. Keep 07a open. No archive was changed, installed or published.

## Previous ZIP evidence

UI-KIT-05 is a local Windows x86-64 release-profile candidate. Its 50,045,497-byte archive SHA-256 is `f5604f572d1ae62693a572e6f778288a2870294429439debcf1f9f3f57083558`. Build and distribution evidence is under `source/evidence/release/ui-kit-05`. The regular locked Rust 1.100.1 release used interval, CPU Candle and native Polymarket. The 667 native inputs and the 1,543 candidate inputs were stable across compilation. The candidate digest was `a446df33526372a46dc766065f7ced1bd835901170707593c157a6eed842266c`. The unchanged desktop executable from the UI-KIT-04 desktop build was reused and matched its original record, SHA-256 `3602060212f4e48e6d1015d9814801149056917a54d2b1334ec8991ffa545d59`. The bridge and trading binaries are those of the new candidate. UI-KIT-04 was held before packaging for the lifecycle review.

All eight clean-environment checks passed. The ZIP identity driver checked 1,756 files against the extracted directory, including 12 native executables and the desktop. The following local logs are under `plans/2.5.0/work/ui-kit-01`. Names below use the pattern `pkg-NAME-5.log` unless stated otherwise.

| Evidence | Verified result |
| --- | --- |
| identity, surface | The ordinary stdio catalog exposed 79 distinct tools, including the 11 additions with checked schemas and annotations. The four private reads were denied by default. |
| depth, record | Spot, USD-M and Polymarket loopback books kept 1, 7 or 20 of 22 levels per side and rejected 0 and 21. MCP recording covered duplicate requests, restart, observer retention and replacement. |
| history, manage | All 207 synthetic history sessions paged without duplication. The packaged SDK refused stale revisions, pending changes, active files, changed contents and hard links. Purging one stopped recording left an observer and another recording intact. |
| pkg-trash-5b.log | Windows UI Automation used the extracted desktop, a disposable profile and a loopback Reader. It switched theme, rechecked Agent status, entered seven levels, tested connectivity, recorded 27 events, stopped, reused the settings and moved the recording to Trash. Restore preserved the original bytes. A second move and confirmed permanent deletion removed the file and catalog entries. The first run stopped because the isolated PowerShell profile lacked Get-FileHash. Only the driver changed to compare bytes directly. |
| cancel, waiting, cold | A verified open cancellation refusal allowed one additional deliberate attempt. Duplicates produced no additional effects and terminal release happened once. With an isolated read grant, two waiting requests were distinguishable. Private Control withdrew the selected request and the other reached the peer once. During deliberate Supervisor restart the Reader reported a closed socket and one undelivered market event. The order identities and results survived. Separately, a restart with both requests still waiting returned both original sets of terms for review and produced zero installations or sends. |
| exit | The ordinary controlled Spot and perpetual lanes each submitted one exit. Missing perpetual proof left that lane pending until the proof arrived. Both ultimately confirmed durable STOP and flat positions. No private desktop buttons were clicked. The precise same-account concurrent tests below are native fixtures. |
| paper | Missing durable STOP produced the same shutdown refusal after reconnect with one command write. After durable STOP a fresh request reached EXITED. A separate simulation preserved one fill and produced zero sends through two restarts. Synthetic approval allowed the original paused installation to resume with unchanged expiry. |

## Prior build

UI-KIT-03 uses the regular locked Rust 1.100.1 release, CPU Candle, interval and native Polymarket combination. The native build record identifies 667 native files and an unchanged 1,542-file candidate input digest `8a7151c1819d80a49ec3f5d399c3abad4611b07ce78eec5891ff5d9e273ad45c`. The desktop executable SHA-256 is `f44820434659a5f5de7e6f8a80be871937f96f0c61046e5dedfbcc81a8eb3974`. Local build and packaging records are in `source/evidence/release/ui-kit-03`. The earlier UI-KIT-01 build predates the MCP additions. UI-KIT-02 predates the custom depth and specific recovery refusal.

## Focused checks

- Twenty Rust runtime cases passed, including exit release after unrelated delivery, changed dependencies at journal confirmation and first transport write, and waiting ticket ownership. The precise race and negative injection tests use deterministic runtime fixtures. They cannot prove external exchange behavior.
- The production Vite output rendered the five supplied design scenarios and a compact English variant with synthetic IPC. The desktop browser checks passed for markets, strategy stop, reports, settings, account stop, waiting terms and manual identity. The account order and cancellation projections passed separately. Synthetic tests cover stale capture selection, observers, two active streams, 55 imports and cross-page search. Additional settings checks cover simulated scaling, stale selections and grant saves. This does not establish physical DPI behavior, all localized layouts or a real connected client.
- The combined MCP source run passed 51 cases in test_ai_capabilities, test_connection, test_live_read, test_paper_lifecycle_tools and test_proposal_archive. The separate 17-case proposal run overlaps archive coverage. It checks receipt provenance, generation and native order identity using synthetic data. Live reads refuse lost permission, missing authority and changed bindings. Only verified unchanged proposals retain links. The controlled lane cannot attest to private cash.
- Reproduction drivers use an isolated profile, local loopback peers and disposable PostgreSQL where needed. See drivers, waiting requests and cancellation retry. Local logs are under `plans/2.5.0/work/ui-kit-01`.

## Pre-package review

The initial operator test advanced a transport fact only. Additional checks inject actual ordinary venue acceptance and an identical, already booked fill before journal confirmation and first write. The review also covered a different owner changing its exit restriction, attempted reactivation of a retired review, pending input, wrong account, revoked authority, STOP and changed risk. These injected races run inside the native test binary. They do not carry an exchange connectivity claim.

The controlled fixture first refused a position transfer without original execution evidence. Booking the simulated execution and fee exposed a separate Core rejection of contract-local risk entries. The follow-up exercises the same claim with an unresolved 0.5 buy and a non-crossing 0.6 sale of independent inventory. A separate pair tests overlapping journal waits and expiry of the later order without a new acknowledgement. The evidence for these cases is distinct from the packaged single-strategy Spot and perpetual exits.

The final focused runtime rerun passed 25 tests in `exit-candidate-7.log` with interval, native Polymarket and controlled capital fixtures. The dual-drain case reloaded the actual operator receipts through a Core state snapshot before admission. Each owner waited for its own journal prefix. In the expiry variant the later order expired with no journal advance, the first was sent once, and maintenance sent nothing. In the unresolved-order case the sale reached the in-memory transport once with the original lease. Changing inventory, expiring the account mark or expiring the strategy mark prevented the write. The sibling's cash hold remained unchanged. This checkpoint test does not establish a full two-Worker cold boot or every historical generation. The dedicated independent Spot portfolio code compiled but its combination with a sibling drain did not have a separate end-to-end run.

Three Core checks passed in `core-policy-7.log` for bound operator receipts, missing strategy cancellations and the latest reduction receipt including a superseded record and malformed history. The controlled desk and manual identity suites passed 6 and 7 cases respectively. The Paper transition suite passed 4 cases. The source MCP suite includes a 33-reserve truncation, a 32-row complete report, a contract without queried history, command mismatch, lost responses and terminal refusal replay. A refused Paper command can follow a STOP or approval consumption. Inspect actual state separately.

## Product limits

Prediction selection uses verified public bindings. The library shows retained public bounds and gap counts where supplied. It cannot infer missing gap intervals or reconstruct a public raw preview. Legacy Reader sessions retain their own preview and time semantics. Contract generation identifies installation identity. It does not identify a strategy source revision. Reuse validates settings and waits for an explicit start. The dynamic research workspace remains undecided.

The report and contract closure limitations of UI-KIT-05 are tracked separately above. Stale or unbound resources remain unavailable. A stale Paper connection does not enable automatic retry. Recording deletion excludes active streams and legacy Reader logs. A system interruption during permanent removal can leave metadata.

## Prior ordinary ZIP evidence

UI-KIT-03 SHA-256 `6d0ab5092c45c9a21a99edeb1bc68abc4e72d73b31ba8bcd374183622772f510` passed all eight clean environment checks. All 1,756 members matched the extraction. Twelve distributed native executables, including helpers, matched the native build evidence. The desktop matched its own record. This package predates desktop recording deletion. Its local log suffix is `-3final` except where noted.

- The Windows UI Automation run (`pkg-window-3launcher.log`) opened the actual optimized desktop on an isolated profile initialized through the packaged launcher. It changed theme, opened AI access, inspected live-read and connection controls, rechecked connection and entered 7 for a Spot recording. Test connection created no archive. Recording received 27 loopback events and stopped. The library confirmed a verified file and returned to setup without restarting. The initial bare launch lacked a principal and correctly withheld the permission editor.
- Public Reader streams for Spot, USD-M and prediction contracts each returned the best 1, 7 and 20 levels per side from 22 supplied levels. Requests for 0 and 21 failed. The SDK recording check used 7 of 9 levels, verified the duplicate and replacement behavior and kept an observer attached. The history test used synthetic indexes against the packaged bridge for 207 sessions. These checks do not test external connectivity.
- The ordinary stdio catalog listed 79 distinct tools and matched all 11 new schemas and read/write annotations. All four private queries were refused under the default Research and Paper scopes. With an isolated live-read grant, controlled activity returned the two original waiting requests. The account query explicitly withheld unverified cash. Pending review was empty. An unbound proposal was refused.
- Two waiting requests could be distinguished. After withdrawing one through private Control, only the other reached the peer once despite duplicate submission. This run restarted only after both had left WAITING. It checked historical terms, not pending request recovery. The first driver required the literal staging basename `stage`. A fresh extraction of the identical ZIP passed in `pkg-waiting-3stage.log`. The synthetic Reader logged a closed pipe at fixture teardown. The final bridge rows were ACKED and WITHDRAWN. Cancellation retry showed a verified open remainder after a refusal, two explicit attempts, no duplicate effects and one terminal release. Spot and perpetual exit each reached the controlled peer once, with durable stops and verified flat balances after deferred proof. Private order tests exercised native components and projections. They did not click private order actions in a live desktop account.
- The public Paper Supervisor reached READY and PAUSED, refused an early resume with the specific recovery code and exited after durable STOP. A fresh MCP process replayed three receipts without restarting the service. Separately, a disposable simulator with harness-managed packaged peers retained its paused installation through two cold boots without new sends. Missing approval failed. The ordinary resume tool reached ACTIVE with the existing expiry after synthetic operator approval. A duplicate left the same Worker and a single simulated fill. No real approval dialog was exercised.

