# Testing Myrmeon on Windows

## Desktop order flow

From the desktop directory run node tests/check_manual_identity.mjs, node tests/check_account_stop.mjs and python -X utf8 -B tests/check_account_orders.py with the offline browser fixture. Exercise recovery_review_ in runtime tests. Then use extracted Windows binaries, a cold instrument, a disposable PostgreSQL cluster and a synthetic peer. Check zero writes during preparation, a single write after acceptance and no duplicate on replay. Keep GUI simulation separate from packaged peer evidence.

## Contract termination and revocation

Repeat the expiry procedure below with end and revoke. Check the desk and shared breakdown of 1 + 19 before the first draw. Verify a repeated bound stop produces one closure event. Run the runtime e1_scoped_stop tests for interrupted closure. In the desktop directory run node tests/check_account_stop.mjs to exercise the collapsed balance summary and detail disclosure.

## Expired contract idle cash

Run the capital_management integration test in myrmeon-core. From the product directory run tools/check_shared_quote.py with the extracted bin directory, PostgreSQL bin directory and expiry as positional arguments. Check 1 available while the dedicated contract is live, 20 after closure and grant expiry, then one peer write despite duplicate submission, 15 held, 5 left and 14 drawn from the closed book.

## Manual submission readiness

From source/desktop run `node tests/check_recovery_evidence.mjs`. The synthetic React rendering check separates retained orders under review from shared conflicts, stopped gateways and unavailable manual review. It does not submit orders or verify an installed desktop.

## Retained-order acceptance

Use [the synthetic manual driver](../plans/2.5.0/harness/check_manual_prediction.py) twice against the ordinary release archive and disposable PostgreSQL. Run once with the default arguments and once with `--history-offline --check-ready`. The peer withholds its first history reply until the second Service epoch reports readiness. A two-second escape timer records a failed dependency even if the Service starts later. Supply a separate unused `--out` path each time. See [commands and expected counts](../plans/2.5.0/work/recovery-feed/manual.md). The deliberate history outage must continue through B and C. Confirm a fresh observation after each acknowledgement, 7.15 pUSD held in total, no duplicate requests sent and no write after STOP. The separate late execution case must post the fill and fee once across replay. Compare [Spot](../plans/2.5.0/harness/check_running_hold.py) with `--restart` and [the static prediction Worker](../plans/2.5.0/harness/check_packaged_prediction.py).

For first-write timing, run `order_isolation_first_write`, `watch_signals_first_detail_ahead`, `wallet_history_retained_order` and `wallet_history_retains_finalized`. Include `personal_isolation_replays_inventory` for the scoped restart guard and the Core `c8_` cases for legacy receipt positions. These are component checks. A packaged manual submission test separately verifies delivery.

For the current wallet observer, include the Rust filters `order_isolation`, `personal_isolation`, `watch_signals_`, `r2_watch_`, `recovery_lookup`, `recovery_review`, `wallet_history` and `history_conflict`. Check a stalled history response separately from an immediate failure. Exercise the bridge against the packaged CLI and use an isolated profile for a native window check. An intercepted Chromium test cannot establish an actual write.

## Market overview and order review

From the project root use the offline test interpreter with -X utf8 -B. Pass the extracted program root to plans/2.5.0/harness/check_market_overview.py. For an isolated desktop session with no other client, pass the extracted root and matching archive to plans/2.5.0/harness/check_market_directory_window.py. Use the archive and a new output directory with plans/2.5.0/harness/check_running_hold.py and supply --pg-bin and --restart. On a machine with PostgreSQL 16 use Windows PowerShell to run tools/test_journal_database.ps1 with -PgBin and -ToolPath pointing to the packaged scripts/journal_database.ps1. No user profile or live venue is required for those checks.

Filter the runtime library tests with recovery_lookup_, wallet_history_, order_isolation_, personal_isolation_ and independent_sale_ under interval and polymarket-native. Check the account bridge with desktop/bridge/tests/test_account_stop.py. Record actual installed behavior separately from synthetic reads.

## Offline maintenance regression

From source under Windows PowerShell, set $archive to the approved absolute ZIP path. Use a fresh disposable TEMP directory. The fixture uses synthetic evidence and never starts the desktop or writes a login entry.

    $dir = Join-Path $env:TEMP ([guid]::NewGuid().ToString('N'))
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File tools\install_release.ps1 -PackagePath $archive -Prefix "$dir\installation" -Tag before
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File tools\test_maintenance_handoff.ps1 -Directory $dir -Archive $archive

Require refusal on a changed reserve, an in-flight send and a pinned selector. Verify both slots, successful smoke and the scratch shortcut. A live owner must also refuse the prepared apply.ps1 with -CheckOnly. This does not test Windows sign-in or a real venue.

## Shared recovery acceptance

Use the ordinary interval, Candle CPU and native prediction build. Run `cargo test --locked --offline -p myrmeon-core --features interval --test capital_management` from `native`. Check the donor identified in the acceptance event while an earlier donor has an unconfirmed capital posting. Compare event replay, checkpoint restoration, partial execution, fee corrections and duplicates. In the bridge suite cover failed exchange and local reads separately and replacement of the responding writer.

For the Windows ZIP use its extracted `bin` directory, a local PostgreSQL tools directory and a new output directory. Use only the synthetic local peers and disposable databases configured by the drivers.

* Run [the process driver](tools/check_independent_spot.py) with `--native --bin-dir <bin> --pg-bin <pg> --output <new-path> --cases restart-open restart-unknown restart-lost restart-stop-pending restart-stop restart-strategy-stop restart-revoked restart-expired`. Verify the previous order ID and reservation at each epoch, no writes on replay, one B acknowledgment after fresh input, and no additional submission at the next restart. Inspect negative cases separately.
* Run [the shared cash driver](tools/check_shared_quote.py) with `<bin> <pg> worker`, then with `manual` and `race`. Check the original 20, the 15 hold, the remaining 5 and the peer receipt. The test uses a zero fee schedule. The separate Core cases cover nonzero fees.
* Open the extracted desktop in a disposable profile with the out-of-package synthetic registry and observer. Use Accounts to refresh once. Require a new observation on the original Service, a matching receipt, local cash and no order. Select another account and check that the original receipt disappears. Do not treat a mocked status response as a current venue observation.

See [the validation record](VALIDATION-2.5.0.md) for actual execution and exclusions.

## Verify order isolation

From `source/native`, use offline Cargo with the pinned toolchain. Run `cargo test --locked --offline -p myrmeon-core --lib --features interval -- order_isolation prediction_recovery` and `cargo test --locked --offline -p myrmeon-runtime --lib --features interval,polymarket-native -- order_isolation personal_isolation retained_ recovery_lookup wallet_history_ wallet_inventory_`. Check the number and names of executed tests. The in-memory transport is a first-write check.

For the process exercise, build the separate controlled development binaries with `interval,polymarket-native,capital-controlled-fixtures`. Run `check_order_isolation.py` in `source/tools` with `--bin-dir` pointing at those binaries and `--pg-bin` at the installed PostgreSQL tools. It creates a new temporary cluster and synthetic profile on loopback. The controlled authority switch is forbidden in the release. Never supply a real profile, order or connection. Verify the independent desktop tests in `desktop/bridge/tests/test_manual_identity.py` and `desktop/tests/check_manual_identity.mjs`.

For the ordinary Windows distribution, use a clean extracted directory. Run `plans/2.5.0/work/order-isolation/packaged_spot.py` from the repository root with the extracted bin directory and the PostgreSQL tool directory as its two arguments. The program uses the native controlled Spot adapter, a temporary synthetic profile, the normal operator entry point and a private database. It withholds the next observation after losing the first receipt. An immediate preview must report a recheck. A separate resting request with explicit permission to wait must remain unsent until the observation returns and produce one new peer acknowledgement. Confirm both holds and deduplication. No controlled capital build feature is required for this check.

## Account connection and failed startup

Run the bridge discovery command below twice with the file patterns shown. Both use synthetic inputs. From desktop run the renderer checks with the existing Playwright Core and Chromium. Set PLAYWRIGHT_CORE to the installed module directory and CHROMIUM_PATH to the browser executable if they are outside the defaults.

~~~text
python -X utf8 -B -m unittest discover -s desktop/bridge/tests -p test_account_registration.py
python -X utf8 -B -m unittest discover -s desktop/bridge/tests -p test_account_observation.py
cd desktop
node tests/check_account_observation.mjs
node tests/check_account_stop.mjs
~~~

From native run the focused library tests with the local offline toolchain.

~~~text
cargo test --locked --offline -p myrmeon-runtime --lib --features interval,polymarket-native -- failed_launch_keeps unverified_private_read tls_failure_does registered_polymarket_wallet_reopens
~~~

Check that a refused connection and a verified terminal exit expose only manual recovery. A running PID, missing proof, conflicting scope, timeout or stale failure must not expose recovery. Exchange refresh and local status checks are distinct. Checking service status must never dispatch recovery, change permissions or submit orders. Keep packaged checks separate from authenticated operator use. Use the desktop build script's optional -EvidenceDir with a fresh absolute path to preserve earlier records.

## Backtest report notices

From desktop run `node node_modules/typescript/bin/tsc --noEmit` and `node tests/check_report_view.mjs "C:\Program Files\Google\Chrome\Application\chrome.exe"` with an installed Chromium browser. The test uses a disposable profile and synthetic IPC. It covers missing report proof, an unavailable report, changed bytes and an inconsistent report index, plus returning to verified data.

## Windows rebuild 05 · independent Spot orders

Use the repository root, the existing isolated Windows interpreter and the offline Rust toolchain. The [verification driver](../plans/2.5.0/harness/qa_250_rebuild5.py) reads the original build, smoke, privacy and consumer records. It checks the complete ZIP against the extraction and pins the programs and driver files before and after use. It needs the verified package stage, the isolated consumer run and the dedicated local PostgreSQL binaries referenced by the harness. It uses original controlled loopback test identities only. Never substitute a production configuration.

```powershell
& ..\testpy\Scripts\python.exe -X utf8 -B -u plans/2.5.0/harness/qa_250_rebuild5.py --run zip-01 --verify-only
```

Verification-only mode rechecks saved receipts. For an independent run choose a fresh directory name under the same work area and omit the verification-only flag. The original setup purchase and two unresolved bids are excluded from counts of new orders. Check the identity of each Journal installation, peer receipt, fill and commission. Verify unchanged A/B reserves at each snapshot. A blocked restart demonstrates no resend. It cannot establish that a new writer may trade.

The [case record](../plans/2.5.0/evidence/engine/13-cases.md) describes the focused Core tests. Keep the [writer checks](../plans/2.5.0/evidence/engine/13-gateway.md) separate from process evidence. The ordinary optimized binaries must have only interval, Candle CPU and Polymarket native features. Never ship fixture switches or controlled peers.

## 30 December 2026 UTC · Windows 2.5.0 rebuild 4

Use the [three-scope procedure](../plans/2.5.0/evidence/engine/12-joint.md) with the original test interpreter, installed Rust toolchain and offline dependency cache. The [consumer probe](../plans/2.5.0/harness/qa_rebuild_250.py) requires `--rebuild 04`. The [archive checks](../plans/2.5.0/harness/qa_250_rebuild4.py) use a new `--run` directory and a verified extraction. Run its `--verify-only` pass against the same files. Keep assertions enabled. Only local synthetic peers, disposable PostgreSQL, isolated PAPER and LIVE_CONTROLLED are in scope. Missing pins, incomplete scripts and failed runs are not release evidence. Direct CLI and library tests do not cover desktop interaction.

## 30 December 2026 UTC · Windows 2.5.0 rebuild 3

Use the [three-scope acceptance guide](../plans/2.5.0/evidence/engine/11-joint.md). The [inventory and consumer probe](../plans/2.5.0/harness/qa_rebuild_250.py) takes `--rebuild 03`. It defaults to the previous rebuild. Run [the focused checks](../plans/2.5.0/harness/qa_250_rebuild3.py) against the same verified extraction, using a fresh run directory, the existing test interpreter and disposable PostgreSQL. The checks require Python assertions. Never point the probes at installed profiles, an existing database or a real venue.

Keep the two timing controls separate. A gap result must show PROVEN_NOT_SENT before proof expiry. The expiry case deliberately allows the same one-second proof to expire. Mixed decimal and tagged history in Core, a stopped legacy takeover and actual tagged POSTs are separate tests. Verify both reviewed implementations with the packaged preparation helper and Worker. Check the first fresh no-order decision, the separately approved sale, withdrawal and blocked retry.

## 30 December 2026 UTC · Windows 2.5.0 rebuild 2

For the second ZIP use the recorded release probe with the consumer and range selections. Direct the Worker and ownership probes at the verified extraction. Keep the first distribution as a separate reference. [Release evidence and limitations](../plans/2.5.0/evidence/engine/windows-250-r2.md)

## 29 December 2026 UTC · Development after the 2.5.0 distribution

Use the [selected commands and evidence](../plans/2.5.0/evidence/engine/10-joint.md) from the checkout root. Build the ordinary local binaries and the `capital_management` integration test with `--no-run` for the latter. Use the test executable emitted by Cargo for this build. Both probes require a disposable local PostgreSQL instance and enabled Python assertions.

- [Worker recovery](../plans/2.5.0/harness/qa_worker_pair.py) takes `--bin-dir` and `--pg-bin`. Require both interruptions before either confirmation and zero Gateway attempts on cold restart.
- [Ownership](../plans/2.5.0/harness/qa_ownership_journal.py) also takes `--test-exe`. The driver selects the synthetic case and exchanges events with the child over standard I/O. A standalone Core run omits this database round trip. Require the second Journal to acknowledge the repeated row without advancing the prefix.

## Windows x64 distribution checks

Use the pinned [build procedure](release/BUILD.md) with matching product and lock versions. Confirm desktop file version, product version and SHA-256 against the fresh desktop build record. Require the native build and source digests to be stable, nine application binaries, three discovery helpers, the desktop, the reviewed dependency inventory and the extracted smoke result. Verify the adjacent checksum and `SHA256SUMS` against the same archive.

The [candidate check](../plans/2.5.0/harness/qa_release_candidate.py) runs against the package script's clean extraction. Use a fresh output directory for each selection. `consumer` invokes the packaged verifier with an isolated Python 3.12 environment and an empty loopback PostgreSQL cluster. `recovery` exercises the packaged binaries across two reviewed releases. `window` is a separate WebView2 interaction. Only use `--allow-one-copy` with explicit permission to replace the Windows clipboard once. It checks the application response and Windows sequence change without reading the clipboard. Never count a desktop bridge handshake as window interaction. The installation and machine upgrade procedures remain separate.

For [later shared PAPER recovery](../plans/2.5.0/evidence/engine/release-pair.md), use the verified extraction and a private disposable PostgreSQL instance. Require both ACKs and the sealed pause before terminating the fixture Service. Reconcile one fill and terminal per order, independent balances for each strategy, no residual reservation and no new submission after recovery. The [T1–T8 matrix](../plans/2.5.0/evidence/engine/release-markets.md) links the five drivers, scopes and receipts. Keep the original archive and use fresh trial directories.

## 2.5.0 · Later PAPER settlement and Candle compatibility

Use the [follow-up matrix](../plans/2.5.0/evidence/engine/close-08.md) to select the affected checks. These checks require only isolated fixtures. The command logs record the original local paths and output locations. Use fresh output locations for a future investigation.

- [Core selections](../plans/2.5.0/work/close08-01/s08-core-01/command.txt) cover cross-account isolation and both current Candle readers. Independently verify the archived producer with the [S08 procedure](../plans/2.5.0/evidence/engine/09-s08.md). Its historical failure indicator describes the retained log.
- With the [recorded Runtime features](../plans/2.5.0/work/close08-01/runtime-01/command.txt) select `paper_pending_cycle`, `rc4_isolation_symbol_local_alias_never_proves_the_other_purchase` and `shared_paper_rechecks_original_files_after_queue_before_first_byte`. Require the [sealed Worker case](../plans/2.5.0/work/close08-01/runtime-02/exercise.log) on current source. Verify both fresh and previous approval pairs, the original deployment, full replay, separate order owners and both durable ends.
- The [process command](../plans/2.5.0/work/close08-01/pending-01/command.txt) was recorded with `$root` pointing to the absolute development `plans/2.5.0/work` directory. Supply only matching local peers, the test-enabled Runtime test executable for `--test-owner` and dedicated temporary PostgreSQL tools. Expect the sibling to stay stopped, 101 USDT reserved before late delivery, a single additional fill and no new order on the final release. Never substitute a deployed Service or a personal database.
- [Covered accounting](../plans/2.5.0/evidence/engine/09-reconcile.md) reads retained input and output evidence. [Portfolio stdio](../plans/2.5.0/evidence/engine/08-portfolio-returns.md) compares a disposable registration with the earlier window. Neither exercises native Copy. A Copy test requires a separate disposable clipboard. Stop if the private station cannot be created.

## 2.5.0 · Live record navigation

Run [the focused checks](../plans/2.5.0/work/joined-dev-0804/orders-02/command.txt) with the isolated output and environment of the [account-order fixture](desktop/tests/check_account_orders.py). TypeScript and offline Chromium cover order ownership, original-contract return, filtering and manual history. For the private 0804 follow-up, [qa_records_navigation.py](../plans/2.5.0/harness/qa_records_navigation.py) takes a fresh two-digit trial, verifies the 0803 inventory delta and opens the staged Windows program with a temporary read-only Journal. Check My orders, My contracts, Live trading records, Fills and return. Preserve completed trials. The [full records exercise](../plans/2.5.0/harness/qa_records_window.py) retains its original route for older builds.

## 2.5.0 · Verification after the scope review

Use the private Windows checkout with the original offline Rust 1.100.1 toolchain and isolated test interpreter. Apply the affected checks in [the review record](../plans/2.5.0/evidence/engine/review-08.md). Do not use an earlier executable after a source change. Test mutable account scenarios only with disposable PostgreSQL and synthetic loopback peers.

- [Capital and listing selectors](../plans/2.5.0/work/pre08-01/capital-03/command.txt) cover dispute propagation, delivery and rate selection. After an additional opening-lot check use the [focused selector](../plans/2.5.0/work/pre08-01/capital-04/command.txt).
- [Runtime and control selectors](../plans/2.5.0/work/pre08-01/runtime-03/command.txt) cover local ownership, recurring pause, installed writer selection and stopped archive boundaries. [Ownership helpers](../plans/2.5.0/harness/selection_ownership.ps1) load functions without invoking the installer.
- [Portfolio and CLI checks](../plans/2.5.0/work/joined-dev-0803/m11-focus-01/command.txt) use synthetic documents, temporary directories and the existing local TypeScript dependencies. The [worked example](../plans/2.5.0/work/joined-dev-0803/portfolio-example.py) reads the published JSON bodies. A rendered component is separate from Tauri interaction.
- The [PAPER history driver](../plans/2.5.0/harness/qa_paper_review.py) and the [forward comparison driver](../plans/2.5.0/harness/qa_forward_closed.py) require individually pinned programs. Only the actual results in [validation](VALIDATION-2.5.0.md) establish which checks ran. Do not infer an installation or an account permission.

## 29 December 2026 UTC · Build 08 review and later source fixes

Use a disposable local directory for each process check. Keep previous logs and the original 2.4.0 inputs immutable. For new simulator reservation use `ordinary_paper_restart` and `paper_client_range` in recovery, with a loopback Spot simulator and closed local history. Require an empty matching baseline before first use, verified release before orders, STOP before Journal close and the original orders during handoff. Preserve the independent witness configuration for managed PAPER resume.

Focused selectors include `b1_paper_`, `shutdown_handoff_`, `controlled_permission_`, `m14_paper_close_cannot_pose_as_a_controlled_archive` and `live_spot_disputed_payment_needs_the_original_amount_on_recovery`. See [validation](VALIDATION-2.5.0.md) for what ran. The direct desktop check is `node source/desktop/tests/check_realized_costs.cjs` from the parent of this checkout with the existing desktop dependencies. The synthetic cases in `tools/test_paper_resume_approval.py` and `desktop/bridge/tests/test_installed_selection.py` do not contact operator accounts. Keep offline component rendering, installed-program interaction and process tests distinct.

## 29 December 2026 · Build 07 stopped after targeted acceptance

[The impact selection](../plans/2.5.0/harness/qa_combined.py) supports `--after-06` and a subset via `--only`. From the checkout root, `..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/qa_combined.py 07 01 --after-06` prints the original selection without starting programs. The consumer uses a prepared directory and skips the ten unchanged comparisons. Do not reuse consumed trial directories. The [separate sender](../plans/2.5.0/harness/qa_joined_sender.py) uses a disposable loopback cluster. Read the [two setup failures](../plans/2.5.0/evidence/engine/joined-07.md#two-unresolved-checks) before considering another trial. Testing stopped by operator request.

## 29 December 2026 · Safety fixes after Build 06

The [targeted record](../plans/2.5.0/evidence/engine/post06-safety.md) lists exact inputs, results and limitations. Reuse the successful Build 06 groups. Select affected tests only when their input or behavior changes.

- For Core and Service, use the retained [Cargo filters](../plans/2.5.0/work/post06-repair-01/rust-01/command.txt) with the same offline tooling and a private target. Use the [development build command](../plans/2.5.0/work/post06-repair-01/build-01/command.txt) for the two programs under `plans/2.5.0/work/post06-repair-01/target/debug`.
- For the [registered interruption exercise](../plans/2.5.0/harness/qa_replacement_publication.py), use the isolated Windows checkout, pinned listener and original synthetic tapes. From the checkout root use `..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/qa_replacement_publication.py N` with a new numeric trial N. Keep both temporary clusters isolated. Expect exits 86, 1, 86 and 0, a paused successor, the unchanged SQL prefix and refused resume with the old authority.
- From `source/desktop` run `node tests/check_paper_record_scope.mjs` with the local test browser and Playwright Core available. The [fixture](desktop/tests/check_paper_record_scope.mjs) uses synthetic IPC. It makes no native window or save-dialog claim.
- From the checkout root use [selection_ownership.ps1](../plans/2.5.0/harness/selection_ownership.ps1) under a permitted PowerShell host. This fixture extracts helper definitions only. No install or removal action is required. The [physical fixture procedures](#windows-selection-and-recovery-controls) are separate.
- From `source` run `python -B tests/test_license_inventory.py LicenseInventory.test_same_version_in_distinct_products_requires_both_attributions` and `python -B tools/collect_third_party_licenses.py --check`. The second command requires the existing notice tree and checks it without regenerating files.

## 29 December 2026 · Build 06 combined local results

The [combined driver](../plans/2.5.0/harness/qa_combined.py) lists groups by default. The [Build 06 combined results](../plans/2.5.0/evidence/engine/combined-06.md) record the completed 06 01 trial. Keep it intact. After a relevant change use a fresh suffix for the affected case only. Preserve the independent [matcher checks](../plans/2.5.0/evidence/engine/slippage.md) and [supervised drain](../plans/2.5.0/evidence/engine/supervised-drain.md).

## 29 December 2026 · Development build 05 and deferred fees

Use the separate command lists for [Build 05](../plans/2.5.0/evidence/engine/joined-05.md) and [both K93Z listings](../plans/2.5.0/evidence/engine/listing-charges.md). Keep the ordinary parity and consumption profile separate from the controlled CLI substitution and late-fee owner. Preserve the prior build inputs and use new directories for further results.

## 29 December 2026 · Optimized development build 04

For [delayed publication](../plans/2.5.0/evidence/engine/paper-book-recovery.md#delayed-publication-on-one-history), use the paired handoff driver with `--case delayed-publication` and a fresh output directory. Require heads 9, 13, 17 and 18. The first replacement must retain the unresolved reserve. The last adds no fills.

Use the [isolated build 04 procedures](../plans/2.5.0/evidence/engine/joined-04.md#reuse-and-boundaries) for local consumption, cash response loss and visible fee precision. The [funding window procedure](../plans/2.5.0/evidence/engine/inventory-exit.md#connected-desktop-return) requires a separate controlled operator tree. Preserve the ordinary package manifest and use new output suffixes.

## 29 December 2026 · Reserved funds on an interrupted PAPER lane

Use the [paired handoff procedure](../plans/2.5.0/evidence/engine/paper-book-recovery.md) with a current private test owner, the retained loopback peers and dedicated temporary PostgreSQL. The missing and late cases compare filtered `strategy-status` with each owner's book at the durable head. The existing `check_account_orders.py` fixture checks the notice, sibling switch, incomplete prefix and refresh without sending a trading command.

## 29 December 2026 · Returning revoked Spot inventory

The current connected scenario also verifies funding preview and two confirmations with one submission. For [adapter and UI evidence](../plans/2.5.0/evidence/engine/inventory-exit.md#funding-page-follow-up), use the existing offline test shell and run `& $py -X utf8 -B -m unittest source.desktop.bridge.tests.test_funding_bridge.ReviewBoundary.test_revoked_inventory_is_reviewed_in_base_units_and_retry_reads_receipt`. Run `node source/desktop/tests/check_funding_form.cjs` with the existing desktop dependencies.

For the [G4 check](../plans/2.5.0/evidence/engine/inventory-exit.md), use the disposable Windows environment, a synthetic loopback peer and an empty, dedicated PostgreSQL test root. Use only the private controlled programs with `capital-controlled-fixtures`. From the checkout root in the isolated shell, with `$work` set to the full `plans/2.5.0/work` path, run the single connected scenario.

```powershell
$bins = "$work/controlled-inventory-return-01/target/debug"
& ..\testpy\Scripts\python.exe -X utf8 -B source/tools/check_desk_funding.py $bins 'D:\myrmeon-pg-win\pgsql\bin' --scenario inventory-exit
```

Check the one setup purchase, two resulting positions, unchanged sibling principal, matching exit receipt and zero new order submissions on restart. A pre-acknowledgement credit is covered by the linked Core check. The process run exercises a durable return.

## 29 December 2026 · Personal recovery and focused desktop checks

Use the isolated checkout, the local test interpreter and the offline Chromium setup already described below. [Recovery scope](../plans/2.5.0/evidence/engine/records-development.md) separates the original settlement label and read-only account details from writer verification. Use unittest discovery for the selected methods. The UI fixture also checks the exact headline fee, mixed fee assets, unsettled amounts and an interrupted PAPER launch. Executing the registration file as a script runs no tests.

```powershell
$py = (Resolve-Path '..\testpy\Scripts\python.exe').Path
& $py -X utf8 -B source/tests/personal_recovery.py
$case = 'source.desktop.bridge.tests.test_account_registration.AccountRegistration'
& $py -X utf8 -B -m unittest "$case.test_resume_keeps_narrow_scope_in_the_verified_reply" "$case.test_liability_replay_is_separate_from_current_wallet_readiness" "$case.test_sync_alone_does_not_complete_a_blocked_recovery"
& .\source\desktop\node_modules\.bin\tsc.cmd --noEmit -p source/desktop/tsconfig.json
& $py -X utf8 -B source/desktop/tests/check_account_orders.py
```

The two relevant Rust tests can share one ordinary offline build. In the existing x64 developer environment with a dedicated Cargo target directory, run the following from the project root.

```powershell
cargo +1.100.1 test --manifest-path source/native/Cargo.toml --frozen -p myrmeon-runtime -j 2 --features interval,candle,polymarket-native --lib -- shared_paper_receipt_distinguishes_interrupted_launch_from_verified_recovery shared_paper_receipt_requires_complete_confirmed_head_and_launch_receipt --test-threads=1
```

For an identified optimized build, `qa_joined_consumer.py BUILD CHECK --consumer-only` checks the staged tree and isolated consumer without repeating strategy parity. `qa_records_window.py BUILD CHECK TRIAL` opens the matching staged desktop against a read-only disposable copy of the retained synthetic Spot Journal. Run the [consumer](../plans/2.5.0/harness/qa_joined_consumer.py) and [WebView driver](../plans/2.5.0/harness/qa_records_window.py) from the checkout root via the same test interpreter. Substitute two-digit identifiers. Keep each new check and trial in an unused directory. The first command requires source files matching the build inputs, dedicated PostgreSQL and the existing isolated test environment. The second requires a passing check, the local 3.12 window driver and a stopped fixture. Preserve the recorded evidence when advancing development.

## Order history and bounded shutdown · 29 December 2026

Run from the original checkout with the existing offline dependencies and [isolated local environment](../plans/2.5.0/evidence/engine/first-capacity.md#reproduction). The [native inventory and scope](../plans/2.5.0/evidence/engine/live-records-view.md) identify the debug control binary and the stopped synthetic Spot cluster. `qa_live_records.py` reads a disposable copy. Use the local `PLAYWRIGHT_CORE` and cached `CHROMIUM_PATH` for offline UI checks.

```powershell
$b = 'plans/2.5.0/work/supervised-pressure-build-01'
& $py -X utf8 -B plans/2.5.0/harness/qa_live_records.py
& .\source\desktop\node_modules\.bin\tsc.cmd --noEmit -p source/desktop/tsconfig.json
& $py -X utf8 -B source/desktop/tests/check_account_orders.py
& $py -X utf8 -B plans/2.5.0/harness/qa_supervised_drain.py --pressure --bin-dir "$b/artifacts/debug" --hashes "$b/hashes.txt"
& $py -X utf8 -B plans/2.5.0/harness/qa_listing_loss.py --trial 01 --review
```

Use the retained [drain](../plans/2.5.0/evidence/engine/supervised-drain.md), [listing](../plans/2.5.0/evidence/engine/listing-owner.md) and [capacity](../plans/2.5.0/evidence/engine/capacity-joined.md) results when those inputs are unchanged. The listing review is offline. To create a fresh listing case use a new trial number and omit `--review`. The isolated pg-held WebView driver is prepared only. Its optional `--client-sources` selects a matching historical control client and both sibling files for that one case, checked against joined-dev-01. No live profile or existing database may be used.

## Competing shared PAPER resume commands · 29 December 2026

Use the [mixed recovery procedure](../plans/2.5.0/evidence/engine/mixed-resume.md#reproduction-and-limits). The two reviews are prepared before launch. Check that the second command consumes neither approval and leaves the original registry and Worker unchanged. Only the first target can act on the next new input.

## Spot disclosure after fills and lost settlement reply · 29 December 2026

Use [the controlled procedure](../plans/2.5.0/evidence/engine/deferred-settlement.md#scope-and-reproduction) for `--scenario parallel-receipt-revoke --deferred-receipts`. The relay checks the durable SQL row while the Service still reports the previous prefix. The test requires two additional stopped owners with no duplicate settlement. It is separate from the original receipt-first run.

## Joined development checks and controlled payout · 29 December 2026

Use the [joined comparison](../plans/2.5.0/evidence/engine/joined-development.md#recheck-and-reproduction) to match the staged inventory, raw strategy receipts, controlled consumer and two separate WebView2 runs. Check [the two sealed listing definitions](../plans/2.5.0/evidence/engine/independent-listing.md#recheck) before comparing [managed handoff and SQL](../plans/2.5.0/evidence/engine/listing-owner.md). Use the [separate controlled payout driver](../plans/2.5.0/evidence/engine/claim-return.md#reproduction-and-scope) for native and Python strategies. The Python case needs the retained desktop CPython 3.12 environment to create its own profile. Preserve the restricted token and the existing finality checks.

## One ACK after two handoffs · 29 December 2026

Use [the paired handoff procedure](../plans/2.5.0/evidence/engine/pair-handoff.md#reproduction-and-limits) for lost versus delayed delivery. Require two writer handoffs, one ACK and a durable original prefix of nine before interrupting the Service. Compare both replacement epochs to the independent simulator statement. The missing case must leave one reservation in its original book. A delayed delivery must post the second trade only once.

## Mixed orders, verified history pages and supervised shutdown · 29 December 2026

Use [mixed Spot](../plans/2.5.0/evidence/engine/mixed-resume.md#reproduction-and-limits) for released reservations followed by a smaller order across a shared pause. Verify [Trading Records](../plans/2.5.0/evidence/engine/desk-history-peer.md) against a local Spot peer and SQL, and [supervised drain](../plans/2.5.0/evidence/engine/supervised-drain.md) against delayed durability. The former requires a matching controlled profile. The latter uses ordinary Windows debug binaries.

## Simulated writer contention, registered settlement and history selection · 29 December 2026

Use the [stream writer procedure](../plans/2.5.0/evidence/engine/stream-writers.md#reproduction) for independent risk domains, a colliding empty stream across Journal replacement and simulator file aliases. Run the [T5–T7 review](../plans/2.5.0/evidence/engine/t567-continuity.md#reproduction-and-limits) offline against retained evidence before considering a new cluster run. The [bridge check](../plans/2.5.0/evidence/engine/desk-report.md) exercises the registered read handler with synthetic replies. It does not drive a window.

## Execution after proven risk refusals · 29 December 2026

Run the [shared pause and interruption controls](../plans/2.5.0/evidence/engine/paired-resume.md#reproduction) against the same test owner. Compare both receipts and reservation releases to their original proposals. Expect `paper_unsent_coverage` only for a complete history of risk refusals. Require a new market update and a new order identity after launch. Check the next stopped owner and verify that the separate interrupted run preserves both obligations.

## Concurrent PAPER purchases · 29 December 2026

Use the [two-Worker procedure](../plans/2.5.0/evidence/engine/paired-writer.md#reproduction) with a disposable owner and a fresh temporary PostgreSQL database per case. Check both installations before transport, then compare both strategy books, the simulator statement and the durable order identities after each restart. An unknown outcome must preserve both holds. Repeated observations must not add a debit. Use the native fee cases separately because the process fixture uses zero fees.

## Cash reader compatibility · 29 December 2026

From the checkout root follow [the three-reader comparison](../plans/2.5.0/evidence/engine/cash-readers.md) with pinned binaries, original witness logs and an unused directory name. Require the exact RC01 unsupported-option diagnostic and the corrected account refusal. A generic process failure cannot count as either result.

## Isolated delay, fee and displayed size · 29 December 2026

Use `..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/check_arrival_deltas.py 02` with an unused numeric suffix from the checkout root. The [comparison](../plans/2.5.0/evidence/engine/arrival-deltas.md) requires nine matching BACKTEST and isolated PAPER pairs, rejection of six incompatible packets and exact restoration of both baselines.

## First-write balance in callback strategies · 29 December 2026

[Compare six retained cases](../plans/2.5.0/evidence/engine/callback-holds.md#reproduction) with `..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/rv5_spot_holds.py` from the checkout root. The interleaved three-fill probe now accepts `--first-capacity watch-exact` and `watch-short` after a confirmed NO_ORDER. On a shortage require the exact release in callback memory and no change to the original fill and terminal list. The same script now checks [three more shortage histories](../plans/2.5.0/evidence/engine/short-restart.md#reproduction) with two stopped replacements each. Require the specific checkpoint and gateway refusals after the paused depth refresh.

## Current STOP proof after first-write interruption · 29 December 2026

Use the [local cases and filters](../plans/2.5.0/evidence/engine/stop-replay.md#reproduction) with the same private Runtime for both original connections and the clean gap control. Require an unchanged historical proof, no current completion for a pending resume, a fresh account observation per replacement and zero new sends. A valid later clean STOP must retain its own proof.

## Connected prediction order history · 29 December 2026

Use [the controlled fixture](../plans/2.5.0/evidence/engine/prediction-window.md) and a fresh numeric folder. Keep both restricted callbacks and loopback allowance verification enabled. Compare the strategy owner and order reference with SQL, then compare the retained shares, cost and fee against the local fill. Verify one POST overall and no cancel or new submission during inspection. Do not change the installed interpreter or the frozen packages. For [RC6 admission](../plans/2.5.0/evidence/engine/pm-admission.md), obtain two independent valid previews before the outage. Check actual submission replies, activity, the original reserve, SQL and the peer log. After explicit recovery, compare the two unchanged previews and exclude deferred delivery.

## Static USD-M order history · 29 December 2026

[Fixed USD-M receipts](../plans/2.5.0/evidence/engine/perp-receipt.md) lists the private inputs and expected calls. Run the bridge tests for `test_perp_contract_ledger`, `test_account_orders` and `test_contract_ledger` together. Use `node source/desktop/tests/check_contract_economics.mjs` with the existing ledger file and its exact SHA-256. Replay the two pinned inputs with [the driver](../plans/2.5.0/harness/x01_perp_window.py) in `ui` mode. Check the original order, margin and fill at the matched cut. For the earlier cut require a warning and no margin or realized totals. Neither return should identify a new submission. Keep the frozen inputs for UI-only verification. [Running USD-M](../plans/2.5.0/evidence/engine/perp-receipt.md#running-service-and-moving-history) uses the same driver in `joined` mode with a fresh numeric folder. Check the order reference and each digest against the matching SQL prefix. A stopped gateway can coexist with new events. Verify that a changed first page withholds its rows until the selected order and that section are refreshed. Confirm two peer submissions in total and no new sends.

## Registered Spot backtests and contract history · 29 December 2026

Use [catalog and window checks](../plans/2.5.0/evidence/engine/registered-window.md) with a fresh local profile and the existing managed research service. Run `desktop/tests/verify_registrations.py` and `desktop/tests/check_research_submission.mjs` with the retained test interpreters. For an actual submission select the registered input, version and target in Custom, check one command and one task, then open both trades. Compare only verified input paths and retain all timing exclusions. Avoid repeating the other clients when the saved hashes match.

The [contract checks](../plans/2.5.0/evidence/engine/x01-products-window.md) separate Runtime responses, fixture metadata, desktop interaction and the distinct USD-M authorization. For the [joined Spot scenario](../plans/2.5.0/evidence/engine/x01-products-window.md#running-spot-service), use the test interpreter with `-X utf8 -B`, `source/tools` on the Python path and [the dedicated driver](../plans/2.5.0/harness/x01_optimized_joined.py). The fixture uses only disposable loopback PostgreSQL. Compare the two original bindings, charges, paged decisions and SQL history at the same prefix. Confirm that inspection creates no additional send.

## Binary resolution identity · 29 December 2026

Run the [combined offline adapter filters](../plans/2.5.0/evidence/engine/outcome-identity.md#reproduction-and-limits). Keep the indexed collection replies bound to the canonical finalized block. Require rejection of swapped IDs for both unresolved and determined CTF observations and of mixed PositionManager conditions before a result exists.

## Claim simulation and delivery disputes · 29 December 2026

[Scoped claim comparison](../plans/2.5.0/evidence/engine/t3-paper.md) and [registered delivery disputes](../plans/2.5.0/evidence/engine/delivery-liability.md) include the local commands. Check the settlement at and beyond the visibility boundary. Compare full ledgers and ensure the unscoped PAPER request still fails. The registered comparison requires fresh disposable clusters and the retained parent archive. Require an empty target after every refusal and no order against unsettled proceeds.

## Direct Spot gap through stopped replay · 29 December 2026

Run the [paired PAPER process checks](../plans/2.5.0/evidence/engine/book-gap-process.md#reproduction-and-limits) when changing shared first-write risk or unsent fee replay. Check the quality input independently of the accepted receipt. The gap must leave four samples, one release and no new trade. The connected control must settle one sale.

## Direct Spot PAPER gap · 29 December 2026

Use the [offline filters](../plans/2.5.0/evidence/engine/book-gap.md#reproduction) for changes to book recovery or queued risk grants. Verify that reconnect and compact cuts cannot restore stale references. Check zero sends for the queued placement and one handoff for a fresh placement without a new approval.

## Original shared PAPER sessions · 29 December 2026

The [selected writer tests](../plans/2.5.0/evidence/engine/first-session-review.md) cover closed sessions, retry, zero bytes and an uncertain positive write. Run [the process checks](../plans/2.5.0/evidence/engine/first-session.md#reproduction-and-limits) for changes to the approved release, first placement or session disconnect handling. The Reader case must keep the approval records current and prove zero sends. For [Worker loss](../plans/2.5.0/evidence/engine/first-worker-loss.md), use `--first-authority watch-worker` with a private Windows Worker copy and verify full capacity despite the outside hold. The connected control must match the original sale.

## Interrupted cancellation and import · 29 December 2026

The [controlled USD-M procedure](../plans/2.5.0/evidence/engine/partial-history.md#reproduction) covers the Core receipt controls and original filled child on the changed build. Use [the partial driver](../plans/2.5.0/evidence/engine/partial-process.md#local-evidence-and-reproduction) for the lost cancellation reply. Check residual margin, position and wallet independently after the terminal and require zero replacement sends. The [registered delivery procedure](../plans/2.5.0/evidence/engine/registered-delivery-cut.md#reproduction-and-scope) uses separate retained PAPER images. Compare the interrupted imports to the matching prefixes of the final stream.

## Selected recovery and financial comparisons · 29 December 2026

Use the [commands and feature sets](../plans/2.5.0/evidence/engine/qa-joined.md#reproduction) for changes to recovery eligibility, cancellation readback or market accounting. [USD-M](../plans/2.5.0/evidence/engine/qa-usdm.md#reproduction) uses `--replace-journal` for interruption after the durable writer event, retries of the original command and a new cancellation request. [RC6](../plans/2.5.0/evidence/engine/qa-pm.md#reproduction-and-scope) exercises a newly present account file. Set `STOP_REVIEW_CASES` as in the [rendered account procedure](../plans/2.5.0/evidence/engine/qa-desk.md#reproduction) to check bilingual recovery detail, stale writer and epoch changes alongside the existing STOP fixture.

## Account recovery display · 29 December 2026

Run `tests/personal_recovery.py`, `tests/personal_account_projection.py`, `tests/test_live_owner_lock.py` and `desktop/bridge/tests/test_account_stop.py` with the test interpreter. Run `node desktop/tests/check_recovery_evidence.mjs` and the desktop TypeScript project with `--noEmit` from `source`. The [controlled checks](../plans/2.5.0/evidence/engine/unsent-account.md) require no operator profile.

## Personal account conflict retention · 29 December 2026

[Unsent account review](../plans/2.5.0/evidence/engine/unsent-account.md) uses private Runtime library filters `unsent_review_`, `recovery::tests::liability_`, `recovery::tests::narrow_scope_`, `recovery::tests::rc4_cold_history`, `recovery::tests::account_witness_`, `service::personal::tests::` and `recovery::tests::missing_venue_tape`. Preserve the separate result for the earlier deferred Reader.

## Stopped input comparison and native conditional cancellation · 29 December 2026

Use [paper_postsync.py](tools/paper_postsync.py) with `--bin-dir`, `--pg-bin`, `--test-owner` and a fresh `--evidence` path per run. Compare `--prior-checkpoints`, `--check-stopped --replace-workers` and `--detached-owner-pin` with the test owner's SHA-256. These three modes require separate disposable PAPER lanes.

Run the Runtime library filters `stopped_suffix`, `shared_paper_receipt`, `usdm_cancel_`, `usd_m_cancel_`, `usd_m_algo_cancel`, `usdm_execution_close_` and `cold_trigger_handoff` plus Core `rc5_missing_strategy_cancel` and `cancel_refusal_controls::`. [Earlier idle checkpoints](../plans/2.5.0/evidence/engine/idle-input-gap.md) and [USD-M conditional cancellation](../plans/2.5.0/evidence/engine/cancel-readback.md) record the measured scope.

## Missing simulator ACK · 29 December 2026

Run [check_cash_receipt_review.py](../plans/2.5.0/harness/check_cash_receipt_review.py) with a private Replay executable and an absent scratch directory. The harness reads the retained `r4-offline-cash` data. For [T8 SQL capture and review](../plans/2.5.0/evidence/engine/t8-stream.md#reproduction), supply the optional T8 directory after the new scratch path. The opaque listing adds two cross-listing refusals per mode for 19 in total. For T4 expect four boundaries and 17 refusals per mode, including [five changes applied to both observation copies](../plans/2.5.0/evidence/engine/prior-ack.md#verification). Use Runtime library filter `simulation::committed::tests::` for [multiple owners and partial execution](../plans/2.5.0/evidence/engine/offline-cash.md).

## Product-aware contract settlement · 29 December 2026

Run the Runtime filters `x01_replacement_history_keeps_late_fills_with_the_original_order`, `position_transfer_refreshes_manual_and_enables_inventory_only_recipient_at_current_bid` and `operator_binance_spot_and_one_way_perp_require_a_matched_bounded_reduction` with controlled capital fixtures. Use [the ledger tests](desktop/bridge/tests/test_contract_ledger.py) and [desktop checks](desktop/tests/check_contract_economics.mjs) with the ledger path, digest and `--require-settlement` from [the recorded inputs](../plans/2.5.0/evidence/engine/contract-ledger.md).

## Transferred shares · 29 December 2026

Run the `capital_management` Core integration target with filter `desk::` and the features recorded in [the comparison](../plans/2.5.0/evidence/engine/transfer-observer.md). Run [check_transfer_comparison.py](../plans/2.5.0/harness/check_transfer_comparison.py) with the private control executable, `economic.json` and the three `TRANSFER_SEALED` values in recorded order. No database or control endpoint is required.

## After interruption · 29 December 2026

Run [check_archive_recheck.py](../plans/2.5.0/harness/check_archive_recheck.py) with a private control binary, original archive directory, separately retained copy digest and absent scratch directory. [Measured inputs](../plans/2.5.0/evidence/engine/closed-copy.md) include the preserved source digest.

## Covered balances · 29 December 2026

Run [check_fx_performance.py](../plans/2.5.0/harness/check_fx_performance.py) with the private Replay executable and an absent isolated work directory, in that order. The test includes the security sale and actual Python bridge.

## PAPER pointer tests · 29 December 2026

Use the [three isolated PostgreSQL cases](../plans/2.5.0/evidence/engine/pointer.md) for the optional publisher. Preserve the differing pointer and both slot paths as evidence after refusal.

## Original historical inputs · 29 December 2026

Use [check_closed_archive.py](../plans/2.5.0/harness/check_closed_archive.py) with the rebuilt control executable, `plans/2.5.0/work/closed-archive-01/source-fixture.json` and an empty private scratch directory, in that order. Run with the isolated test interpreter. The fixture uses the retained private peer hashes and Replay from the PAPER pressure comparison. Keep the original directory immutable. Check [the role and schema limits](docs/closed-copy.md) before interpreting results.

## Competing claims before settlement · 29 December 2026

Use the controlled Runtime library filters native_open_, cold_trigger_handoff, incomplete_denial_blocks, startup_collisions_preserve, binance::tests::rejection_tests:: and cold_failure_keeps_a_competing. [Scope](../plans/2.5.0/evidence/engine/competing-children.md). Distinguish a withheld candidate from a posted execution.

## Emergency STOP with a full PAPER queue · 29 December 2026

Use a fresh `run-NN` directory under `plans/2.5.0/work/report-pressure-01` as the isolated profile and TEMP. Copy the private Runtime test executable with `service::paper_recovery_cuts::run_owner` to that empty directory as `owner.exe`. Run `..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/pressure_shutdown.py` with the recorded private peer directory and dedicated temporary PostgreSQL tools. The harness verifies peer hashes, stages the matching Worker and requires the first drain and premature commit to fail. Expect 99 reports and two unique executions before the final commit. [Observed sequence](../plans/2.5.0/evidence/engine/origin-and-control.md).

## Pending decisions inside managed checkpoints · 29 December 2026

For the private Runtime library select worker_checkpoint, durable_worker_tests, catch_up_checkpoint_ and task03_worker_background_final_checkpoint. Verify sealed variants with fresh ACKs. Include the Core closed-copy test for record terminators. [Measured filters and results](../plans/2.5.0/evidence/engine/worker-suffix-integrity.md).

## Forward reconstruction on a private copy · 29 December 2026

Use the Core test `closed_copy_requires_the_sealed_producer_cut_and_original_bytes` and the [offline input contract](docs/closed-copy.md). Check a separately retained pre-loss digest. Compare the earlier verification and the digest of the recovered terminal comparison. Wrong framing, sequence or outside facts must produce no output. [Private results](../plans/2.5.0/evidence/engine/closed-copy.md).

## Local security returns and replay identity · 29 December 2026

From the checkout run `..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/check_security_performance.py plans/2.5.0/work/usdm-link-01 plans/2.5.0/work/security-sale-repeat` with an unused output directory and an isolated environment. The first argument must contain the tested private Replay under `bin`. The [two-book comparison](../plans/2.5.0/evidence/engine/platform.md) expects a sale pending at the first cut and two missing marks at delivery. Verify the desktop bridge and TypeScript separately.

## Consistent market availability · 29 December 2026

Run `..\testpy\Scripts\python.exe -X utf8 -B source/desktop/tests/verify_local_markets.py` from the checkout with a dedicated temporary directory. This uses a simulated Replay response. Keep the [real SDK queries](../plans/2.5.0/evidence/engine/platform.md) separate.

## Closed-copy verification · 29 December 2026

Use the Runtime and Core library filters `closed_copy_requires`, `shutdown_boundary_replays` and `shutdown_both_exits` with the private features below. Compile the control binary alongside them. Preserve distinct evidence for [the offline command](docs/closed-copy.md) and [the simulated boundary](../plans/2.5.0/evidence/engine/closed-copy.md).

## Worker input recovery · 29 December 2026

For [Worker input integrity](../plans/2.5.0/evidence/engine/worker-suffix-integrity.md), use the private Runtime library features below with filters `task02_service_suffix_`, `task02_service_replacement_keeps_unflushed`, `paper_pending_`, `stopped_suffix_observation`, `task03_abnormal_crash_or_missing_suffix`, `task03_cross_service_clean_restore` and `round9_final_adoption_verified_file`. Use disposable test roots. Keep conflicting originals intact.

## Competing native child orders · 29 December 2026

For the [identity comparison](../plans/2.5.0/evidence/engine/competing-children.md), use the Runtime library feature set below with filters `list_child_identity_conflicts`, `cold_failure_keeps_a_competing_claim`, `cold_trigger_handoff`, `startup_collisions_`, `mixed_signed_gets_keep` and `b1_reverse_key_`. The scripted peers are local. Require an independent symbol with a repeated numeric ID to settle and both competing claimants to stay quarantined.

## Spot ownership and interrupted control · 29 December 2026

For [contract history and partial control](../plans/2.5.0/evidence/engine/origin-and-control.md), select `x01_replacement_history_keeps_late_fills` and `position_transfer_neutralizes_each_owner` together in the private Runtime library suite with `interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures,paper-fee-fixtures,controlled-usdm-history`. Reuse the settlement checker below with the pinned window export. The new rows in the client test are constructed. For the synthetic STOP scenario use the pinned USD-M comparison programs, dedicated PostgreSQL tools and a fresh PowerShell profile directory under the private checkout.

```powershell
$dir = (New-Item -ItemType Directory -Path "plans/2.5.0/work/rv4-frame-$([guid]::NewGuid())").FullName
$env:APPDATA = $env:LOCALAPPDATA = $env:TEMP = $env:TMP = $env:USERPROFILE = $dir
$env:HOME = $env:MYRMEON_DATA_ROOT = $env:XDG_DATA_HOME = $dir
& ..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/interrupted_control.py
if ($LASTEXITCODE) { throw 'Interrupted control failed' }
```

Retain the approval refusal in the separate report pressure fixture. Do not treat publication pressure as a full report queue.

## Revoked desk return and interrupted OCO

Use the [Spot sibling and prediction cases](../plans/2.5.0/evidence/engine/sibling-exit.md), [Spot list cases](../plans/2.5.0/evidence/engine/oco-cancel-recovery.md#procedure) and [offline USD-M close](../plans/2.5.0/evidence/engine/usdm-child-cut.md#reproduction-and-limits). The connected checks use nine pinned controlled programs and dedicated loopback PostgreSQL clusters. Run from the checkout root with the retained local toolchains. Use a fresh PowerShell process.

```powershell
$ErrorActionPreference = 'Stop'
$work = (Resolve-Path 'plans/2.5.0/work').Path
$bins = "$work/g4-sibling-01/bin"
foreach ($case in 'desk','complete','gap','open','oto','otoco','child') {
    $dir = (New-Item -ItemType Directory -Path "$work/qualify-$([guid]::NewGuid().ToString('N'))").FullName
    $env:APPDATA = $env:LOCALAPPDATA = $env:TEMP = $env:TMP = $env:USERPROFILE = $dir
    $env:HOME = $env:MYRMEON_DATA_ROOT = $env:XDG_DATA_HOME = $dir
    if ($case -eq 'desk') {
        & ..\testpy\Scripts\python.exe -X utf8 -B source/tools/check_desk_funding.py $bins 'D:\myrmeon-pg-win\pgsql\bin' --scenario sibling-exit
    } elseif ($case -eq 'child') {
        & ..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/usdm_child_cut.py
    } else {
        $flags = @()
        if ($case -eq 'open') { $flags += '--open-first' }
        if ($case -in 'oto','otoco') { $flags += '--kind',$case.ToUpperInvariant() }
        if ($case -in 'gap','otoco') { $flags += '--trade-gap' }
        & ..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/rc5_oco.py @flags
    }
    if ($LASTEXITCODE) { throw "Controlled case failed for $case" }
}
```

Run the Core selection in a separate configured x64 MSVC shell from the checkout root.

```powershell
$work = (Resolve-Path 'plans/2.5.0/work').Path
$env:TEMP = $env:TMP = "$work/g4-sibling-01/tmp"
$env:CARGO_TARGET_DIR = $env:CARGO_BUILD_BUILD_DIR = "$work/perp-breach-01/target"
$env:CARGO_INCREMENTAL = '0'
$env:CARGO_NET_OFFLINE = 'true'
& cargo +1.100.1 test --manifest-path source/native/Cargo.toml --frozen -p myrmeon-core -p myrmeon-runtime --no-fail-fast --test capital_management -j 3 --features interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures,paper-fee-fixtures,controlled-usdm-history -- g4_ claim_transfer_basis shared_claim_fee recovered_cost_and_fees --test-threads=2 --nocapture
```

Require exactly one durable exit receipt through two stopped replacements. An absent OCO leg trade must keep the entire reservation. For OTOCO count the proven working execution and retain 40.8408 until the pending trade arrives. Attribute the USD-M child to its original algorithm only after both queries succeed. The claim return must wait for settlement. Do not use this controlled build as a release package.

## Registered strategy clients on the retained RC01 programs

The [two research profiles](../plans/2.5.0/evidence/engine/rc01-strategy-clients.md) used the original and corrected panel separately. Check saved results and the corrected tree without a new submission using the command below. The evidence record also gives both fresh-run commands. The desktop bridge test does not open a window.

```powershell
& ..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/rc01_strategy_clients.py 01 --compare-fixed 02
```

## Recovery of partial cancellations and capital reservations

Use the same private Cargo environment as the cancellation tests below. This selection covers the [loopback and capital comparison](../plans/2.5.0/evidence/engine/cancel-remainder.md) with synthetic local endpoints. The capital integration test and the two library targets share a build. The controlled features are for tests only.

```powershell
& cargo +1.100.1 test --manifest-path source/native/Cargo.toml --frozen -p myrmeon-core -p myrmeon-runtime --no-fail-fast --lib --test capital_management -j 3 --features interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures,paper-fee-fixtures,controlled-usdm-history -- cancel_tests:: operator_sim::cancel_refusal_tests:: cancel_ownership_tests:: rc5_ g4_ managed_approval_cursor capital_management:: desk:: --test-threads=2 --nocapture
```

## Interrupted cancellation and ordinary PAPER cash

Run from the checkout root with a private Cargo target and temporary directory. The Runtime selection uses controlled test features. The guarded X01 case requires a disposable cluster and runs separately. See [RC5 results and scope](../plans/2.5.0/evidence/engine/native-cancel-tails.md) and [cash inputs](../plans/2.5.0/evidence/engine/ordinary-cash.md). The review command reads existing evidence. A fresh cash comparison requires the retained RC01 programs and creates two temporary loopback clusters in succession.

```powershell
& cargo +1.100.1 test --manifest-path source/native/Cargo.toml --frozen -p myrmeon-core --lib -j 3 -- --nocapture
& cargo +1.100.1 test --manifest-path source/native/Cargo.toml --frozen -p myrmeon-runtime --lib -j 3 --features interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures,paper-fee-fixtures,controlled-usdm-history -- operator_sim::cancel_refusal_tests:: rc5_ operator_cancel_ cancel_ownership_tests:: terminal_evidence:: w3_cancel_ --test-threads=2
& ..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/check_ordinary_cash.py a --review
& ..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/check_ordinary_cash.py ([guid]::NewGuid().ToString('N')) --pg-bin 'D:\myrmeon-pg-win\pgsql\bin'
```

## Concurrent orders against one wallet

From the checkout root with an isolated test target and temporary directory, run the [controlled resource comparison](../plans/2.5.0/evidence/engine/competing-orders.md). Use the existing offline toolchain. Each scenario owns its in-memory Core, Journal acknowledgements and recording transport.

~~~powershell
$features = 'interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures,paper-fee-fixtures,controlled-usdm-history'
cargo +1.100.1 test --manifest-path source/native/Cargo.toml --frozen -p myrmeon-runtime --lib -j 4 --features $features -- rc4_competing_ rc4_books_external_ rc4_external_maker_ --nocapture
~~~

Require six tests including the two paired comparisons. For a gateway change use this larger selection in place of the six-test command. The first command includes that selection. The second uses the same build. The last command checks the default library configuration.

~~~powershell
cargo +1.100.1 test --manifest-path source/native/Cargo.toml --frozen -p myrmeon-runtime --lib -j 4 --features $features -- rc4_competing_ rc4_books_ rc4_external_maker_ restored_capital_risk_ replaced_capital_lease_ parallel_instruments_keep_ partial_error_fences_ diagnostic_not_sent_ t08_only_personal_ t08_ambiguous_personal_ t08_no_wait_personal_ t08_personal_first_byte_ v09_stop_cancel_ risk_change_and_recovery_ shared_paper_gateway:: rc4_isolation_new_btc_fill_ --nocapture
cargo +1.100.1 test --manifest-path source/native/Cargo.toml --frozen -p myrmeon-runtime --lib -j 4 --features $features -- rc4_isolation_only_c_writes_ rc4_isolation_proof_expires_ rc4_isolation_journal_conflict_before_ rc4_isolation_conflicting_fee_before_first_
cargo +1.100.1 check --frozen --manifest-path source/native/Cargo.toml -p myrmeon-runtime --lib -j 3
~~~

Check both positive first-byte counts and the identities of the refused attempts. Clearing an account restriction or observing a previously ambiguous attempt must leave the parked order refused. A fresh order under the same valid lease must still reach the peer once. Preserve the three earlier external Spot cases and the unrelated prediction sale as controls. This procedure does not start a desktop or use an external account.

If the queue grant changes, also run [the isolated writer and drain tests](../plans/2.5.0/evidence/engine/competing-orders.md#writer-shutdown) with the same features. Restrict the ignored test selection to the synthetic writer. Check ordered starts and handoffs, zero in-flight work, STOP before the first byte, the final callback and the last worker exit.

~~~powershell
$env:MYRMEON_SOAK_SECONDS = '0'
cargo +1.100.1 test --manifest-path source/native/Cargo.toml --frozen -p myrmeon-runtime --lib -j 4 --features $features -- 'gateway::capital_gateway_tests::shutdown_waits_' 'gateway::capital_gateway_tests::execution_writer_soak' --include-ignored --test-threads 1 --nocapture
~~~

## Running Service and two Spot contract generations

Use [the joined driver](../plans/2.5.0/harness/x01_joined_window.py) only in the original isolated development checkout. The first interpreter starts a disposable loopback PostgreSQL cluster and supervises a synthetic TLS peer. The driver delegates the WebView2 visit to the existing private Python 3.12 environment. Close other Myrmeon windows before the test. The desktop host and its embedded bundle are pinned in [the window driver](../plans/2.5.0/harness/x01_ledger_window.py).

~~~powershell
$features = 'interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures,paper-fee-fixtures,controlled-usdm-history'
cargo +1.100.1 test --manifest-path source/native/Cargo.toml --frozen -p myrmeon-runtime --lib -j 4 --features $features cancel_ownership_tests -- --skip x01_pg_replacement_history
& ..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/x01_joined_window.py
~~~

The first command exercises in-memory owner checks. Use a private Cargo target. The second uses the preserved nine binaries under plans/2.5.0/work/x01-joined-02/bin and verifies their hashes before launch. To test a later revision, build myrmeon-runtime with the same features and --bins, stage its nine executables and binaries.sha256 in a fresh directory and update BUILD in the driver. Keep earlier evidence.

Require one purchase, contract expiry with inventory intact, one successor sale and a stopped send gate before inspection. Match each selected order to its own fill, net movement, surviving inventory and all decision IDs across pages at the stopped Journal head. The initial account list, activity index and registration receipts are fixtures. The selected STATUS and history responses must come from the native binaries. No external venue or real account is allowed.

## Prediction redemption recovery after STOP

From the checkout root use a private Cargo target. The Core selection covers reservation and resolution. The native adapter selection covers observed CTF receipts with wallet-paid and sponsored gas. For the process comparison set $bins to a private directory with the current controlled Trading Service, Journal, Reader and Control CLI. Set $evidence to a new directory name. Point TEMP and TMP at a private work directory.

~~~powershell
$manifest = 'source/native/Cargo.toml'
$features = 'interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures,paper-fee-fixtures,controlled-usdm-history'
cargo +1.100.1 test --manifest-path $manifest --frozen -p myrmeon-core --test prediction_lifecycle --test prediction_resolution --test prediction_redemption -j 4 --features interval,client-range-fixtures,paper-fee-fixtures
cargo +1.100.1 test --manifest-path $manifest --frozen -p myrmeon-runtime --lib -j 4 --features $features ctf_resolution_tests
& ..\testpy\Scripts\python.exe -X utf8 -B source/native/myrmeon-runtime/tests/binance_fixture/verify_redemption.py --bin $bins --pg-bin D:\myrmeon-pg-win\pgsql\bin --output $evidence
~~~

Use the observation-only path selected by the PostgreSQL binary directory. Require no broadcasts, one durable fact per case, a stopped owner and refusal without the external account statement. Only the successful burn should reconcile with the supplied statement. The reverted fee remains unresolved. See the [T3 evidence](../plans/2.5.0/evidence/engine/redemption-recovery.md).

## PAPER perpetual breach recovery

From the checkout root, use a private Cargo target and frozen offline dependencies. Run the [domain checks](native/myrmeon-core/tests/perp_domain.rs) and the [process fixture](tools/verify_paper_perp_maintenance.py). Set $bins to the controlled directory with Trading Service, Strategy Worker, SimVenue and Journal. Create a fresh loopback cluster with the database helper in [check_supervised_execution.py](tools/check_supervised_execution.py). Within its context, use its test.json as $pgConfig and create an empty missing_head database on that cluster. Use a new $out and put the private PostgreSQL bin directory first on PATH.

~~~powershell
cargo +1.100.1 test --manifest-path source/native/Cargo.toml --frozen -p myrmeon-core --test perp_domain -j 4 --features interval,client-range-fixtures,paper-fee-fixtures
$runner = 'source/tools/verify_paper_perp_maintenance.py'
& ..\testpy\Scripts\python.exe -X utf8 -B $runner --bins $bins --pg-config $pgConfig --output $out
& ..\testpy\Scripts\python.exe -X utf8 -B $runner --bins $bins --pg-config $pgConfig --output "$out/crash" --case disconnect-and-crash --empty-recovery-db missing_head
~~~

Require [one retained breach](../plans/2.5.0/evidence/engine/perp-breach.md) across restart and a blocked changed-policy restore in every case. Verify the crash correction, both stop flags and refusal of the empty recovery source. Close the private cluster after the checks.

## Post-RC01 desktop and controlled writer checks

For the [embedded contract summary](../plans/2.5.0/evidence/engine/contract-spot-history.md#embedded-window-and-history-freshness), run `plans/2.5.0/work/verify312/Scripts/python.exe -X utf8 -B plans/2.5.0/harness/x01_cursor_window.py` in the original checkout. Expect a refresh warning with the order still visible, then four verified summaries after refresh. The second generation must show only its own fill. Reuse the same pinned private host below. The launcher checks its embedded script name. It no longer serves local frontend replacements.

The [running Service window](../plans/2.5.0/evidence/engine/contract-spot-history.md#running-service-and-journal) uses an isolated debug host and a local synthetic fill. From the checkout root run `..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/x01_service_window.py`. Require one stopped Service, three matching history pages and no subsequent order submission. Use the separate two-generation fixture for replacement contracts.

Use the [RC01 client procedure](../plans/2.5.0/evidence/engine/rc01-clients.md#reproduction) with the preserved consumer. The original window mode reports an inventory failure after the UI checks. The separate library mode verifies the corrected child environment. Keep executable trees and account state isolated.

The [recovered writer](../plans/2.5.0/evidence/engine/recovered-funding.md) and [contract history](../plans/2.5.0/evidence/engine/contract-spot-history.md) shared a controlled Runtime test owner. Reuse the retained images from the checkout root. Check the Worker and owner against the recorded pins before starting the local funding driver. Run each experiment only when its inputs or required observations change.

```powershell
$py = '..\testpy\Scripts\python.exe'
$work = (Resolve-Path 'plans/2.5.0/work').Path
$pin = '7583e79ae103ae1b97933466afac04cb707a18be65499f2bf2ee5364b044cdc5'
$owner = "$work/rv1-claim/shared-01/test-owner.exe"
$worker = "$work/rv1-claim/controlled/myrmeon-strategy-worker.exe"
if ((Get-FileHash -LiteralPath $owner).Hash -ne $pin) { throw 'Unexpected owner' }
if ((Get-FileHash -LiteralPath $worker).Hash -ne 'beb29ca3f1d09ebb583861313dd1415981a08dcfcb4d39b453e8d7cf3c1dd140') { throw 'Unexpected Worker' }
& $py -X utf8 -B "$work/rv1-funding/check.py" $owner revoke opening late-manual
if ($LASTEXITCODE) { throw 'Spot first-write comparison failed' }
$base = "$work/r4-spot-economics-01"
$out = "$base/pg-$([guid]::NewGuid().ToString('N'))"
$control = '37227708b7c8eb8d49cbe6bcc27a5e57101f49d23904940e0d7ee18c4016b941'
& $py -X utf8 -B plans/2.5.0/harness/x01_ledger.py --owner "$base/test-owner.exe" --owner-pin $pin --control-pin $control --pg-bin 'D:\myrmeon-pg-win\pgsql\bin' --window --evidence $out
if ($LASTEXITCODE) { throw 'Contract window failed' }
$digest = (Get-FileHash -LiteralPath "$out/ledger.json").Hash.ToLowerInvariant()
node source/desktop/tests/check_contract_economics.mjs "$out/ledger.json" $digest --require-settlement
if ($LASTEXITCODE) { throw 'Contract totals failed' }
```

The X01 profile reads temporary PostgreSQL with the Journal writer stopped. The selected STATUS and registration are synthetic. The debug window uses the existing Python 3.12 Playwright environment. The funding driver and retained executables are local test evidence outside the source archive.

## Windows PAPER wallet contention

Use matching controlled Service and Worker images. Build into a fresh directory. The [driver](../plans/2.5.0/harness/check_pool_writers.py) requires the earlier pinned Replay oracle and a new output directory. The [recorded comparison](../plans/2.5.0/evidence/engine/pool-writers.md) used the same pair for both launches.

```powershell
$batch = New-Item -ItemType Directory -Path ("plans/2.5.0/work/pool-" + [guid]::NewGuid().ToString('N'))
$env:CARGO_TARGET_DIR = Join-Path $batch.FullName 'target'
$env:CARGO_INCREMENTAL = '0'
cargo +1.100.1 build --manifest-path source/native/Cargo.toml --frozen -p myrmeon-runtime --bin myrmeon-trading-service --bin myrmeon-strategy-worker -j 3 --features interval,capital-controlled-fixtures,client-range-fixtures,local-covered-journal
if ($LASTEXITCODE) { throw 'Controlled Service build failed' }
& ..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/check_pool_writers.py "$batch/target/debug/myrmeon-trading-service.exe" "$batch/race"
if ($LASTEXITCODE) { throw 'PAPER ownership comparison failed' }
```

Require one winner, three refusals for the competing wallet, two final portfolios of 404.915 USD and zero fills on the altered funding case.

### Registered PAPER wallets

For [the cold reopen comparison](../plans/2.5.0/evidence/engine/registered-pools.md#cold-reopen-comparison), append `--reopen-only` to the SQL command below to omit the separate append and ACK interruptions. Both drivers must refuse a mismatched intermediate wallet row and a broken predecessor before resuming the valid paused history. The checked files are disposable test inputs. Preserve both original histories in any actual investigation.

Use the preceding controlled build on Windows. The [file comparison](../plans/2.5.0/harness/check_registered_pools.py) provisions an isolated registry with declared aliases. The [SQL comparison](../plans/2.5.0/harness/check_registered_journal.py) also requires the retained [private listener](../plans/2.5.0/evidence/engine/covered-journal.md) and dedicated PostgreSQL tools. Both require a new destination, enabled Python assertions and the retained inline Replay oracle. Never point either at an existing installation.

```powershell
$service = "$batch/target/debug/myrmeon-trading-service.exe"
& ..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/check_registered_pools.py $service "$batch/registered"
if ($LASTEXITCODE) { throw 'Registered PAPER ownership failed' }
& ..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/check_registered_journal.py $service "$batch/registered-sql" 'D:\myrmeon-pg-win\pgsql\bin'
if ($LASTEXITCODE) { throw 'Registered PAPER Journal failed' }
```

Compare all 14 events, the independent wallet, stale and missing lane refusals, and the pre-purchase change of registration. Require 17 published positions on the completed SQL path. At the interrupted seventh event require a frozen owner, six or seven SQL events according to the cut, and no continuation from the previous pause. See [evidence and limits](../plans/2.5.0/evidence/engine/registered-pools.md).

### Registered replacement before and after delivery

The [registered delivery driver](../plans/2.5.0/harness/check_registered_delivery.py) verifies the measured controlled images and requires the retained 11-event reference. Use the previously built registered-pools-03 pair, private listener and local PostgreSQL tools. Supply a new run name under the private registered-delivery-01 work directory.

~~~powershell
& ..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/check_registered_delivery.py ([guid]::NewGuid().ToString('N')) --pg-bin 'D:\myrmeon-pg-win\pgsql\bin'
if ($LASTEXITCODE) { throw 'Registered delivery failed' }
~~~

Require [the recorded sequence](../plans/2.5.0/evidence/engine/registered-delivery.md) with three distinct clusters, 18 wallet publications, five refused histories, two rejected installation attempts, two stale approval failures and matching AAPL, SPY, USD and EUR balances.

## Registered portfolios

Use a private copy of the four [controlled binaries](../plans/2.5.0/evidence/engine/registered-portfolio.md) in the checkout and the dedicated PostgreSQL tools. Both drivers require enabled Python assertions. The second creates and removes disposable clusters. Compare the program digest with the reviewed fixture before opening a new owner.

```powershell
$py = '..\testpy\Scripts\python.exe'
$base = (Resolve-Path plans/2.5.0/work/r4-registered-portfolio).Path
$dst = Join-Path $base 'controlled-03'
$out = Join-Path $base ([guid]::NewGuid().ToString('N'))
& $py -X utf8 -B plans/2.5.0/harness/check_dataset_portfolio.py "$dst/myrmeon-replay.exe" --evidence $out
if ($LASTEXITCODE) { throw 'portfolio comparison' }
$program = Join-Path $out 'reopen-PAPER-program.json'
$pin = '9e478a9ea81fd34706b10b5b05b35f364e0c603037d8ef292ed812f7c99597ff'
if ((Get-FileHash $program).Hash -ne $pin) { throw 'review program' }
& $py -X utf8 -B plans/2.5.0/harness/check_dataset_portfolio_resume.py --bin-dir $dst --pg-bin 'D:\myrmeon-pg-win\pgsql\bin' --program $program --sha256 $pin
if ($LASTEXITCODE) { throw 'portfolio recovery' }
```

Expect two fills, two postings and 251.902 USD. Check the earlier [paused-only probe](../plans/2.5.0/harness/check_dataset_portfolio_journal.py) separately when changing receipt persistence.

Use the [independent cash procedure](../plans/2.5.0/evidence/engine/unseen-cash.md) against the same Replay copy. Preserve the initial off-step refusal separately from the valid 520 allocation.

## Frozen dataset delivery

Use a dedicated target in the private checkout. The two drivers create their own synthetic archives. Both evidence paths must be new. Use a fresh PowerShell session for the build settings.

```powershell
$py = '..\testpy\Scripts\python.exe'
$work = (Resolve-Path plans/2.5.0/work).Path
$out = (New-Item -ItemType Directory -Path (Join-Path $work ([guid]::NewGuid().ToString('N')))).FullName
$env:TEMP = $env:TMP = $out
$env:CARGO_TARGET_DIR = $env:CARGO_BUILD_BUILD_DIR = Join-Path $out 'target'
$env:CARGO_PROFILE_DEV_DEBUG = '0'
$env:CARGO_INCREMENTAL = '0'
cargo +1.100.1 build --manifest-path source/native/Cargo.toml --locked --offline -j 3 -p myrmeon-runtime --no-default-features --bin myrmeon-replay
if ($LASTEXITCODE) { throw 'Replay build' }
$exe = Join-Path $env:CARGO_TARGET_DIR 'debug/myrmeon-replay.exe'
foreach ($name in 'dataset_delivery','dataset_fx') {
    & $py -X utf8 -B "plans/2.5.0/harness/check_$name.py" $exe --evidence "$out/$name"
    if ($LASTEXITCODE) { throw $name }
}
```

Check [eight due and retry pairs](../plans/2.5.0/evidence/engine/dataset-delivery.md). Expect a deliberate client exit 86 after native completion, two fresh reconciliations and the same ledger after direct delivery. The CLI accepts `--settle-local-market SHA256 SCOPE EXPECTED ID MODE PRIOR_SHA256 [CLOCK_NS ...] AT_NS` and the unchanged catalog on stdin. Use the SDK for registered data to include archive and revision checks.

## Registered snapshot strategies

From the checkout root use the existing private Replay executable and a new temporary directory. The [strategy fixture](../plans/2.5.0/harness/check_dataset_strategy.py) creates four synthetic JSON Lines sources. The other checks cover Agent discovery and the existing static catalog.

```powershell
$py = '..\testpy\Scripts\python.exe'
$work = (Resolve-Path plans/2.5.0/work).Path
$exe = Join-Path $work 'r4-usdm-history/controlled-02/myrmeon-replay.exe'
$env:TMP = $env:TEMP = (New-Item -ItemType Directory -Path (Join-Path $work ([guid]::NewGuid().ToString('N')))).FullName
foreach ($name in 'dataset_strategy','market_tables','market_sources') {
    & $py -X utf8 -B "plans/2.5.0/harness/check_$name.py" $exe
    if ($LASTEXITCODE) { throw $name }
}
```

Expect three visible snapshots per source, identical selected economics across modes and a refused result when the registration is hidden before return. Check the [amounts and limits](../plans/2.5.0/evidence/engine/dataset-strategy.md).

## Manual order shutdown and replacement

For the [controlled comparisons](../plans/2.5.0/evidence/engine/multiple-handoff.md), run from the private checkout in a new PowerShell process. Require the dual fixture features and retained controlled binaries. Allow one isolated temporary profile and local PostgreSQL cluster per case.

```powershell
$ErrorActionPreference = 'Stop'
$work = (Resolve-Path 'plans/2.5.0/work').Path
foreach ($case in 'orders','loss','maintenance','emergency') {
    $dir = (New-Item -ItemType Directory -Path "$work/rv3-$([guid]::NewGuid().ToString('N'))").FullName
    $env:APPDATA = $env:LOCALAPPDATA = $env:TEMP = $env:TMP = $env:USERPROFILE = $dir
    $env:HOME = $env:MYRMEON_DATA_ROOT = $env:XDG_DATA_HOME = $dir
    if ($case -eq 'orders') {
        & ..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/drain.py --bin-dir "$work/usdm-link-01/bin" --writers 16 --resting-count 8 --close-ack-cut retry gtc
    } else {
        & ..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/waiting_stop.py $case
    }
    if ($LASTEXITCODE) { throw "Manual case failed for $case" }
}
```

The close marker must contain all original clients. The Supervisor must wait for reports and durable acknowledgment. Require eight unique fills across two cold starts, with no repeat writes. A reconnected control client can withdraw a waiting request. A restarted owner must require new review of inherited waits.

## Controlled USD-M child history

Run in a new local PowerShell process from the checkout root. Use the [retained controlled build](../plans/2.5.0/evidence/engine/usdm-linked-history.md). The Service requires the private controlled-usdm-history feature. The original no-history test above selects its own earlier programs. The following test verifies the new nine-program manifest and uses a new isolated loopback PostgreSQL cluster. The version 1 order-loss case also requires the existing manifest validator in the examples subdirectory.

```powershell
$ErrorActionPreference = 'Stop'
$work = (Resolve-Path 'plans/2.5.0/work').Path
$bin = "$work/usdm-link-01/bin"
$py = '..\testpy\Scripts\python.exe'
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
foreach ($case in 'child','loss') {
    $dir = (New-Item -ItemType Directory -Path "$work/usdm-$([guid]::NewGuid().ToString('N'))").FullName
    $env:APPDATA = $env:LOCALAPPDATA = $env:TEMP = $env:TMP = $env:USERPROFILE = $dir
    $env:HOME = $env:MYRMEON_DATA_ROOT = $env:XDG_DATA_HOME = $dir
    if ($case -eq 'child') {
        & $py -X utf8 -B plans/2.5.0/harness/usdm_child_cut.py --history
    } else {
        & $py -X utf8 -B source/tools/check_owner_perp_funding.py $bin $pg --order-loss --reverse-history --evidence "$dir/loss"
    }
    if ($LASTEXITCODE) { throw "USD-M comparison failed for $case" }
}
```

The order correction must precede full reconciliation. Require exactly two booked fills on later passes. Reject an omitted child, a changed parent link, a changed child fee and a wallet error independently. Inspect durable status after the correction reaches the Journal. Keep all replacements stopped.

Run the two history tests in a configured x64 MSVC PowerShell shell with the private offline target.

```powershell
$work = (Resolve-Path 'plans/2.5.0/work').Path
$env:CARGO_TARGET_DIR = $env:CARGO_BUILD_BUILD_DIR = "$work/perp-breach-01/target"
$env:CARGO_INCREMENTAL = '0'
$env:CARGO_NET_OFFLINE = 'true'
& cargo +1.100.1 test --manifest-path source/native/Cargo.toml --frozen -p myrmeon-runtime --lib -j 3 --features interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures,paper-fee-fixtures,controlled-usdm-history -- binance::recovery::usdm_history::tests:: --test-threads=2 --nocapture
```

## Two ordinary PAPER strategies on T4 and T8

Use the [two-Worker procedure](../plans/2.5.0/evidence/engine/ordinary-cash-pair.md#reproduction-and-limits) with the retained original optimized programs. Check the two opening prices, the sibling purchase, both recovery statements and the resumed sale. The active sibling must prevent pause. A missing Gateway approval must prevent resumption. Only the approved Worker may sell. Recheck the retained SQL and venue logs offline without reopening a database.

## Controlled USD-M history comparison

Use PowerShell 7, the post-RC01 [controlled binaries](../plans/2.5.0/evidence/engine/usdm-custody.md) and the existing loopback PostgreSQL tools. Each [harness](tools/check_owner_perp_funding.py) invocation owns a separate synthetic peer and temporary database. Only the fixture database gets the committed-head observer. Keep all outputs. Do not use external configuration or actual account material.

```powershell
$ErrorActionPreference = 'Stop'
$py = '..\testpy\Scripts\python.exe'
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$work = (Resolve-Path plans/2.5.0/work).Path
$bin = Join-Path $work 'rv1-usdm-custody/target/debug'
$out = New-Item -ItemType Directory -Path (Join-Path $work ("usdm-" + [guid]::NewGuid().ToString('N')))
& $py -X utf8 -B source/tools/check_owner_perp_funding.py $bin $pg --order-loss --reverse-history --evidence "$out/loss"
if ($LASTEXITCODE) { throw 'USD-M order loss' }
& $py -X utf8 -B source/tools/check_owner_perp_funding.py $bin $pg --exit --secondary --flat --reverse-history --evidence "$out/flat"
if ($LASTEXITCODE) { throw 'USD-M closed positions' }
```

The parent writes `execution-custody.json` before original writer loss. The two query arrays and index must agree even in the common omission and unbooked fee controls. Both controls must report `USD_M_HISTORY_UNVERIFIED` on the original pre-order prefix. Removing the parent pin or substituting another account must also block the intact copy. Preserve the separate [older comparison](../plans/2.5.0/evidence/engine/usdm-history.md) with its original scope.

Expect two and then one missing terminal identities at the two actual pre-order heads. Native ID assignments vary with execution order. The missing order, altered fee and reindexed fee must each block the complete local copy. Both books must retain funding through the two intact stopped restarts. The flat comparison must include four filled orders, zero final margin and two rejected stale cutoffs. Check `worker-exit.json` for the original unnegotiated EOF after durable scoped STOP, then four replacement reports without a Worker. A clean exit requires separate proof. Read public mark refusals separately from signed private requests. The original feature set and peer remain paired for the earlier procedure without `--reverse-history`.

## Recover a frozen PAPER history

Run in PowerShell 7 from the private checkout. Copy the [three measured test images](../plans/2.5.0/evidence/engine/frozen-custody.md) into a new directory. The [driver](../plans/2.5.0/harness/check_covered_custody.py) creates its own disposable loopback clusters. It captures full evidence before each source goes away and starts a separate copy of the Service with no Worker or management directory. The parent holds the original digest independently in memory.

```powershell
$ErrorActionPreference = 'Stop'
$py = '..\testpy\Scripts\python.exe'
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$work = (Resolve-Path plans/2.5.0/work).Path
$src = Join-Path $work 'r4-frozen-custody/controlled-03'
$dst = New-Item -ItemType Directory -Path (Join-Path $work ("custody-" + [guid]::NewGuid().ToString('N')))
foreach ($file in 'myrmeon-trading-service.exe','myrmeon-strategy-worker.exe','pg-owner.exe') {
    Copy-Item -LiteralPath (Join-Path $src $file) -Destination $dst.FullName
}
& $py -X utf8 -B plans/2.5.0/harness/check_covered_custody.py --bin-dir $dst.FullName --pg-bin $pg
if ($LASTEXITCODE) { throw 'Frozen custody check failed' }
```

Require matching reports at inputs 6, 8 and 13 with receipt cursors 5, 7 and 13. Confirm a retained previous review pair can coexist with the current pair. Refuse duplicate references, ambiguous requests, stale evidence and the altered fee. Check the three Journal tables after a cut at acknowledgement 3 and after complete rebuilds. Verify that stopped delivery keeps receipt 7, the next trading input fails and recovery creates no management directory.

## Managed local cash handoff

Use an isolated Windows PowerShell process in the private checkout. The [T4 and T8 evidence](../plans/2.5.0/evidence/engine/cash-handoff.md) identifies the retained binaries. Only use the supplied synthetic fixtures. Each invocation creates fresh UUID directories. Keep both owners and all prior lanes unchanged.

~~~powershell
$py = '..\testpy\Scripts\python.exe'
$base = (Resolve-Path 'plans/2.5.0/work/cash-handoff').Path
$probe = 'plans/2.5.0/harness/check_cash_handoff.py'
$env:TEMP = $env:TMP = $env:LOCALAPPDATA = $env:APPDATA = $env:MYRMEON_DATA_ROOT = (New-Item -ItemType Directory "$base/log-$([guid]::NewGuid())").FullName
& $py -X utf8 -B $probe "$base/owner.exe" cc1420d65d18198d95893804fc09ceb91abc7fffe3c75a6eaeb7de241d0262a5 t4 t8
if ($LASTEXITCODE) { throw 'Managed local cash comparison failed' }
& $py -X utf8 -B $probe --delayed "$base/late-build/owner.exe" cbd77d0740ee61acc6013f8d4503a070125eb4bc1ef263e6a0b1dd383bae87a6 t4 t8
if ($LASTEXITCODE) { throw 'Managed delayed charge comparison failed' }
~~~

Require the first hold, a single approved sale, a separate withdrawal with zero sends, three independent attribution refusals per listing and one delayed debit per late-fee case. Compare quantities and free balances independently of the moving bid. Each controlled owner is a Runtime library test. Its native Worker and local Gateway cannot establish full Service recovery.

## Joint delivery after two pauses

Use the same isolated PowerShell session settings and three copied test images as in [the paused replacement procedure](#replace-a-paused-paper-journal). Create a fresh destination for this comparison. Substitute the following command for the last driver call.

~~~powershell
& $py -X utf8 -B plans/2.5.0/harness/check_joint_delivery.py --bin-dir $dst.FullName --pg-bin $pg
if ($LASTEXITCODE) { throw 'Joint delivery failed' }
~~~

Require [these results](../plans/2.5.0/evidence/engine/joint-delivery.md), including four distinct clusters, eight rejected histories, stale deployment refusal, no premature spending or stale opening trade, and the five matched deliveries. Inspect only the new lane and sibling captures. Keep previous evidence unchanged.

## Replace a paused PAPER Journal

Run in PowerShell 7 from the original private checkout. Use only the [measured test images](../plans/2.5.0/evidence/engine/paused-transfer.md) and disposable loopback PostgreSQL. The driver uses an existing pinned reference image, creates new UUID lanes and discards each isolated cluster before the next. Never point it at a running account or database.

```powershell
$ErrorActionPreference = 'Stop'
$py = '..\testpy\Scripts\python.exe'
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$work = (Resolve-Path plans/2.5.0/work).Path
$src = Join-Path $work 'r4-paused-transfer/controlled-01'
$dst = New-Item -ItemType Directory -Path (Join-Path $work ("transfer-" + [guid]::NewGuid().ToString('N')))
foreach ($file in 'myrmeon-trading-service.exe','myrmeon-strategy-worker.exe','pg-owner.exe') {
    Copy-Item -LiteralPath (Join-Path $src $file) -Destination $dst.FullName
}
& $py -X utf8 -B plans/2.5.0/harness/check_covered_replacement.py --bin-dir $dst.FullName --pg-bin $pg
if ($LASTEXITCODE) { throw 'Paused replacement failed' }
```

Require two blocked partial targets including one with zero events, refusals of both pre-settlement review pairs, new Worker decisions at inputs 7 and 9 and six fills through input 13. Compare the stream, events and history rows on refusals. For the separate Backtest checks use Core integration targets `prediction_resolution`, `prediction_lifecycle`, `prediction_redemption` and Runtime target `replay_scheduled_execution` with filter `prediction_`.

## Post-freeze process and market comparisons

Review the [T3 partial exit and redemption cases](../plans/2.5.0/evidence/engine/t3-continuity.md) with `..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/t3_continuity.py t3-continuity-01 --review`. Expect 16 scenarios and 92 retained files. Check that the late report keeps the shares reserved and credits no payout.

The [deferred Reader case](../plans/2.5.0/evidence/engine/reader-return.md) uses the earlier controlled binaries without the closed receipt feature. The [market matrix](../plans/2.5.0/evidence/engine/market-economics.md) uses RC01 Replay, saved packets and prior process evidence. Its PAPER cases run inside Replay. The [isolated receipt copy](../plans/2.5.0/evidence/engine/stopped-copy.md) uses the pinned test owner below. Preserve the original evidence and use a new output directory for each run.

## Controlled prediction receipt custody

Use the dedicated post-RC01 private profile for the [closed comparison](../plans/2.5.0/evidence/engine/claim-custody.md). The older comparison below keeps its own profile. From the checkout root use a fresh target or the preserved images.

```powershell
$work = (Resolve-Path plans/2.5.0/work/rv1-claim).Path
$env:CARGO_TARGET_DIR = Join-Path $work ([guid]::NewGuid().ToString('N'))
$env:CARGO_INCREMENTAL = '0'
cargo +1.100.1 build --manifest-path source/native/Cargo.toml --frozen -p myrmeon-runtime --bins -j 3 --features interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures,paper-fee-fixtures,controlled-usdm-history,controlled-claim-custody,local-covered-journal
if ($LASTEXITCODE) { throw 'Controlled history build failed' }
$bin = Join-Path $env:CARGO_TARGET_DIR 'debug'
$out = Join-Path $work ("closed-" + [guid]::NewGuid().ToString('N'))
& ..\testpy\Scripts\python.exe -X utf8 -B source/tools/check_claim_order_loss.py $bin 'D:\myrmeon-pg-win\pgsql\bin' --closed-history --log-crosscheck --receipt-custody --evidence $out
if ($LASTEXITCODE) { throw 'Closed history comparison failed' }
```

Require nine stopped replacements. With both indexes empty and the original order missing, expect one external execution and two omission counters of one. A different receipt, missing parent input or wrong wallet must be unverified. Repeating the comparison must leave the existing difference event unchanged.

## Prediction event and trade list comparison

Use the local controlled snapshot from the development checkout and an unused directory per run. Only the loopback Polygon fixture exposes the new log operation. The three calls exercise closed orders, working orders and personal rechecks on the same nine executable files.

```powershell
$root = (Resolve-Path 'plans/2.5.0/work').Path
$build = Join-Path $root 'r4-chain-build-03'
$run = [guid]::NewGuid().ToString("N")
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$test = 'source/tools/check_claim_order_loss.py'
& ..\testpy\Scripts\python.exe -X utf8 -B $test "$build/bin" $pg --closed-history --log-crosscheck --evidence "$root/r4-chain-history/closed-$run"
if ($LASTEXITCODE) { throw 'Closed order comparison failed' }
& ..\testpy\Scripts\python.exe -X utf8 -B $test "$build/bin" $pg --wallet-inventory --evidence "$root/r4-chain-history/working-$run"
if ($LASTEXITCODE) { throw 'Working order comparison failed' }
& ..\testpy\Scripts\python.exe -X utf8 -B plans\2.5.0\harness\recovery_proof.py $build "$root/logs-$run" --log-crosscheck open terminal lost
if ($LASTEXITCODE) { throw 'Late recovery comparison failed' }
```

Check [the expected observations](../plans/2.5.0/evidence/engine/prediction-logs.md). The empty trade listing must still reveal a verified wallet execution when the log and receipt agree. An unavailable receipt or unstable log set must not produce a clean count. Keep both stops in force. Compare the order projection from the control response with the status file at the same writer and sequence.

## Controlled history of completed prediction orders

Run from the development checkout with the pinned controlled executables. Each invocation uses fresh disposable PostgreSQL data and a loopback peer. The first case requires an empty working list and compares the same final receipt across intact, missing and interrupted histories. The remaining checks repeat the working-order controls and require both observations during personal recovery.

```powershell
$root = (Resolve-Path 'plans/2.5.0/work').Path
$build = Join-Path $root 'r4-history-build-02'
$run = [guid]::NewGuid().ToString("N")
foreach ($mode in @('--closed-history','--wallet-inventory')) {
    $evidence = Join-Path $root ("r4-claim-history/check-" + $run + $mode)
    & ..\testpy\Scripts\python.exe -X utf8 -B source\tools\check_claim_order_loss.py "$build/bin" D:\myrmeon-pg-win\pgsql\bin $mode --evidence $evidence
    if ($LASTEXITCODE) { throw "Prediction recovery failed $mode" }
}
& ..\testpy\Scripts\python.exe -X utf8 -B plans\2.5.0\harness\recovery_proof.py $build "$root/history-$run" --wallet-history open terminal lost
if ($LASTEXITCODE) { throw 'Prediction history recheck failed' }
```

Compare with [the five closed-order cases](../plans/2.5.0/evidence/engine/prediction-history.md). The original wallet-only snapshot remains separate. A closed order with a missing Journal record must yield a single external fill even with duplicate transaction rows. The unavailable-history control must refuse recovery even when balances and the local receipt agree.

## Prediction wallet inventory

From the development checkout, use the isolated controlled build and the existing test interpreter. The output directory must be new. The first driver uses two temporary loopback clusters and synthetic peers. The second checks a pinned copy of the same nine executables and uses a fresh cluster for each acknowledgement case. The optional flag adds an unchanged-balance control and requires the new recovery fields. Omit the flag for the earlier partial-fill experiment.

```powershell
$root = (Resolve-Path 'plans/2.5.0/work').Path
$out = Join-Path $root ("r4-claim-inventory/check-" + [guid]::NewGuid().ToString("N"))
& ..\testpy\Scripts\python.exe -X utf8 -B source\tools\check_claim_order_loss.py "$root/r4-wallet-inventory/controlled-02" D:\myrmeon-pg-win\pgsql\bin --wallet-inventory --evidence $out
if ($LASTEXITCODE) { throw 'Controlled prediction wallet recovery failed' }
$proof = Join-Path $root ("wallet-proof-" + [guid]::NewGuid().ToString("N"))
& ..\testpy\Scripts\python.exe -X utf8 -B plans\2.5.0\harness\recovery_proof.py "$root/r4-wallet-pin02" $proof --wallet-inventory open terminal lost
if ($LASTEXITCODE) { throw 'Late GTC wallet proof failed' }
```

Check the [expected results](../plans/2.5.0/evidence/engine/prediction-wallet.md). The same zero-fill order must appear as external twice, match its original ID with the intact Journal, fail on missing, duplicate and cyclic pages, then match again on a clean replica. Every replacement must stay stopped with no placement, cancel or redemption broadcast.

## Stopped PAPER and contract economics

For the [first-write capacity comparison](../plans/2.5.0/evidence/engine/first-capacity.md#reproduction), use the pinned test owner and a separate temporary cluster per case. Combine `--first-capacity` with the approved built-in hold. Only exact capacity should produce a fill. Both refusals must release the same order and attempt without changing the venue tape.

The [outside BTC hold procedure](../plans/2.5.0/evidence/engine/external-hold.md#reproduction) needs a later test owner and the retained local peers. Use watch-exact, watch-short and watch-mismatch with the built-in Worker. Require one matched sale, two unsent attempts, an unchanged outside hold through STOP and no sale on either stopped replacement.

Use the [first-write authority procedure](../plans/2.5.0/evidence/engine/first-authority.md#reproduction) with its own pinned test binary. Choose one of `--first-authority lease` and `--first-authority gateway` instead of the capacity option. Both require an accepted sell following the initial hold, a transport refusal with the specific cause, reservation release and unchanged books. Check the actual Worker checkpoint separately from the economic commit. A failed gateway file review stops the Worker. Verify the exact saved hold, pending proposal or matching receipt according to the observed input cursor.

For a managed checkpoint after an exited Service use the separate [detached PAPER procedure](../plans/2.5.0/evidence/engine/detached-refusal.md#reproduction-and-exclusions) and the pinned library test executable there. The `--detached-owner-pin` case requires an intact captured suffix, a new temporary lane and two stopped restores. It excludes the isolated copy, torn-tail and running Worker replacement modes. Require both interrupted commits, refusal of both contenders, two idempotent retries and zero additional sends.

Use a new PowerShell session from the development checkout with the existing toolchains and synthetic peers only. The two Service snapshots are distinct. This test uses the [stopped observer](../plans/2.5.0/evidence/engine/stopped-observation.md) with the prior Worker and peer set. The last two checks use the frozen [contract pages](../plans/2.5.0/evidence/engine/contract-ledger.md) and an isolated debug window.

```powershell
$ErrorActionPreference = 'Stop'
$py = '..\testpy\Scripts\python.exe'
$work = (Resolve-Path 'plans/2.5.0/work').Path
$base = "$work/r4-receipt-consumption"
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$owner = "$work/r4-stopped-receipt/test-owner-02.exe"
$ownerPin = 'aa3e338c98218d6581d02e34a78d966d4075306dcbd6c23cea2869d0ca0634ae'
if ((Get-FileHash -LiteralPath $owner -Algorithm SHA256).Hash -ne $ownerPin) { throw 'Observer binary changed' }
$out = (New-Item -ItemType Directory "$work/stopped-$([guid]::NewGuid().ToString('N'))").FullName
$env:APPDATA = $env:LOCALAPPDATA = $env:XDG_DATA_HOME = $env:MYRMEON_DATA_ROOT = $env:TEMP = $env:TMP = $out
$peers = @('--bin-dir', "$base/controlled-02", '--pg-bin', $pg, '--test-owner', $owner, '--check-stopped')
& $py -X utf8 -B source/tools/paper_postsync.py @peers --stopped-copy-pin $ownerPin --evidence "$out/bound"
if ($LASTEXITCODE) { throw 'Stopped copy verification failed' }
& $py -X utf8 -B source/tools/paper_postsync.py @peers --replace-workers --evidence "$out/consumed"
if ($LASTEXITCODE) { throw 'Consumed input' }
& $py -X utf8 -B source/tools/paper_postsync.py @peers --torn-tail --evidence "$out/torn"
if ($LASTEXITCODE) { throw 'Damaged segment' }
& $py -X utf8 -B source/tools/paper_postsync.py @peers --evidence "$out/held"
if ($LASTEXITCODE) { throw 'Outstanding receipt' }
& $py -X utf8 -B source/tools/check_claim_order_loss.py "$base/controlled-02" $pg --evidence "$out/claims"
if ($LASTEXITCODE) { throw 'Partial order and unsettled fee' }
$pin = '48210584092408cb7791be3f4da56e8dbc75fcf49513360d0eb0e743c36ea0bc'
node source/desktop/tests/check_contract_economics.mjs "$base/ledger-02/ledger.json" $pin
if ($LASTEXITCODE) { throw 'Contract totals' }
& "$work/verify312/Scripts/python.exe" -X utf8 -B plans/2.5.0/harness/x01_ledger_window_economics.py
if ($LASTEXITCODE) { throw 'Contract window' }
```

Expect two stopped Services per PAPER case. The consumed case has no outstanding receipt. A missing byte hides the frame identity. An intact local refusal identifies the missing original. Expect no replacement orders, cancellations or redemption broadcasts in the claim tests. The window verifies fee totals and unresolved counts for both contracts.

## Contract history and recovery cuts

Use the frozen private binaries, existing desktop dependencies and dedicated test PostgreSQL tools. Run from the checkout root in a fresh PowerShell process with local `PLAYWRIGHT_CORE` and `CHROMIUM_PATH` as described below. The last step opens only the isolated debug window. It requires the retained export and host described in [contract history](../plans/2.5.0/evidence/engine/contract-ledger.md). Keep the frozen input separate from the fresh cluster, whose IDs and timestamps can vary.

```powershell
$ErrorActionPreference = 'Stop'
$py = '..\testpy\Scripts\python.exe'
$work = (Resolve-Path 'plans/2.5.0/work').Path
$base = "$work/r4-receipt-consumption"
$bin = "$base/controlled-02"
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$out = (New-Item -ItemType Directory "$work/receipt-$([guid]::NewGuid().ToString('N'))").FullName
$env:APPDATA = $env:LOCALAPPDATA = $env:XDG_DATA_HOME = $env:MYRMEON_DATA_ROOT = $env:TEMP = $env:TMP = $out
$owner = "$base/test-owner-02.exe"
$ownerPin = 'c2fe1b1b79e3d192bfd333fb91efe188844f542cb14687bd5f8e2f0dc3e349aa'
$controlPin = 'ef78ab7be2e3c7f724de0e8ebe42783ab45b0983475183712332fc4421201c42'
$capturePin = 'e3b431422791ce13fdb7e656c07183383c78398f706f233de3a6fff9359f321e'
$ledgerPin = '48210584092408cb7791be3f4da56e8dbc75fcf49513360d0eb0e743c36ea0bc'
& $py -X utf8 -B source/tools/paper_postsync_checkpoint.py --reviewer $owner --reviewer-pin $ownerPin --capture "$base/fresh-01" --capture-pin $capturePin --evidence "$out/check"
if ($LASTEXITCODE) { throw 'Pending checkpoint' }
$peers = @('--bin-dir', $bin, '--pg-bin', $pg, '--test-owner', $owner)
& $py -X utf8 -B source/tools/paper_postsync.py @peers --replace-workers --evidence "$out/handoff"
if ($LASTEXITCODE) { throw 'Two replacement Workers' }
& $py -X utf8 -B source/tools/paper_postsync.py @peers --evidence "$out/undelivered"
if ($LASTEXITCODE) { throw 'Undelivered control' }
& $py -X utf8 -B source/tools/check_owner_perp_funding.py $bin $pg --order-loss --evidence "$out/orders"
if ($LASTEXITCODE) { throw 'Missing orders' }
& $py -X utf8 -B source/tools/check_owner_perp_funding.py $bin $pg --history-loss --evidence "$out/funding"
if ($LASTEXITCODE) { throw 'Missing payments' }
& $py -X utf8 -B source/desktop/bridge/tests/test_contract_ledger.py -v
if ($LASTEXITCODE) { throw 'Original contract' }
& $py -X utf8 -B plans/2.5.0/harness/x01_ledger.py --owner $owner --owner-pin $ownerPin --control-pin $controlPin --pg-bin $pg --evidence "$out/journal"
if ($LASTEXITCODE) { throw 'Native history' }
node source/desktop/tests/check_pg_contract_ledger.mjs "$base/ledger-02/ledger.json" $ledgerPin
if ($LASTEXITCODE) { throw 'Frozen pages' }
& "$work/verify312/Scripts/python.exe" -X utf8 -B plans/2.5.0/harness/x01_ledger_window.py
if ($LASTEXITCODE) { throw 'Debug window' }
```

Check that the first replacement replays one refusal and the second replays zero. Both subsequent Services must remain stopped. The undelivered control must retain input 7. Expect [one consumed copy](../plans/2.5.0/evidence/engine/receipt-consumption.md), [six blocked starts](../plans/2.5.0/evidence/engine/perpetual-order-loss.md), four blocked funding histories, and two versions of strategy A. The earlier contract shows 701 and 702. The later one shows 703. Neither the test copy nor the desktop fixture can grant permission to submit orders.

## Account order attribution and stopped receipt checks

From the checkout root use existing local desktop dependencies, Playwright Core and its cached Chromium. When the module is outside the default search path, set `PLAYWRIGHT_CORE` to its absolute package directory and `CHROMIUM_PATH` to the matching local executable. The browser fixture handles all requests locally. The last command uses the separate Runtime test owner and immutable [capture](../plans/2.5.0/evidence/engine/missing-records.md). Run in a fresh PowerShell process.

```powershell
$ErrorActionPreference = 'Stop'
$py = '..\testpy\Scripts\python.exe'
$work = (Resolve-Path 'plans/2.5.0/work').Path
$out = (New-Item -ItemType Directory "$work/orders-$([guid]::NewGuid().ToString('N'))").FullName
$env:TEMP = $env:TMP = $env:MYRMEON_DATA_ROOT = $out
$env:ORDER_SCREEN = "$out/orders.png"
& $py -X utf8 -B source/desktop/bridge/tests/test_account_orders.py -v
if ($LASTEXITCODE) { throw 'Account bridge' }
node source/desktop/node_modules/typescript/bin/tsc -p source/desktop/tsconfig.json --noEmit --pretty false
if ($LASTEXITCODE) { throw 'TypeScript' }
& $py -X utf8 -B source/desktop/tests/check_account_orders.py
if ($LASTEXITCODE) { throw 'Order list' }
$review = "$work/r4-postsync-consume/test-owner-01.exe"
$reviewPin = '230DC3D99FE4170B06E5EDC46225F812EBDB103427719EC1A1511A5BA6486C63'
$capturePin = '3461711ec1516d33dab46f5e474d149efe520aa4b78096fb3449671b62660577'
& $py -X utf8 -B source/tools/paper_postsync_consume.py --reviewer $review --reviewer-pin $reviewPin --capture "$work/r4-postsync/retained-01" --capture-pin $capturePin --evidence "$out/check"
if ($LASTEXITCODE) { throw 'Receipt match' }
```

Expect the original contract version, separate manual and strategy labels, no mismatched cancel action, a cleared account selection on change, and one in-memory match plus five blocked copies. The test owner cannot authorize a Worker.

## Funding continuity, redemption gaps and delivery cuts

Run from the development checkout with the two existing [funding](../plans/2.5.0/evidence/engine/funding-history.md) and [recovery](../plans/2.5.0/evidence/engine/missing-records.md) snapshots. Use only disposable PostgreSQL and synthetic peers. Keep the test owner separate from the normal Service.

```powershell
$ErrorActionPreference = 'Stop'
$work = (Resolve-Path 'plans/2.5.0/work').Path
$py = '..\testpy\Scripts\python.exe'
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$bin = "$work/r4-funding-loss/controlled-02"
$prior = "$work/r4-pending-durable/controlled-02"
$owner = "$work/r4-postsync/test-owner-01.exe"
if ((Get-FileHash $owner).Hash -ne 'fc20afdcfdc42ba4209a70e3e0b7ededf05715cf563f7cd2817ea5e25812fe7a') { throw 'Wrong owner' }
$fixture = 'source/native/myrmeon-runtime/tests/binance_fixture'
$out = (New-Item -ItemType Directory "$work/coverage-$([guid]::NewGuid().ToString('N'))").FullName
$env:MYRMEON_TEST_PYTHON = (Resolve-Path $py).Path
$env:MYRMEON_DATA_ROOT = $env:APPDATA = $env:LOCALAPPDATA = $env:XDG_DATA_HOME = $env:TEMP = $env:TMP = $out
& $py -X utf8 -B source/tools/check_owner_perp_funding.py $bin $pg --history-loss --evidence "$out/open"
if ($LASTEXITCODE) { throw 'Funding continuity' }
& $py -X utf8 -B source/tools/check_owner_perp_funding.py $bin $pg --exit --secondary --flat --evidence "$out/flat"
if ($LASTEXITCODE) { throw 'Closing control' }
& $py -X utf8 -B "$fixture/verify_redemption_missing.py" --bin $prior --pg-bin $pg --output "$out/claims"
if ($LASTEXITCODE) { throw 'Claim gaps' }
& $py -X utf8 -B "$fixture/verify_redemption.py" --bin $prior --pg-bin $pg --output "$out/observations"
if ($LASTEXITCODE) { throw 'Claim observations' }
& $py -X utf8 -B source/tools/paper_postsync.py --bin-dir $prior --pg-bin $pg --test-owner $owner --evidence "$out/post"
if ($LASTEXITCODE) { throw 'Pending response' }
```

Check for four blocked funding histories plus one stale cutoff, both stale cutoffs in the flat control, twelve stopped claim replacements, and Worker input 7 with refusal 8 persisted. Local price changes can change collateral and the realized amounts. Compare each run with its own fills.

## Pending refusal durability

Use the [controlled snapshot](../plans/2.5.0/evidence/engine/durable-pending-refusals.md) and the retained incomplete comparison. These checks require loopback peers and disposable PostgreSQL. Each run needs a new destination. The pinned owner is a Runtime test executable.

```powershell
$ErrorActionPreference = 'Stop'
$work = (Resolve-Path 'plans/2.5.0/work').Path
$logs = "$work/r4-pending-durable"
$bin = "$logs/controlled-02"
$py = '..\testpy\Scripts\python.exe'
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$owner = "$logs/test-owner-03.exe"
$pin = 'C33E5BF66DC0B21374DF3E2B96E7AD152584DA39952A2DB485626D8A4F9C7B9B'
if ((Get-FileHash $owner).Hash -ne $pin) { throw 'Wrong owner' }
$env:MYRMEON_TEST_PYTHON = (Resolve-Path $py).Path
$env:CARGO_TARGET_DIR = (Resolve-Path "$work/r4-local").Path
$env:CARGO_BUILD_BUILD_DIR = $env:CARGO_TARGET_DIR
$manifest = 'source/native/Cargo.toml'
$features = 'interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures,paper-fee-fixtures'
$private = (New-Item -ItemType Directory -Path "$work/refusals-$([guid]::NewGuid())").FullName
$env:MYRMEON_DATA_ROOT = $env:APPDATA = $env:LOCALAPPDATA = $env:XDG_DATA_HOME = $env:TEMP = $env:TMP = $private
cargo +1.100.1 test --manifest-path $manifest --locked --offline -p myrmeon-runtime -j 3 --lib --features $features -- durable_worker_tests paper_ round9_worker_history_tests session_writer_
if ($LASTEXITCODE) { throw 'Worker regression failed' }
$peers = @('--bin-dir',$bin,'--pg-bin',$pg,'--test-owner',$owner)
& $py -X utf8 -B source/tools/paper_pending_replacement.py @peers --durable-refusals --evidence "$private/retained"
if ($LASTEXITCODE) { throw 'Capture failed' }
& $py -X utf8 -B source/tools/paper_pending_replacement.py review --durable-refusals --reviewer $owner --reviewer-pin $pin --complete "$logs/retained-02" --complete-pin feaf57a6069cb118119fd445fca613869a60666feb318183a5611cd2e8d3bcae --gap "$work/r4-pending-replacement/retained-gap-01" --gap-pin 5a0cf18515e1aa26133840a0b648ff7e29b5dd7dbf53186da51c3ebd8838b8cf --evidence "$private/review"
if ($LASTEXITCODE) { throw 'Retained comparison failed' }
foreach ($case in 'announced','resealed','matching') {
    & $py -X utf8 -B source/tools/paper_pending_proof.py @peers --case $case
    if ($LASTEXITCODE) { throw "Failed checkpoint comparison $case" }
}
```

The review above uses the saved pinned samples. For an independent new capture, preserve the parent digest separately and supply it with the new path. Require durable input 48, accepted cursor 28 and zero buffered frames. The older gap must fail. Only the separate matching control can sell once after the matching publication and required approvals.

## Perpetual mode comparison

Use the local [process evidence](../plans/2.5.0/evidence/engine/perpetual-mode-comparison.md). The private binaries and pinned reviewer below belong to this snapshot. Use fresh directories for each process run. The last command reopens two saved captures in a separate read-only test process.

```powershell
$ErrorActionPreference = 'Stop'
$work = (Resolve-Path 'plans/2.5.0/work').Path
$logs = "$work/r4-flat-perp"
$bin = "$logs/controlled-01"
$py = '..\testpy\Scripts\python.exe'
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$env:MYRMEON_TEST_PYTHON = (Resolve-Path $py).Path
$env:CARGO_TARGET_DIR = (Resolve-Path "$work/r4-local").Path
$env:CARGO_BUILD_BUILD_DIR = $env:CARGO_TARGET_DIR
$manifest = 'source/native/Cargo.toml'
$features = 'interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures,paper-fee-fixtures'
$private = (New-Item -ItemType Directory -Path "$work/margin-$([guid]::NewGuid())").FullName
$env:MYRMEON_DATA_ROOT = $env:APPDATA = $env:LOCALAPPDATA = $env:XDG_DATA_HOME = $env:TEMP = $env:TMP = $private
cargo +1.100.1 test --manifest-path $manifest --locked --offline -p myrmeon-runtime -j 3 --test replay_scheduled_execution --features $features
if ($LASTEXITCODE) { throw 'Scheduled execution failed' }
& $py -X utf8 -B source/tools/check_perp_mode_comparison.py $bin $pg "$private/modes"
if ($LASTEXITCODE) { throw 'Mode comparison failed' }
& $py -X utf8 -B source/tools/check_owner_perp_funding.py $bin $pg --exit --secondary --flat --evidence "$private/flat"
if ($LASTEXITCODE) { throw 'Full exit failed' }
& $py -X utf8 -B source/tools/check_owner_perp_funding.py $bin $pg --exit --secondary --refuse-btc --evidence "$private/refused"
if ($LASTEXITCODE) { throw 'Rejection control failed' }
$r = "$work/r4-pending-replacement"
& $py -X utf8 -B source/tools/paper_pending_replacement.py review --reviewer "$logs/test-paper-01.exe" --reviewer-pin AEA5BCF962DA06D40FD4A26B6982E8B9495301843AA781E498F517A359B115D5 --complete "$r/retained-complete-01" --complete-pin 7c21d633c1d8ee6686ade287431cae18afcc9490df5e98e9c887119fd9bf71e5 --gap "$r/retained-gap-01" --gap-pin 5a0cf18515e1aa26133840a0b648ff7e29b5dd7dbf53186da51c3ebd8838b8cf --evidence "$private/review"
if ($LASTEXITCODE) { throw 'Pinned suffix review failed' }
```

Require 507.57198 USDT in both mode results. For the full exit require a net funding credit of 0.5, two stopped reconciliations and fresh funding coverage after the last sale. For the refusal control require two distinct zero-fill rejection reports and 20.2 USDT still posted. A complete retained suffix should pass twice. The gap at 48 must remain blocked. Use the next procedure for the two open-position controls with the matching binary directory.

## Controlled funding and redemption

Use only the local [funding and redemption fixtures](../plans/2.5.0/evidence/engine/service-funding-and-redemption.md) with the specified private build. The two Python checks create their own loopback PostgreSQL clusters. A new output directory is required. The observed redemption mode supplies the hash of a synthetic transaction and has no transaction sender.

```powershell
$ErrorActionPreference = 'Stop'
$work = (Resolve-Path 'plans/2.5.0/work').Path
$manifest = 'source/native/Cargo.toml'
$env:CARGO_TARGET_DIR = (Resolve-Path "$work/r4-local").Path
$env:CARGO_BUILD_BUILD_DIR = $env:CARGO_TARGET_DIR
$features = 'interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures,paper-fee-fixtures'
$py = '..\testpy\Scripts\python.exe'
$env:MYRMEON_TEST_PYTHON = (Resolve-Path $py).Path
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$bin = "$work/r4-funding-service/controlled-05"
cargo +1.100.1 test --manifest-path $manifest --locked --offline -p myrmeon-runtime -j 3 --lib --features $features redemption
if ($LASTEXITCODE) { throw 'Receipt tests failed' }
$private = (New-Item -ItemType Directory -Path "$work/fees-$([guid]::NewGuid())").FullName
$env:MYRMEON_DATA_ROOT = $env:APPDATA = $env:LOCALAPPDATA = $env:XDG_DATA_HOME = $env:TEMP = $env:TMP = $private
& $py -X utf8 -B source/tools/check_owner_perp_funding.py $bin $pg
if ($LASTEXITCODE) { throw 'USD-M failed' }
& $py -X utf8 -B source/tools/check_owner_perp_funding.py $bin $pg --exit --secondary
if ($LASTEXITCODE) { throw 'Funded secondary exit failed' }
& $py -X utf8 -B source/native/myrmeon-runtime/tests/binance_fixture/verify_redemption.py --bin $bin --pg-bin $pg --output "$private/proof"
if ($LASTEXITCODE) { throw 'Redemption failed' }
```

To reproduce the build in a separate target, use the same toolchain, manifest and locked offline options. Build all Runtime binaries with the listed features and the Core example `validate_strategy_manifest` with its defaults. Keep the example in the `examples` directory under the binary root. For the separate reduce-only control, run `check_owner_perp.py` with the same two directory arguments and `--exit --secondary`.

Verify both strategies from the recorded fill prices, margin, fees and actual wallet movements. The open control must preserve both exposures. With the funded secondary exit, require zero remaining ETH margin, both ETH fees realized and unchanged BTC exposure at each replacement. A rejected funding window must leave both books unchanged. A stale statement must block recovery. Require a single durable outcome per prediction transaction and no broadcast. Check the behavior with and without independent account evidence.

## Perpetual funding and prediction claims

From the checkout, use a private debug target and local synthetic fixtures. The following commands exercise the [economic tests](../plans/2.5.0/evidence/engine/perpetual-and-claims.md) and check default binaries without running a service.

```powershell
$ErrorActionPreference = 'Stop'
$manifest = 'source/native/Cargo.toml'
$env:CARGO_TARGET_DIR = (Resolve-Path 'plans/2.5.0/work/r4-local').Path
$env:CARGO_BUILD_BUILD_DIR = $env:CARGO_TARGET_DIR
cargo +1.100.1 test --manifest-path $manifest --locked --offline -p myrmeon-core --features interval,client-range-fixtures,paper-fee-fixtures --lib --test perp_domain --test account_observations --test capital_management --test prediction_budget --test prediction_lifecycle --test prediction_redemption --test realized_performance --test valuation --test task12_unclaimed_reconcile -j 3 --no-fail-fast -- --nocapture
if ($LASTEXITCODE) { throw 'Economic tests failed' }
cargo +1.100.1 check --manifest-path $manifest --locked --offline -p myrmeon-runtime --bin myrmeon-replay --bin myrmeon-trading-service -j 3
if ($LASTEXITCODE) { throw 'Runtime check failed' }
```

Require 52 and 48 USDT after the first offsetting pair. Refuse an overlapping window containing only different IDs. Require 54 and 46 only after all four IDs are present. Compare the realized net of 9.29 USDT after a partial and final close. A missing payment should suppress net profit even after a restart. Check both prediction payout fee assets. Do not count ignored probes.

## Local market discovery

Run from the checkout in a fresh PowerShell session. Use the [retained private binaries](../plans/2.5.0/evidence/engine/platform.md). The first command exercises the real Replay process, SDK, temporary operator layout, stdio MCP and desktop bridge. The window command opens and closes an isolated Tauri window with synthetic data. The example output must be a new file.

```powershell
$ErrorActionPreference = 'Stop'
$py = '..\testpy\Scripts\python.exe'
$root = (Resolve-Path 'plans/2.5.0/work/r4-platform').Path
$env:TEMP = $env:TMP = (New-Item -ItemType Directory -Path "$root/catalog-$([guid]::NewGuid())").FullName
$env:MYRMEON_DATA_ROOT = "$env:TEMP/private-data"
& $py -X utf8 -B plans/2.5.0/harness/check_market_catalog.py "$root/controlled-08/myrmeon-replay.exe" --write-example "$env:TEMP/local-catalog.json"
if ($LASTEXITCODE) { throw 'Catalog comparison failed' }
foreach ($probe in 'check_market_sources','check_quote_import','check_local_data','check_market_tables') {
    & $py -X utf8 -B "plans/2.5.0/harness/$probe.py" "$root/controlled-08/myrmeon-replay.exe"
    if ($LASTEXITCODE) { throw "Failed $probe" }
}
foreach ($probe in 'test_source_archive','test_quote_packets','test_market_types') {
    & $py -X utf8 -B "source/tools/$probe.py" -v
    if ($LASTEXITCODE) { throw "Failed $probe" }
}
& $py -X utf8 -B plans/2.5.0/harness/check_bar_batches.py "$root/controlled-08/myrmeon-replay.exe" --count 1000000
if ($LASTEXITCODE) { throw 'Bar batch comparison failed' }
& $py -X utf8 -B plans/2.5.0/harness/check_bar_library.py "$root/controlled-08/myrmeon-replay.exe" --count 1000000
if ($LASTEXITCODE) { throw 'Bar library comparison failed' }
& $py -X utf8 -B plans/2.5.0/harness/check_bar_commit.py "$root/controlled-08/myrmeon-replay.exe"
if ($LASTEXITCODE) { throw 'Bar publication comparison failed' }
$desktopPython = 'plans/2.5.0/work/verify312/Scripts/python.exe'
& $desktopPython -X utf8 -B plans/2.5.0/harness/market_window.py $root desktop-09
if ($LASTEXITCODE) { throw 'Desktop comparison failed' }
```

The [batch probe](../plans/2.5.0/harness/check_bar_batches.py) uses a temporary synthetic file and a temporary normalized stream. Expect every row to retain its timestamp and volume. Reject duplicate or overlapping periods, backwards visibility, changed digests and incomplete final records before reading any output. Omit `--count 1000000` for an 8,191-row check.

Require matching reports, a six to seven to six transition in one MCP session, equal economics per simulated listing and rejection of stale selections. Check that both source files round-trip, that unused fields remain searchable and that a removed receipt cannot be read until restored. A visible listing can be observation-only. A pending dated delivery still needs its value date.

The [library probe](../plans/2.5.0/harness/check_bar_library.py) uses a long-lived stdio client. Check both sides of the 4,095-row boundary and the final offset. The [publication probe](../plans/2.5.0/harness/check_bar_commit.py) expects a child to exit with code 72 inside the SQLite transaction. It verifies the absence of a typed receipt after interruption, revoked access or a hidden input. Only a subsequent valid attempt publishes it.

## Shared PAPER interruption before terminal acknowledgement

Use the [controlled owner and comparison](../plans/2.5.0/evidence/engine/ack-proof.md). Keep the surviving-owner control separate. Each process uses synthetic peers and a new disposable PostgreSQL cluster.

```powershell
$ErrorActionPreference = 'Stop'
$py = '..\testpy\Scripts\python.exe'
$work = (Resolve-Path 'plans/2.5.0/work').Path
$env:MYRMEON_TEST_PYTHON = (Resolve-Path $py).Path
$owner = "$work/r4-ack-proof/test-owner-04.exe"
if ((Get-FileHash $owner).Hash -ne '8C1F4BC8FB66BE9B99A02402DCE270FA2EE4B297CC70767CD53D30135EEE9E18') { throw 'Wrong owner' }
$flags = @('--batch','--overlap','--partial','--repeat-reports','--fee-confirmation','--interleaved','--builtin-snapshot','--first-fee')
$pending = "$work/r4-pending-proof/test-owner-01.exe"
if ((Get-FileHash $pending).Hash -ne '2AF7BADEE9EDBF27F5F1C5863350513DCBC62939A71E53E092BD1BE7F84FA4EB') { throw 'Wrong pending owner' }
foreach ($case in 'announced','resealed','matching') {
    $env:TEMP = $env:TMP = (New-Item -ItemType Directory -Path "$work/pending-$([guid]::NewGuid())").FullName
    $env:MYRMEON_DATA_ROOT = "$env:TEMP/private-data"
    & $py -X utf8 -B source/tools/paper_pending_proof.py --bin-dir "$work/r4-first-managed/controlled-01" --pg-bin 'D:\myrmeon-pg-win\pgsql\bin' --test-owner $pending --case $case
    if ($LASTEXITCODE) { throw "Failed pending case $case" }
}
$env:TEMP = $env:TMP = (New-Item -ItemType Directory -Path "$work/suffix-$([guid]::NewGuid())").FullName
$env:MYRMEON_DATA_ROOT = "$env:TEMP/private-data"
& $py -X utf8 -B source/tools/paper_pending_suffix.py --bin-dir "$work/r4-first-managed/controlled-01" --pg-bin 'D:\myrmeon-pg-win\pgsql\bin' --test-owner $pending --evidence "$env:TEMP/retained"
if ($LASTEXITCODE) { throw 'Pending suffix failed' }
foreach ($cut in 'interrupted','waiting') {
    $env:TEMP = $env:TMP = (New-Item -ItemType Directory -Path "$work/ack-$([guid]::NewGuid())").FullName
    $env:MYRMEON_DATA_ROOT = "$env:TEMP/private-data"
    & $py -X utf8 -B source/tools/check_shared_paper_settled.py --bin-dir "$work/r4-first-managed/controlled-01" --pg-bin 'D:\myrmeon-pg-win\pgsql\bin' --test-owner $owner @flags --first-zero $cut
    if ($LASTEXITCODE) { throw "Failed PAPER case $cut" }
}
```

At the interruption require acknowledged sequence 28, SQL 30, two stopped replacements, four fills and one charge for t3. Both new approval pairs must remain unused. The [concurrent refusal probe](../plans/2.5.0/evidence/engine/service-funding-and-redemption.md#concurrent-paper-refusals) compares the flushed suffix with the separate Worker checkpoint. Exclude the last buffered frame from the durable count. In the waiting control only the original owner receives the acknowledgement and a new decision can sell once.

## Shared PAPER zero-byte placement

Use the [retained test owner](../plans/2.5.0/evidence/engine/zero-prefix.md) and its separate local peers. Each invocation creates a temporary PostgreSQL cluster. The owner injects one zero-byte result before the first resumed simulated write. The waiting, withdrawal and interruption cases hold the terminal ACK on the Journal transport thread. Use the newer owner above for the interruption. These switches are exclusive to the test owner. The built-in test rule accepts the same price with a later EMA above its original threshold.

```powershell
$ErrorActionPreference = 'Stop'
$py = '..\testpy\Scripts\python.exe'
$work = (Resolve-Path 'plans/2.5.0/work').Path
$bin = "$work/r4-first-managed/controlled-01"
$owner = "$work/r4-zero-review/test-owner-03.exe"
$probe = 'source/tools/check_shared_paper_settled.py'
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$flags = @('--batch','--overlap','--partial','--repeat-reports','--fee-confirmation','--interleaved','--first-fee')
function Invoke-ZeroPrefixComparison {
    $env:TEMP = $env:TMP = (New-Item -ItemType Directory -Path "$work/zero-$([guid]::NewGuid())").FullName
    $env:MYRMEON_DATA_ROOT = "$env:TEMP/private-data"
    $env:MYRMEON_TEST_PYTHON = (Resolve-Path $py).Path
    & $py -X utf8 -B $probe --bin-dir $bin --pg-bin $pg --test-owner $owner @flags @args
    if ($LASTEXITCODE) { throw "Shared zero-byte comparison failed for $args" }
}
foreach ($case in 'approved','changed','waiting','withdrawn') {
    Invoke-ZeroPrefixComparison --builtin-snapshot --first-zero $case
}
Invoke-ZeroPrefixComparison --builtin-snapshot --after-no-order approved --idle-reference "$work/r4-first-managed/idle-control-06.json"
Invoke-ZeroPrefixComparison --observe --fill-policy three --after-no-order rapid --idle-reference "$work/r4-first-managed/python-idle-control-08.json"
Invoke-ZeroPrefixComparison --observe --fill-policy three --rust-fills "$work/r4-rust-fills/sdk-target/debug/examples/paused_fill_count.exe" --after-no-order idle-pending
```

Require one durable unsent result and release. Only the approved and waiting cases can submit a different sale, once. A changed pending proposal must stop the owner. Removing Gateway approval during the ACK delay must stop the next eligible placement. The four zero-byte cases end after the third Service. The ordinary hold controls have their own restart checks.

## Interleaved signal stream

Run from the private checkout using the retained [measured binaries](../plans/2.5.0/evidence/engine/signal-stream.md). The previous reader checks finite compatibility and refusal of the stream. The intermediate reader recomputes each reference prefix. Use the final executable for the behavior under test.

```powershell
$ErrorActionPreference = 'Stop'
$py = '..\testpy\Scripts\python.exe'
$work = (Resolve-Path 'plans/2.5.0/work').Path
$case = "$work/r4-cross-stream"
$exe = "$case/controlled-04/myrmeon-replay.exe"
$prior = "$work/r4-program-fees/controlled-02/myrmeon-replay.exe"
$reference = "$case/controlled-02/myrmeon-replay.exe"
$harness = 'plans/2.5.0/harness'
$env:TEMP = $env:TMP = (New-Item -ItemType Directory -Path "$work/signal-$([guid]::NewGuid())").FullName
$env:MYRMEON_DATA_ROOT = "$env:TEMP/private-data"
& $py -X utf8 -B "$harness/check_signal_stream.py" --exe $exe --legacy $prior --prefix-reader $reference
if ($LASTEXITCODE) { throw 'Signal stream comparison failed' }
foreach ($name in 'covered_program','session_observation','signal_target','local_stream','local_simulation','program_stream') {
    & $py -X utf8 -B "$harness/check_$name.py" $exe
    if ($LASTEXITCODE) { throw "Regression failed for $name" }
}
```

Require the same portfolio, receipts and simulated trade facts in both modes after accounting for mode-derived identities. Check the four main interruption positions, missing feeds, an expired target bid, a halt, the first fresh post-resume book and off-step refusal. The Core filter `local_series::tests` checks the observation clock after a later status query.

## Shared write review

For the [three Worker comparison](../plans/2.5.0/evidence/engine/rv5-spot-matrix.md), run `..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/rv5_spot_matrix.py` on the retained files first. Include the three risk-01 logs under plans/2.5.0/work/r5s. Require the [paired reservation balances](../plans/2.5.0/evidence/engine/rv5-spot-matrix.md#concurrent-reservations-during-pause) in all nine logs and sale counts of 1, 0 and 0 for exact, short and conflict. To check only the Rust approval withdrawal, initialize the variables and function below, then run `Invoke-SharedWriteReview --test-owner $owner @callback @rust --after-no-order worker` in place of the loop and sale tests. Expect the Journal to stay at the first NO_ORDER with four existing fills and no new send. For [natural expiry](../plans/2.5.0/evidence/engine/rv5-spot-matrix.md#natural-expiry-after-a-hold) use `Invoke-SharedWriteReview --test-owner $owner @flags --builtin-snapshot --after-no-order idle-expiry`. Require unchanged approval bytes, a live original pause deadline and APPROVAL_REJECTED.

Use the original Windows checkout and a fresh test directory per case. The [retained images](../plans/2.5.0/evidence/engine/write-review.md) mix the new test owner with the earlier shared PAPER peers. Run only against the disposable local clusters created by the harness. Keep assertions enabled. The earlier owner runs the intermediate callback and handoff cuts. The new owner runs the deferred placement comparisons.

```powershell
$ErrorActionPreference = 'Stop'
$py = '..\testpy\Scripts\python.exe'
$work = (Resolve-Path 'plans/2.5.0/work').Path
$bin = "$work/r4-first-managed/controlled-01"
$owner = "$work/r4-write-resume/test-owner-04.exe"
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$probe = 'source/tools/check_shared_paper_settled.py'
$flags = @('--batch','--overlap','--partial','--repeat-reports','--fee-confirmation','--interleaved','--first-fee')
$callback = $flags + @('--observe','--fill-policy','three')
$rust = @('--rust-fills',"$work/r4-rust-fills/sdk-target/debug/examples/paused_fill_count.exe")
function Invoke-SharedWriteReview {
    $run = (New-Item -ItemType Directory -Path "$work/write-review-$([guid]::NewGuid())").FullName
    $env:TEMP = $env:TMP = $run
    $env:MYRMEON_DATA_ROOT = "$run/private-data"
    $env:MYRMEON_TEST_PYTHON = (Resolve-Path $py).Path
    & $py -X utf8 -B $probe --bin-dir $bin --pg-bin $pg @args
    if ($LASTEXITCODE) { throw "Shared PAPER case failed for $args" }
}
foreach ($cut in 'first-partial','first-fill','first-terminal','second-fill','handoff') {
    Invoke-SharedWriteReview --test-owner "$bin/test-owner-06.exe" @callback --overlap-cut $cut
    Invoke-SharedWriteReview --test-owner "$bin/test-owner-06.exe" @callback @rust --overlap-cut $cut
}
Invoke-SharedWriteReview --test-owner $owner @flags --builtin-snapshot --after-no-order approved --idle-reference "$work/r4-first-managed/idle-control-06.json"
Invoke-SharedWriteReview --test-owner $owner @callback --after-no-order rapid --idle-reference "$work/r4-first-managed/python-idle-control-08.json"
Invoke-SharedWriteReview --test-owner $owner @callback @rust --after-no-order idle-rollback
```

Require two stopped restarts per interrupted run. The hold and sale must agree with their own uninterrupted strategy reference. Check the rapid case at the Service admission boundary. In the rollback case confirm the Service verified the newer hold before restoring the earlier file. A rejection must leave the approvals, existing trades and the single fee intact. For the writer barrier and history checks, use the controlled Runtime library build in [the prior procedure](#managed-paper-first-fee) with the `paper_` filter.

## Strategy fee observations

Run from the checkout root using PowerShell 7 and the retained [private test images](../plans/2.5.0/evidence/engine/program-fees.md). Keep the older pinned inline reference used by the refusal test. Each Service lane creates its own temporary loopback cluster. Copy only the four executables into a fresh directory.

```powershell
$ErrorActionPreference = 'Stop'
$py = '..\testpy\Scripts\python.exe'
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$work = (Resolve-Path plans/2.5.0/work).Path
$src = Join-Path $work 'r4-program-fees/controlled-02'
$dst = New-Item -ItemType Directory -Path (Join-Path $work ("strategy-fees-" + [guid]::NewGuid().ToString('N')))
foreach ($file in 'myrmeon-replay.exe','myrmeon-trading-service.exe','myrmeon-strategy-worker.exe','pg-owner.exe') {
    Copy-Item -LiteralPath (Join-Path $src $file) -Destination $dst.FullName
}
foreach ($name in 'check_strategy_fees','check_fee_funding') {
    & $py -X utf8 -B "plans/2.5.0/harness/$name.py" --bin-dir $dst.FullName --pg-bin $pg
    if ($LASTEXITCODE) { throw "$name failed" }
}
foreach ($name in 'check_entry_exit','check_reported_session') {
    & $py -X utf8 -B "plans/2.5.0/harness/$name.py" (Join-Path $dst.FullName 'myrmeon-replay.exe')
    if ($LASTEXITCODE) { throw "$name failed" }
}
```

Require the 24-input correction and a frozen observation at 20 with receipt 19. Check refusal of an injected order in both modes. Require three owned executions and one sibling execution in the split case. After STOP, require the final two balances of 210 and 121.99 USD with receipt 9 and no Worker. The last two drivers check prior model behavior separately.

## Interrupted publication

Run from the original checkout in PowerShell 7. Use fresh copies of the [measured images](../plans/2.5.0/evidence/engine/publication.md) with the original pinned inline reference and retained archive. The three drivers use dedicated temporary loopback clusters. The final driver deliberately holds back a commit response, interrupts an inspecting process and deletes the event rows of its own disposable cluster. The parent retains original synthetic evidence in new `publication-custody-<lane>` directories under the plan work area. Do not pass an existing database or account.

```powershell
$ErrorActionPreference = 'Stop'
$py = '..\testpy\Scripts\python.exe'
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$work = (Resolve-Path plans/2.5.0/work).Path
$src = Join-Path $work 'r4-publication/controlled-01'
$dst = New-Item -ItemType Directory -Path (Join-Path $work ("publication-" + [guid]::NewGuid().ToString('N')))
foreach ($file in 'myrmeon-trading-service.exe','myrmeon-strategy-worker.exe','pg-owner.exe') {
    Copy-Item -LiteralPath (Join-Path $src $file) -Destination $dst.FullName
}
foreach ($name in 'check_publication','check_multimarket_journal','check_missing_ack') {
    & $py -X utf8 -B "plans/2.5.0/harness/$name.py" --bin-dir $dst.FullName --pg-bin $pg
    if ($LASTEXITCODE) { throw "$name failed" }
}
```

Require two recorded and two absent observations in each four-cut comparison. The three-market run must show the partial EUR fill after a genuine resume. Two competing strategies must consume a single share once. The withheld replies must yield one pending delivery at the first cut and none at the second, with unchanged frozen management state. A complete offline record remains inspectable after SQL loss. The live inspection must refuse.

## Dated Service with a private Journal

Use PowerShell 7 in the original checkout. The [driver](../plans/2.5.0/harness/check_covered_journal.py) needs the three [measured images](../plans/2.5.0/evidence/engine/covered-journal.md), the retained inline reference and the existing PostgreSQL tools. Copy only those images into a **new** directory for each reproduction. It creates separate loopback clusters, generates fixture reviews and deliberately interrupts its own processes. It deletes one event only from its completed temporary cluster. Keep the saved lanes and independent event arrays. Do not supply a running database or a live configuration.

```powershell
$py = '..\testpy\Scripts\python.exe'
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$work = (Resolve-Path plans/2.5.0/work).Path
$src = Join-Path $work 'r4-service-journal/controlled-03'
$dst = New-Item -ItemType Directory -Path (Join-Path $work ("covered-check-" + [guid]::NewGuid().ToString('N')))
foreach ($file in 'myrmeon-trading-service.exe','myrmeon-strategy-worker.exe','pg-owner.exe') {
    Copy-Item -LiteralPath (Join-Path $src $file) -Destination $dst.FullName
}
& $py -X utf8 -B plans/2.5.0/harness/check_covered_journal.py --bin-dir $dst.FullName --pg-bin $pg
if ($LASTEXITCODE) { throw 'Dated Service Journal comparison failed' }
```

Require the original 14-event archive and four interrupted runs with 3, 4, 6 and 7 SQL rows. Each incomplete publication must reject two replacement processes. The listener is a gated library test. The regular Journal executable does not accept these research events.

For the separate per-event Worker comparison using the same recorded Core, run the [pinned driver](../plans/2.5.0/harness/pg_run.py) with the retained test owner and Worker. Each mode deliberately replaces the entire database twice. It does not transfer a paused Service.

```powershell
$py = '..\testpy\Scripts\python.exe'
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$owner = 'a6375c13322546fa829c1c2cffe5795d35a73f9c97d0a19041ee811c4b91f8ee'
$worker = '01e264c8f4750a07918c9b12130ca30d2bee4e6668bda7ab85daefdef9ba3b3a'
foreach ($case in 'worker_roundtrip_pg_paper','worker_roundtrip_pg_backtest') {
    & $py -X utf8 -B plans/2.5.0/harness/pg_run.py --pg-bin $pg --ignored-lib $case --dated-service-build --dated-owner-sha256 $owner --dated-worker-sha256 $worker
    if ($LASTEXITCODE) { throw "Dated comparison failed for $case" }
}
```

Expect 14 proposals, 14 acknowledgments and 32 inspections per mode.

## Controlled dated Service

Use PowerShell 7 from the original checkout and the [retained binary pair](../plans/2.5.0/evidence/engine/covered-service.md). Both capital-controlled-fixtures and client-range-fixtures are required. The [driver](../plans/2.5.0/harness/check_covered_service.py) creates fresh UUID directories next to the executables and retains them. It starts and interrupts its own processes, uses generated fixture reviews and reads the pinned inline reference under r4-program-stream. Never supply an existing account, approval file or live config. There is no PostgreSQL dependency for this comparison.

```powershell
$py = '..\testpy\Scripts\python.exe'
$run = (Resolve-Path plans/2.5.0/work/r4-service-program).Path
& $py -X utf8 -B plans/2.5.0/harness/check_covered_service.py "$run/controlled-02/myrmeon-trading-service.exe"
if ($LASTEXITCODE) { throw 'Controlled Service comparison failed' }
```

Expect a hold at event 8, a sale at 10, 4.915 USD net, three premature pause refusals with the same live child, one completed delivery after STOP and two successful resumes in the three-calendar case. The currency example must reject a sub-share size while 12.3876 USD is due, then buy at the same price after posting. Use a fresh driver invocation for another experiment. Retained approvals expire and are bound to their original heads.

## Isolated program Worker

Use PowerShell 7 from the repository root with the [retained Windows binaries](../plans/2.5.0/evidence/engine/program-worker.md). The child-process check verifies the direct child and its path before each intentional interruption. The PostgreSQL harness starts a dedicated disposable cluster for each phase. It uses a fixed test owner alongside the controlled Worker.

```powershell
$py = '..\testpy\Scripts\python.exe'
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$run = (Resolve-Path plans/2.5.0/work/r4-worker-program).Path
foreach ($build in 'controlled-01','default-02') {
    & $py -X utf8 -B plans/2.5.0/harness/check_program_worker.py "$run/$build/myrmeon-replay.exe"
    if ($LASTEXITCODE) { throw "Worker comparison failed for $build" }
}
$owner = '5c1b78f022bbd01521fce25bb7febd4cd84b646bc01716217c23edd54a7e16b1'
$worker = '98725e5cc885a35a177a64888462a6049423bda8349792b0123daa926c4c12c3'
foreach ($case in 'worker_roundtrip_pg_paper','worker_roundtrip_pg_backtest') {
    & $py -X utf8 -B plans/2.5.0/harness/pg_run.py --pg-bin $pg --ignored-lib $case --dated-owner-sha256 $owner --dated-worker-sha256 $worker
    if ($LASTEXITCODE) { throw "Worker Journal failed for $case" }
}
```

Expect six local streams, 62 matching prefixes and ten successful restorations per pair. For each database mode verify 14 acknowledged inputs, both PEER_BLOCKED records at 4 and 10, 32 inspection reads and three cleanup confirmations. The comparison uses the earlier default-03 CLI for expected economic results. The inline procedure follows below.

## Incremental programs and listing calendars

Use PowerShell 7 in the original checkout. Use the [isolated toolchain](#incremental-cash-and-restart), the retained CLI snapshots and the [evidence pins](../plans/2.5.0/evidence/engine/program-stream.md). These synthetic tests read no external feed. The calendar check needs the first controlled stream executable. The entry and exit observer uses the default third CLI. Keep both references separate from the mutable test build.

```powershell
$py = '..\testpy\Scripts\python.exe'
$work = (Resolve-Path plans/2.5.0/work).Path
$run = "$work/r4-program-stream"
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$features = 'interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures'
foreach ($build in 'default-03','controlled-03') {
    foreach ($check in 'check_entry_exit','check_listing_calendars','check_program_stream','check_covered_program','check_local_stream') {
        & $py -X utf8 -B "plans/2.5.0/harness/$check.py" "$run/$build/myrmeon-replay.exe"
        if ($LASTEXITCODE) { throw "Failed $build $check" }
    }
}
& $py -X utf8 -B plans/2.5.0/harness/test_pg_evidence.py -v
if ($LASTEXITCODE) { throw 'Observer checks failed' }
foreach ($case in 'dated_stream_pg_paper','dated_stream_pg_backtest','entry_exit_pg_paper','entry_exit_pg_backtest') {
    & $py -X utf8 -B plans/2.5.0/harness/pg_run.py --pg-bin $pg --jobs 4 --features "$features,local-covered-journal" --ignored-lib $case
    if ($LASTEXITCODE) { throw "Stream verification failed for $case" }
}
```

Check the two warmup samples, two trades, 0.085 USD fees and 4.915 USD net. Verify both conflict orders are suppressed even when a buy would round to zero. For each database case require 14 transitions, 32 reads and three explicit cleanup confirmations. The first stream uses the original calendar and one rule. Entry and exit use a per-listing calendar and two rules.

## Native programs and dated delivery

Use the repository root, PowerShell 7 and the isolated tools in [the incremental procedure](#incremental-cash-and-restart). Keep the controlled, default, Worker and opt-in Journal builds separate. The observer checks its binary against the [retained identities](../plans/2.5.0/evidence/engine/program.md).

```powershell
$py = '..\testpy\Scripts\python.exe'
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$work = (Resolve-Path plans/2.5.0/work).Path
$features = 'interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures'
$run = "$work/r4-covered-program"
foreach ($build in 'default-01','controlled-02') {
    & $py -X utf8 -B plans/2.5.0/harness/check_covered_program.py "$run/$build/myrmeon-replay.exe"
    if ($LASTEXITCODE) { throw "Program check failed for $build" }
}
& $py -X utf8 -B plans/2.5.0/harness/managed_cash.py "$run/test-owner-03.exe" af6f10515d29c55d8fe3bb837ff67ba35b5a8012139f16965e5323fd4833035f
& $py -X utf8 -B plans/2.5.0/harness/test_pg_evidence.py -v
foreach ($case in 'program_pg_paper','program_pg_backtest') {
    & $py -X utf8 -B plans/2.5.0/harness/pg_run.py --pg-bin $pg --jobs 4 --features "$features,local-covered-journal" --ignored-lib $case
    if ($LASTEXITCODE) { throw "Program Journal comparison failed for $case" }
}
```

Expect matching program digests across the four buy cases and no repeated buy before delivery. The managed test separately requires the original Worker and both Replay references in the [harness](../plans/2.5.0/harness/managed_cash.py). Check the clean restoration and the missing coverage refusal. Each program database procedure requires three empty disposable clusters, twelve confirmed reads and identical earlier rows at both imports. Only simulated local inputs are authorized.

## Controlled revocation and transfer

For the [replacement Journal comparison](../plans/2.5.0/evidence/engine/transfer-journal.md#evidence-and-reproduction), supply the three observer arguments and `--replace-transfer-journal` in the isolated transfer-revoke scenario. Require different cluster identifiers, an unchanged Service configuration, two stopped starts and exactly two peer orders including the original buy.

Use the [read-only transfer comparison](../plans/2.5.0/evidence/engine/transfer-observer.md#evidence-and-reproduction) for the measured lot quantities, costs and residual fee after database cleanup. It reuses a witnessed original and does not need a new desk or database.

Use the variables above and only synthetic loopback peers. The [revocation](../plans/2.5.0/evidence/engine/revocation.md) scenario needs an isolated original database plus a separate stopped observer. The transfer scenario retains the original Journal.

```powershell
$desk = 'source/tools/check_desk_funding.py'
$bin = "$work/r4-revoke/controlled-01"
& $py -X utf8 -B $desk $bin $pg --scenario parallel-receipt-revoke
& $py -X utf8 -B $desk $bin $pg --scenario transfer-revoke
& $py -X utf8 -B source/tools/test_spot_revoke_replay.py -v
```

Require four original ACKs, a seventh capital link, no grant or writes on replacement and refusal of the earlier complete archive. For the transfer check the original quantity, receipt identity, reviewed revision, post-revocation refusal and cold account comparison.

## Incremental cash and restart

Start at the repository root in PowerShell 7. Use an isolated scratch Cargo target for the desired feature set, the existing test interpreter and locked offline dependencies. The [stream harness](../plans/2.5.0/harness/check_local_stream.py) runs only local child processes. It sends raw rows one at a time and closes the final input before reading COMPLETE.

```powershell
$env:RUSTUP_TOOLCHAIN = '1.100.1'
$manifest = 'source/native/Cargo.toml'
$py = '..\testpy\Scripts\python.exe'
$features = 'interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures'
$work = (Resolve-Path plans/2.5.0/work).Path
$replay = "$work/r4-late-manual/stream-02/myrmeon-replay.exe"
& $py -X utf8 -B plans/2.5.0/harness/check_local_stream.py $replay
& $py -X utf8 -B plans/2.5.0/harness/check_local_depth.py $replay
& $py -X utf8 -B plans/2.5.0/harness/check_local_simulation.py $replay
& $py -X utf8 -B plans/2.5.0/harness/check_cash_extension.py $replay
cargo test --manifest-path $manifest -p myrmeon-runtime --lib --locked --offline -j 4 --features $features -- local_spot_probe:: local_depth:: spot_archive:: --nocapture --test-threads=1
```

For a fresh comparison build the Replay binary using `cargo build --manifest-path $manifest -p myrmeon-runtime --bin myrmeon-replay --locked --offline -j 4 --features $features`. Use the resulting executable in place of the retained path. Omit the feature argument for the separate default run. Require byte-identical interrupted cursors, equal portfolios, no historical submissions and no terminal output on a trailing frame. The ignored database entries use the [dedicated local replacement procedure](#fresh-input-after-a-local-replacement). See [scope and outcomes](../plans/2.5.0/evidence/engine/stream.md).

## Later desk bid after allocation

Use the same repository root and variables. These commands require the synthetic loopback peer and a new disposable PostgreSQL cluster for each lane. Never supply an operator profile or an existing database.

```powershell
$run = "$work/r4-late-manual"
$bin = "$run/controlled-01"
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$probe = 'source/tools/check_desk_funding.py'
& $py -X utf8 -B $probe $bin $pg --scenario parallel-receipt-manual
& $py -X utf8 -B $probe $bin $pg --scenario parallel-receipt-manual-cut
& $py -X utf8 -B $probe "$work/wave0-r4/controlled-07" $pg --scenario parallel-receipt-manual --expect-legacy-principal-block
& $py -X utf8 -B $probe $bin $pg --scenario parallel-receipt-principal
& $py -X utf8 -B $probe $bin $pg --scenario parallel-receipts
& $py -X utf8 -B $probe $bin $pg --scenario parallel-receipt-cut
& $py -X utf8 -B source/tools/check_spot_archive_service.py --bin-dir $bin --pg-bin $pg --test-owner "$run/stream-02/test-owner.exe" --faults --interrupt
cargo test --manifest-path $manifest -p myrmeon-core --lib --features interval,client-range-fixtures --locked --offline -j 4 -- spot_
```

Verify [the retained binary identities](../plans/2.5.0/evidence/engine/late-manual.md) first. Require separate origin checks for the two desk bids, two EXTERNAL orders after genuine response loss and one after a complete capture. Both cases preserve the earlier allocation receipt and the later desk hold. All replacement starts stay blocked.

## Interrupted incremental cash input

Use the same isolated target, repository root, test interpreter, PostgreSQL tools and four features above. Check both [reference binaries](../plans/2.5.0/evidence/engine/stream-pg.md#retained-inputs) before running. The [observer](../plans/2.5.0/harness/cursor_pg.py) requires Python assertions and a separate throwaway cluster for every invocation. It rejects a substituted reference.

```powershell
& $py -X utf8 -B plans/2.5.0/harness/test_pg_evidence.py -v
foreach ($mode in 'paper', 'backtest') {
    & $py -X utf8 -B plans/2.5.0/harness/pg_run.py --pg-bin $pg --jobs 4 --features $features --ignored-lib "cash_stream_pg_$mode"
    if ($LASTEXITCODE) { throw "Interrupted cash run failed for $mode" }
}
```

Require six cuts at 1, 2, 6, 7, 8 and 9, four read-only client checks and a separate post-exit read. Every CASH_VISIBLE line must show as many client pins as rows. Expect one placement, one partial fill, one terminal release, zero recovery submissions, an identical Journal and projection and successful cluster cleanup. Use the same runner with `cash_partial_pg_`, `cash_cursor_pg_` or `cash_signal_pg_` before the mode for the full-input controls.

## Audit retained cash cuts

Use the same PowerShell variables. The [offline comparison](../plans/2.5.0/harness/check_local_audit.py) needs the retained [reference, logs and six original bindings per mode](../plans/2.5.0/evidence/engine/offline-cash.md). Run after PostgreSQL cleanup and with Python assertions enabled. It reads the original witness from each log and checks the exported copy separately. Keep the observer records in independent custody.

```powershell
$audit = "$work/r4-offline-cash"
foreach ($build in 'controlled-01', 'default-01') {
    & $py -X utf8 -B plans/2.5.0/harness/check_local_audit.py "$audit/$build/myrmeon-replay.exe"
    if ($LASTEXITCODE) { throw "Offline cash comparison failed for $build" }
}
```

The retained export is single-use. Do not overwrite it. In a fresh test area the observer only enables export if `MYRMEON_CASH_CUT_EXPORT` names the existing absolute `plans/2.5.0/work/r4-offline-cash/cuts` directory and the mode subdirectory is absent. The variable belongs to the Python harness. Each [interrupted run](#interrupted-incremental-cash-input) must retain its separate `stream_pg_paper-01.log` or `stream_pg_backtest-01.log` in the parent directory. Missing evidence keeps the check blocked. Expect three settled and three pending results per mode, 40 refusals and two usage checks each. A successful audit never authorizes resume.

## Delayed quote fees and corrections

Use the [offline setup](#revision-4-local-readers-and-stopped-recovery) and [six Core test targets](#multi-level-covered-execution). The levels target includes the [signed allocation and combined delivery tests](native/myrmeon-core/tests/levels/reported.rs). Run the [two-mode CLI comparison](LOCAL-CASH.md#confirm-or-correct-a-fee-after-execution) first. For recovery, keep the retained `r4-reported` Replay file and its SHA-256 pin in [the observer](../plans/2.5.0/harness/epoch_pg.py). Use the [private PostgreSQL environment](#restore-covered-generations-after-database-loss) and PowerShell 7. Do not change the measured inputs during these runs.

```powershell
$env:RUSTUP_TOOLCHAIN = '1.100.1'
$py = '..\testpy\Scripts\python.exe'
$features = 'interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures,local-covered-journal'
$logs = (New-Item -ItemType Directory -ErrorAction Stop -Path ('plans/2.5.0/work/fee-check-' + [guid]::NewGuid())).FullName
foreach ($mode in 'paper','backtest') {
    & $py -X utf8 -B plans/2.5.0/harness/pg_run.py --jobs 2 --features $features --dated-reported --dated-replacement --ignored-lib "dated_epochs_$mode" *> "$logs/$mode-01.log"
    if ($LASTEXITCODE -ne 0) { throw "Failed reported fee database check for $mode" }
}
& $py -X utf8 -B plans/2.5.0/harness/check_reported_pg.py $logs
if ($LASTEXITCODE -ne 0) { throw 'Failed reported fee comparison' }
```

Use one model selector per run and leave Python assertions enabled. Require six audited cuts, three fresh databases and exact confirmation loss at steps 14 and 19. Five first reports and one correction must carry a fee effect. Three duplicates must have no fee effect. Check that a first zero report changes the revision even when no cash moves. Verify [results and limitations](../plans/2.5.0/evidence/engine/reported.md) separately from the managed Worker tests.

## Recover multiple prices after database loss

Use the [covered replacement environment](#restore-covered-generations-after-database-loss) with the retained [multi-level Replay executable](../plans/2.5.0/evidence/engine/levels.md). Keep the source tree unchanged during each run. Use Python assertions, a new log directory and the existing disposable PostgreSQL harness. The example writes only new logs.

```powershell
$env:RUSTUP_TOOLCHAIN = '1.100.1'
$py = '..\testpy\Scripts\python.exe'
$dated = "$features,local-covered-journal"
$logs = (New-Item -ItemType Directory -ErrorAction Stop -Path ('plans/2.5.0/work/levels-check-' + [guid]::NewGuid())).FullName
foreach ($mode in 'paper','backtest') {
    & $py -X utf8 -B plans/2.5.0/harness/pg_run.py --jobs 2 --features $dated --dated-levels --dated-replacement --ignored-lib "dated_epochs_$mode" *> "$logs/$mode-01.log"
    if ($LASTEXITCODE -ne 0) { throw "Failed multi-price database check for $mode" }
}
& $py -X utf8 -B plans/2.5.0/harness/check_levels_pg.py $logs
if ($LASTEXITCODE -ne 0) { throw 'Failed multi-price comparison' }
```

Use PowerShell 7 with UTF-8 logs. Check the six audited cuts, two empty replacements, five interrupted imports, three listener interruptions during import and two commit-before-ACK losses per mode. The final check also compares the account with the 20-input CLI tape. See [the clock difference and measured evidence](../plans/2.5.0/evidence/engine/levels-pg.md).

## Restore covered generations after database loss

Use the [same private checkout variables](#revision-4-local-readers-and-stopped-recovery), offline 1.100.1 toolchain and [earlier Replay reference](#rebuild-pending-covered-deliveries) as the [single-database comparison](#check-covered-writer-turnover). Run these from the original checkout in sequence.

```powershell
$dated = "$features,local-covered-journal"
cargo +1.100.1 test --locked --offline --manifest-path $manifest -p myrmeon-core -j 2 --features local-covered-journal --test covered_matching --test delivery --test trading_calendar --test fee_rules --test valuation -- --test-threads=1 --nocapture
& $py -X utf8 -B plans/2.5.0/harness/test_pg_evidence.py
foreach ($case in 'dated_epochs_paper','dated_epochs_backtest') {
    & $py -X utf8 -B plans/2.5.0/harness/pg_run.py --jobs 2 --features $dated --dated-replacement --ignored-lib $case
    if ($LASTEXITCODE -ne 0) { throw "Covered archive replacement failed for $case" }
}
```

The external process must remain alive across all three isolated databases. Verify ends 13, 18 and 21 and stream generation counts 1, 2 and 3. Require two EPOCH_IMPORT markers at 13 and 18 before their successors run, with two and three importer interruptions and one and two Journal kills respectively. Verify the two EPOCH_FENCE markers, three LIVE_PG DATED_SPLIT summaries, three confirmed cleanups and DATED_SPLIT_VERIFIED. Compare the final custody and report digests against the [retained results](../plans/2.5.0/evidence/engine/reentry.md). Do not start the internal import, reader or listener children directly.

## Check covered writer turnover

Use the [private checkout variables](#revision-4-local-readers-and-stopped-recovery), the existing offline 1.100.1 toolchain and the [same pinned Replay reference](#rebuild-pending-covered-deliveries). The parent creates the local experiment and the temporary database. Run the guarded selectors in sequence.

```powershell
$dated = "$features,local-covered-journal"
cargo +1.100.1 test --locked --offline --manifest-path $manifest -p myrmeon-core -j 2 --features local-covered-journal --test covered_matching --test delivery -- --test-threads=1 --nocapture
& $py -X utf8 -B plans/2.5.0/harness/test_pg_evidence.py
foreach ($case in 'dated_epochs_paper','dated_epochs_backtest') {
    & $py -X utf8 -B plans/2.5.0/harness/pg_run.py --jobs 2 --features $dated --ignored-lib $case
    if ($LASTEXITCODE -ne 0) { throw "Writer turnover failed for $case" }
}
```

Require the observer to verify all six producer, capture and audit boundaries at 11, 13, 14, 18, 19 and 21. At 14 and 19 require EPOCH_FENCE with four stale refusals each. The final LIVE_PG DATED_EPOCHS marker must include two missing statements and twelve disputes per mode. Require DATED_EPOCHS_VERIFIED and cleanup. The [evidence](../plans/2.5.0/evidence/engine/epochs.md) distinguishes this single-cluster test from the [three-cluster replacement](#rebuild-pending-covered-deliveries). Never run ignored producer or listener children directly.

## Rebuild pending covered deliveries

Use the [private checkout variables](#revision-4-local-readers-and-stopped-recovery) with the existing Rust 1.100.1, isolated Python and PostgreSQL tools. Keep the pinned, earlier Replay executable at `plans/2.5.0/work/r4-cursor/myrmeon-replay.exe`. The [observer](../plans/2.5.0/harness/dated_pg.py) refuses a different digest. Add the private feature only for this experiment.

```powershell
$dated = "$features,local-covered-journal"
cargo +1.100.1 test --offline --locked --manifest-path $manifest -p myrmeon-core -j 2 --test covered_matching --test delivery --test profile_compat -- --test-threads=1 --nocapture
cargo +1.100.1 test --offline --locked --manifest-path $manifest -p myrmeon-core -j 2 --features local-covered-journal --lib -- --test-threads=1
cargo +1.100.1 test --offline --locked --manifest-path $manifest -p myrmeon-core -j 2 --features local-covered-journal --test covered_matching --test delivery --test trading_calendar --test fee_rules --test valuation -- --test-threads=1 --nocapture
& $py -X utf8 -B plans/2.5.0/harness/test_pg_evidence.py
foreach ($case in 'dated_pg_paper','dated_pg_backtest') {
    & $py -X utf8 -B plans/2.5.0/harness/pg_run.py --jobs 2 --features $dated --ignored-lib $case
    if ($LASTEXITCODE -ne 0) { throw "Dated comparison failed for $case" }
}
```

Use only the guarded selectors. Each starts three fresh loopback clusters in sequence and disposes of their directories. Require ordered DATED_CUT and DATED_READ markers, three LIVE_PG DATED summaries at 13, 18 and 21, three successful cleanups and DATED_VERIFIED with 22 reads. Check the [balances and evidence limits](../plans/2.5.0/evidence/engine/dated.md). The application has no corresponding database import command.

## Reconstruct committed local cash

Run from the original private checkout with the [existing local variables](#revision-4-local-readers-and-stopped-recovery). Keep the retained [signal reference](../plans/2.5.0/evidence/engine/signal.md#evidence-and-limits) at `plans/2.5.0/work/r4-signal/reviewed.exe`. Its digest is checked before comparing database rows. Use the installed offline Cargo 1.100.1 toolchain, existing Python environment and disposable loopback PostgreSQL tools. The harness selects a fresh directory and cluster for each invocation.

```powershell
& $py -X utf8 -B plans/2.5.0/harness/test_pg_evidence.py
cargo +1.100.1 test --offline --locked --manifest-path $manifest -p myrmeon-runtime --lib --features $features -j 2 -- local_depth:: --test-threads=1 --nocapture
foreach ($case in 'partial_pg_paper','signal_pg_paper','cursor_pg_backtest','partial_pg_backtest','signal_pg_backtest','cursor_pg_paper') {
    & $py -X utf8 -B plans/2.5.0/harness/pg_run.py --jobs 2 --features $features --ignored-lib "cash_$case"
    if ($LASTEXITCODE -ne 0) { throw "Cash comparison failed for $case" }
}
```

The seven ignored entries in the focused Rust suite require the guarded parent. The six selectors exercise both modes and start their own Journal helper. Do not invoke an ignored child directly. Require CASH_WITNESS before each cut, CASH_AUDIT after each recovered row, CASH_REOPENED after the original test exits, CASH_VERIFIED, nine stored events, one stream and successful cleanup. Compare the [documented amounts, cuts and limitations](../plans/2.5.0/evidence/engine/committed.md). A successful test does not grant a running Worker permission to resume.

## Local signal and cursor comparison

From the checkout root set the [private variables](#revision-4-local-readers-and-stopped-recovery). The retained binary below includes the financial revision correction. For a rebuild, identify the new executable separately and substitute it for $exe.

```powershell
$exe = 'plans/2.5.0/work/r4-signal/reviewed.exe'
$old = 'plans/2.5.0/work/r4-matching/myrmeon-replay.exe'
cargo +1.100.1 check --locked --offline --manifest-path $manifest -p myrmeon-runtime --lib --bin myrmeon-replay -j 2
cargo +1.100.1 test --offline --locked --manifest-path $manifest -p myrmeon-runtime --lib --features $features -j 2 -- local_depth:: --test-threads=1 --nocapture
& $py -X utf8 -B plans/2.5.0/harness/check_signal_target.py $exe
& $py -X utf8 -B plans/2.5.0/harness/check_profile_paths.py $old $exe
& $py -X utf8 -B plans/2.5.0/harness/check_cash_extension.py $exe
```

Repeat the five [covered session CLI checks](#covered-session-matching) with the two paths above. Require the [signal and financial revision results](../plans/2.5.0/evidence/engine/signal.md), including a retained positive signal with missing depth, no retry after risk refusal, unchanged legacy digests and a valid third decision after the empty one.

## Multi-level covered execution

Use the [locked local setup](#revision-4-local-readers-and-stopped-recovery) from the checkout root. Use the updated source and run the same six Core targets first with default features and then with the private covered Journal. Keep the previous Replay executable for an independent comparison of the single-price model.

```powershell
cargo +1.100.1 test --locked --offline --manifest-path $manifest -p myrmeon-core -j 2 --test levels --test covered_matching --test delivery --test fee_rules --test trading_calendar --test valuation -- --test-threads=1
cargo +1.100.1 test --locked --offline --manifest-path $manifest -p myrmeon-core --features local-covered-journal -j 2 --test levels --test covered_matching --test delivery --test fee_rules --test trading_calendar --test valuation -- --test-threads=1
cargo +1.100.1 build --offline --locked --manifest-path $manifest -p myrmeon-runtime --bin myrmeon-replay --features $features -j 2
cargo +1.100.1 check --locked --offline --manifest-path $manifest -p myrmeon-runtime --lib --bin myrmeon-replay --bin myrmeon-trading-service --bin myrmeon-strategy-worker -j 2
```

Run the [two-mode CLI comparison](LOCAL-CASH.md#match-several-prices-on-one-order) with the new build and the previous binary. Also run `& $py -X utf8 -B plans/2.5.0/harness/check_covered_session.py $new` using those paths. Verify three-price fixed charges and minima at each scope, eight-level depth, one-share admission at the exact balance and refusal one atom short, FIFO sale attribution, terminal fee closure, repeated books and signed quote rounding. The [three-generation Core test](native/myrmeon-core/tests/covered_matching/epochs.rs) reimports a complete witnessed archive by epoch and rejects a missing fee fact even when the statement is resealed. The 4,095 versus 4,096 case exercises Core directly. See [the measured scope](../plans/2.5.0/evidence/engine/levels.md).

## Covered session matching

Use the [private variables](#revision-4-local-readers-and-stopped-recovery) and the retained executable or a separately identified controlled Replay build. Run from the checkout root.

```powershell
$old = 'plans/2.5.0/work/r4-session/myrmeon-replay.exe'
$exe = 'plans/2.5.0/work/r4-matching/myrmeon-replay.exe'
cargo +1.100.1 test --locked --offline --manifest-path $manifest -p myrmeon-core -j 2 --test covered_matching --test delivery --test trading_calendar --test fee_rules --test valuation -- --test-threads=1 --nocapture
& $py -X utf8 -B plans/2.5.0/harness/check_covered_session.py $exe
& $py -X utf8 -B plans/2.5.0/harness/check_profile_paths.py $old $exe
& $py -X utf8 -B plans/2.5.0/harness/check_local_simulation.py $exe
& $py -X utf8 -B plans/2.5.0/harness/check_session_observation.py $exe
& $py -X utf8 -B plans/2.5.0/harness/check_local_depth.py $exe
```

Check [all nine prefixes and controls](../plans/2.5.0/evidence/engine/matching.md). The child interruption test runs in the delivery target. Each CLI invocation is a fresh process with a caller-held report. Keep these two measurements separate.

## Account-free session observations

Set the [private variables](#revision-4-local-readers-and-stopped-recovery). From the workspace root run the [observation example](LOCAL-CASH.md#observe-a-dated-market-without-an-account) and the two existing compatibility checks.

```powershell
$old = 'plans/2.5.0/work/r4-delivery/myrmeon-replay.exe'
$exe = 'plans/2.5.0/work/r4-session/myrmeon-replay.exe'
& $py -X utf8 -B plans/2.5.0/harness/check_session_observation.py $exe
& $py -X utf8 -B plans/2.5.0/harness/check_local_depth.py $exe
& $py -X utf8 -B plans/2.5.0/harness/check_profile_paths.py $old $exe
cargo +1.100.1 test --locked --offline --manifest-path $manifest -p myrmeon-core -j 2 --test delivery --test trading_calendar --test valuation --test fee_rules -- --test-threads=1 --nocapture
cargo +1.100.1 check --locked --offline --manifest-path $manifest -p myrmeon-runtime --lib --bin myrmeon-replay -j 2
```

Require the [recorded results](../plans/2.5.0/evidence/engine/observation.md) for session statuses, input refusals, zero simulation rights, paired CLI outputs and unchanged delivery digests. See the controlled Replay build below.

## Covered delivery and historical comparison

Use the [private toolchain](#revision-4-local-readers-and-stopped-recovery) and the checkout root. The combined command includes synthetic interruption tests and diagnostic copies. Keep the output target separate from production. The [two executable comparison](../plans/2.5.0/evidence/engine/delivery.md#cross-build-regression) uses retained binaries. To test a replacement, substitute its path for $candidate and keep the old executable unchanged.

```powershell
cargo +1.100.1 test --locked --offline --manifest-path $manifest -p myrmeon-core -j 2 --test profile_compat --test listing --test migration --test legacy_manual_240 --test financial_mode_equivalence --test perp_domain --test prediction_budget --test prediction_redemption --test multi_strategy_spot --test realized_performance --test durable_replay --test position_limits --test multi_domain --test multi_r1_domains --test consumed_origin_regression --test decision_contract --test delivery --test trading_calendar --test valuation --test fee_rules -- --test-threads=1 --nocapture
cargo +1.100.1 test --offline --locked --manifest-path $manifest -p myrmeon-core --lib -j 2 -- --test-threads=1
cargo +1.100.1 test --offline --locked --manifest-path $manifest -p myrmeon-core --test capital_management -j 2 -- claim_transfer_basis_is_closed_only_by_a_sale_or_redemption --test-threads=1
cargo +1.100.1 test --offline --locked --manifest-path $manifest -p myrmeon-runtime --lib --features $features -j 2 -- local_depth:: local_spot_probe:: shared_paper_ service::lifecycle::resume:: recovery::spot_archive:: --test-threads=1 --nocapture
cargo +1.100.1 build --offline --locked --manifest-path $manifest -p myrmeon-runtime --features $features --bin myrmeon-replay -j 2
$old = 'plans/2.5.0/work/wave0-r4/controlled-07/myrmeon-replay.exe'
$candidate = 'plans/2.5.0/work/r4-delivery/myrmeon-replay.exe'
& $py -X utf8 -B plans/2.5.0/harness/check_profile_paths.py $old $candidate
& $py -X utf8 -B plans/2.5.0/harness/check_cash_extension.py $candidate
& $py -X utf8 -B plans/2.5.0/harness/check_local_simulation.py $candidate
& $py -X utf8 -B plans/2.5.0/harness/check_local_depth.py $candidate
```

Require two DELIVERY lines, seven kills per mode, five paired postings, zero outstanding deliveries and a final report of 410.552 USD. The separate [fresh PostgreSQL checks](#fresh-input-after-a-local-replacement) use only the two pg_run commands with local-fresh for this regression. Require the same owner digest as the controlled Runtime unit run and both cluster cleanups per mode. Product Journal persistence of the new obligations is outside these checks.

## Fresh input after a local replacement

Set the [private variables](#revision-4-local-readers-and-stopped-recovery). Use the retained binaries for cross-version CLI comparisons. Run the two process cases separately from the private checkout root. They rebuild test code from the working tree. Each requires two isolated disposable clusters and no existing account or service.

```powershell
$bin = (Resolve-Path 'plans/2.5.0/work/wave0-r4/controlled-07').Path
$exe = "$bin/myrmeon-replay.exe"
$old = 'plans/2.5.0/work/r4-simulation/controlled-local/myrmeon-replay.exe'
$owner = 'plans/2.5.0/work/r4-fresh/test-owner-07.exe'
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
& $py -X utf8 -B plans/2.5.0/harness/check_cash_compat.py $old $exe
& $py -X utf8 -B plans/2.5.0/harness/check_cash_extension.py $exe
& $py -X utf8 -B plans/2.5.0/harness/pg_run.py --jobs 2 --features $features --local-replacement --local-fresh --ignored-lib local_pg_paper_loss
& $py -X utf8 -B plans/2.5.0/harness/pg_run.py --jobs 2 --features $features --local-replacement --local-fresh --ignored-lib local_pg_backtest_loss
& $py -X utf8 -B source/tools/check_desk_funding.py $bin $pg --scenario parallel-receipt-principal
& $py -X utf8 -B source/tools/check_desk_funding.py $bin $pg --scenario parallel-receipts
& $py -X utf8 -B source/tools/check_spot_archive_service.py --bin-dir $bin --test-owner $owner --pg-bin $pg --faults --interrupt
```

Require identical historical v1 bytes, unchanged earlier v2 actions and refusal of different full inputs. For [fresh decisions](../plans/2.5.0/evidence/engine/fresh.md) require T4_EMPTY, two matching T4_PATH observations against the reference, zero recovery sends, exactly two fresh sends per cluster and matching T4_NEXT at 28. For [later funding](../plans/2.5.0/evidence/engine/origin.md#a-later-allocation-while-three-bids-remain-open) keep C at 100 and the copied alias external. Require zero recovery writes on all three paths. Use the [example](LOCAL-CASH.md) to inspect the supported definition changes.

## Verified cash continuation

Use the private checkout root and [toolchain variables](#revision-4-local-readers-and-stopped-recovery) below. Build the private Replay binary as shown under [local cash depth](#local-cash-depth-and-interrupted-simulation). Run one database command at a time. Each replacement invocation owns two disposable loopback clusters and needs no existing server.

```powershell
$exe = "$env:CARGO_TARGET_DIR/debug/myrmeon-replay.exe"
& $py -X utf8 -B plans/2.5.0/harness/check_local_simulation.py --example
& $py -X utf8 -B plans/2.5.0/harness/check_local_simulation.py $exe
& $py -X utf8 -B plans/2.5.0/harness/check_local_depth.py $exe
cargo +1.100.1 test --lib --offline --locked --manifest-path $manifest -p myrmeon-core -j 2 -- strategy::tests:: ids::tests:: compact_recovery_image decision_origin --test-threads=1
cargo +1.100.1 test --lib --offline --locked --manifest-path $manifest -p myrmeon-runtime --features $features -j 2 -- local_depth:: local_spot_probe:: shared_paper_ service::lifecycle::resume:: recovery::spot_archive:: --test-threads=1 --nocapture
& $py -X utf8 -B plans/2.5.0/harness/pg_run.py --jobs 2 --features $features --local-replacement --ignored-lib local_pg_paper_loss
& $py -X utf8 -B plans/2.5.0/harness/pg_run.py --jobs 2 --features $features --local-replacement --ignored-lib local_pg_backtest_loss
```

The [CLI check](../plans/2.5.0/harness/check_local_simulation.py) sends the example bytes directly, calculates expected balances with Decimal and compares complete results with new processes at rows 1, 2 and 3. Require identical same-mode reports except invocation submissions, zero extra submissions on repetition, fee-only and depth-only controls and an empty stdout on refusal. The [input contract](TROUBLESHOOTING.md#continue-a-synthetic-cash-run) describes both lines.

The [replacement harness](../plans/2.5.0/harness/local_replacement.py) must receive the evidence through its pipe before the first interrupted writer exits. Require confirmation of cleanup before the second cluster starts, `T4_EMPTY` at the replacement, two original simulator calls, zero replacement calls and the same complete Journal and image digest at sequence 15. Each cluster must end at 15 events and three stream epochs. See [the result and scope](../plans/2.5.0/evidence/engine/continuation.md).

## Revision 4 local readers and stopped recovery

Use the private checkout root. Keep the test binaries separate from any product build. These procedures require an existing offline toolchain. Use a fresh private target if reproducing the runs on another machine.

```powershell
$env:CARGO_TARGET_DIR = (Resolve-Path plans/2.5.0/work).Path + '\r4-local'
$env:CARGO_BUILD_BUILD_DIR = $env:CARGO_TARGET_DIR
$manifest = 'source/native/Cargo.toml'
$features = 'interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures'
$py = '..\testpy\Scripts\python.exe'
& $py -X utf8 -B plans/2.5.0/harness/check_engine_register.py
& $py -X utf8 -B source/tools/test_spot_archive_custody.py -v
& $py -X utf8 -B source/tools/test_desk_parallel.py -v
cargo +1.100.1 test --offline --locked --manifest-path $manifest -p myrmeon-core --test listing --test migration --test legacy_manual_240 --test multi_domain --test multi_r1_domains --test consumed_origin_regression --test decision_contract -j 2 -- --test-threads=1 --nocapture
cargo +1.100.1 test --offline --locked --manifest-path $manifest -p myrmeon-core --lib -j 2 -- ids::tests:: compact_recovery_image decision_origin --test-threads=1
cargo +1.100.1 test --offline --locked --manifest-path $manifest -p myrmeon-runtime --lib --features $features -j 2 -- service::lifecycle::resume:: recovery::spot_archive:: --test-threads=1
cargo +1.100.1 build --offline --locked --manifest-path $manifest -p myrmeon-runtime --bins --features $features -j 2
```

[The register](../plans/2.5.0/evidence/engine/register.md) checks entry dispositions only. [Migration](../plans/2.5.0/evidence/engine/migration.md) interrupts child test processes writing private diagnostic copies. A successful comparison permits no writer switch. Keep source bytes and earlier checkpoints intact.

Use a copy of the nine programs and the exact Runtime test executable printed by Cargo. For the retained private `controlled-04` copy use the following variables. In a new run substitute the matching build paths. Each harness starts disposable PostgreSQL and isolated peers. Never point these scripts at an existing cluster or a personal profile.

```powershell
$bin = (Resolve-Path 'plans/2.5.0/work/wave0-r4/controlled-04').Path
$owner = "$bin/test-owner.exe"
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$fixture = @('--bin-dir',$bin,'--pg-bin',$pg,'--test-owner',$owner)
& $py -X utf8 -B source/tools/check_shared_paper_settled.py @fixture --batch --loss --split --first-cut two-inputs-approved --receipt-restart
& $py -X utf8 -B source/tools/check_desk_funding.py $bin $pg --scenario parallel-receipt-cut
& $py -X utf8 -B source/tools/check_desk_funding.py $bin $pg --scenario parallel-receipts
& $py -X utf8 -B source/tools/check_spot_archive_service.py @fixture --faults --interrupt
```

The [stopped Worker](../plans/2.5.0/evidence/engine/worker.md) must show one blocked record on the original strategy after both replacements. Match identity and cursors against the checkpoint and the interrupted epoch. Require unknown delivery, unchanged sibling and zero new submissions. For [Spot](../plans/2.5.0/evidence/engine/origin.md), the test parents retain the original commitments and supply them to each observer. Never reconstruct the launch proof from a replacement directory. Check eight capital refusals and four custody refusals, the overlap with the closed original Journal, the excluded suffix and zero recovery writes. Both Service scenarios use a 250 ms local synthetic depth source with timestamps assigned at emission. The original freshness limits still apply. The earlier procedures below describe their historical build paths.

### Managed PAPER first fee

The [managed comparison](../plans/2.5.0/evidence/engine/managed-fee.md) adds a controlled first charge to the [Core test](#first-quote-fee-on-a-paper-buy). Use only the original private checkout, isolated loopback peers, the named test executables and a fresh temporary PostgreSQL database per process case. Keep Python assertions enabled. The test entry is absent from the normal Service. The historical control, callback and test owner have separate provenance. Check the recorded digests before reusing a retained file. For a new build use the controlled features below on a separate private target, copy the resulting owner and history executable to a fresh directory with the other eight peers and update the paths. Do not replace the evidence or use an installed executable.

```powershell
$env:RUSTUP_TOOLCHAIN = '1.100.1'
$env:CARGO_TARGET_DIR = (Resolve-Path 'plans/2.5.0/work/r4-local').Path
$env:CARGO_BUILD_BUILD_DIR = $env:CARGO_TARGET_DIR
$manifest = 'source/native/Cargo.toml'
$features = 'interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures,paper-fee-fixtures'
$py = '..\testpy\Scripts\python.exe'
$env:MYRMEON_TEST_PYTHON = (Resolve-Path $py).Path
$work = (Resolve-Path 'plans/2.5.0/work').Path
$run = (New-Item -ItemType Directory -Path "$work/managed-fee-$([guid]::NewGuid())").FullName
$env:TEMP = $env:TMP = $run
$env:MYRMEON_DATA_ROOT = "$run/private-data"
$bin = "$work/r4-first-managed/controlled-01"
$common = @('--bin-dir',$bin,'--pg-bin','D:\myrmeon-pg-win\pgsql\bin','--test-owner',"$bin/test-owner-06.exe")
$probe = 'source/tools/check_shared_paper_settled.py'
$baseline = 'source/tools/check_paper_interleaved_reference.py'
$flags = @('--batch','--overlap','--partial','--repeat-reports','--fee-confirmation','--interleaved')
$builtin = $flags + @('--builtin-snapshot','--first-fee')
$callbacks = $flags + @('--observe','--fill-policy','three','--first-fee')
$rust = @('--rust-fills',"$work/r4-rust-fills/sdk-target/debug/examples/paused_fill_count.exe")
function Invoke-ManagedFeeCheck {
    & $py -X utf8 -B @args
    if ($LASTEXITCODE) { throw "Managed PAPER probe failed for $args" }
}
cargo build --offline --locked -j 2 --manifest-path $manifest -p myrmeon-runtime --features $features --bin myrmeon-control
if ($LASTEXITCODE) { throw 'History build failed' }
cargo test --offline --locked -j 2 --manifest-path $manifest -p myrmeon-runtime --features $features --lib paper_
if ($LASTEXITCODE) { throw 'Test owner build failed' }
foreach ($order in 'direct','idle') {
    $first = @()
    $pair = @('--reference')
    if ($order -eq 'idle') {
        $first = @('--idle-first')
        $pair = @('--after-no-order','approved','--idle-reference')
    }
    foreach ($worker in 'builtin','python','rust') {
        $ref = "$run/$worker-$order.json"
        $choice = @()
        $profile = $callbacks
        if ($worker -eq 'builtin') {
            $choice = @('--builtin-snapshot')
            $profile = $builtin
        }
        if ($worker -eq 'rust') {
            $choice = $rust
            $profile = $callbacks + $rust
        }
        Invoke-ManagedFeeCheck $baseline @common --first-fee @choice @first --save-reference $ref
        Invoke-ManagedFeeCheck $probe @common @profile @pair $ref
    }
    Invoke-ManagedFeeCheck 'source/tools/compare_paper_callbacks.py' "$run/python-$order.json" "$run/rust-$order.json" --builtin "$run/builtin-$order.json" --first-fee @first
}
foreach ($cut in 'debit-cut','wallet-only','wrong-debit','wrong-wallet','short-terminal') {
    Invoke-ManagedFeeCheck $probe @common @builtin --first-fee-cut $cut
}
foreach ($fault in 'missing','conflict','other-trade') {
    Invoke-ManagedFeeCheck $probe @common @builtin --fee-dispute $fault
}
foreach ($withdrawn in 'worker','gateway') {
    Invoke-ManagedFeeCheck $probe @common @builtin --after-no-order $withdrawn
}
foreach ($cut in 'handoff','image','admission') {
    Invoke-ManagedFeeCheck $probe @common @builtin --overlap-cut $cut
}
foreach ($cut in 'before-callback','before-save') {
    Invoke-ManagedFeeCheck $probe @common @callbacks --overlap-cut $cut
    Invoke-ManagedFeeCheck $probe @common @callbacks @rust --overlap-cut $cut
}
Invoke-ManagedFeeCheck $probe @common @flags --builtin-snapshot --reference "$work/r4-builtin/control-05.json"
```

Require the genuine pause before delivery, the STOPPED view during the outstanding fee, the separate 0.0202 USDT reserve, one debit and three distinct ledger digests. The second start enters recovery with an unfulfilled obligation. Its pre-charge terminal diagnostic stays false. The third start must verify all terminals and the complete /6 proof before admission. Compare both the immediate sale and a first NO_ORDER against uninterrupted controls. Require zero extra sends during catch-up and on the two stopped starts after the sale. Check the [cut assertions](tools/paper_first_fee.py) against durable SQL rows, unchanged approvals and the actual stopped state. A debit-only prefix may receive a fresh wallet observation under an explicit matching pin. Even a new approval pair cannot substitute a debit ID for the missing settlement proof. Keep the /5 regression separate.

### First quote fee on a PAPER buy

Run from the checkout root with the retained local toolchain and private incremental target. The [compatibility case](native/myrmeon-core/tests/paper_first_fee.rs) runs twice. Cargo compiles the library dependency without unit-test configuration, so the first build tests real feature exclusion. The [unit tests](native/myrmeon-core/src/paper_quote_fee_tests.rs) also exercise the private writers directly.

```powershell
$env:RUSTUP_TOOLCHAIN = '1.100.1'
$env:CARGO_TARGET_DIR = (Resolve-Path 'plans/2.5.0/work/r4-local').Path
$env:CARGO_BUILD_BUILD_DIR = $env:CARGO_TARGET_DIR
$env:TEMP = $env:TMP = (Resolve-Path 'plans/2.5.0/work/r4-first-fee').Path
$env:MYRMEON_DATA_ROOT = "$env:TEMP/private-data"
$env:E03_EXPORT_DIR = $null
$manifest = 'source/native/Cargo.toml'
cargo test --manifest-path $manifest --locked --offline -j 2 -p myrmeon-core --lib --features interval,client-range-fixtures
if ($LASTEXITCODE) { throw 'core-lib-01 failed' }
cargo test --manifest-path $manifest --locked --offline -j 2 -p myrmeon-core --test paper_first_fee --test account_observations --test multi_strategy_spot --test capital_management --test fee_rules
if ($LASTEXITCODE) { throw 'default-02 failed' }
cargo test --manifest-path $manifest --locked --offline -j 2 -p myrmeon-core --test paper_first_fee --features paper-fee-fixtures
if ($LASTEXITCODE) { throw 'feature-02 failed' }
cargo check --manifest-path $manifest --locked --offline -j 2 -p myrmeon-runtime --lib --bin myrmeon-trading-service --bin myrmeon-strategy-worker --bin myrmeon-sim-venue --bin myrmeon-replay
if ($LASTEXITCODE) { throw 'Default runtime check failed' }
```

Check the ordinary zero fill under both profiles. A default reader must refuse the explicit hold. The feature case must reproduce it, preserve the scope and reject a balance mismatch before a charge can publish. A cut after the fee and before the wallet event must replay only the missing observation. Keep these fixtures separate from the [managed controls](#compare-the-three-managed-workers), which confirm a fee already paid. [Evidence](../plans/2.5.0/evidence/engine/first-fee.md) tracks both builds.

### Compare the three managed Workers

From the repository root in PowerShell 7, use the retained private [binary set](../plans/2.5.0/evidence/engine/builtin.md). The new test owner is separate from the nine programs and the [Rust example](#compare-a-managed-rust-process). Each process creates an isolated loopback test with temporary PostgreSQL. Keep Python assertions enabled. Use the same binaries for each fresh pair.

```powershell
$py = '..\testpy\Scripts\python.exe'
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$env:MYRMEON_TEST_PYTHON = (Resolve-Path $py).Path
$env:TEMP = $env:TMP = (Resolve-Path 'plans/2.5.0/work/r4-builtin').Path
$env:MYRMEON_DATA_ROOT = "$env:TEMP/private-data"
$prior = (Resolve-Path 'plans/2.5.0/work/r4-rust-fills').Path
$common = @('--bin-dir',"$prior/controlled-01",'--pg-bin',$pg,'--test-owner',"$env:TEMP/controlled-01/test-owner.exe")
$probe = 'source/tools/check_shared_paper_settled.py'
$base = @('--batch','--overlap','--partial','--repeat-reports','--fee-confirmation','--interleaved')
foreach ($sequence in 'direct','idle') {
    $prefix = Join-Path $env:TEMP ("compare-" + [guid]::NewGuid())
    $flow = @()
    if ($sequence -eq 'idle') { $flow = @('--idle-first') }
    foreach ($program in 'builtin','python','rust') {
        $opt = @()
        $subscription = @('--observe','--fill-policy','three')
        if ($program -eq 'rust') { $opt = @('--rust-fills',"$prior/sdk-target/debug/examples/paused_fill_count.exe") }
        if ($program -eq 'builtin') {
            $opt = @('--builtin-snapshot')
            $subscription = @()
        }
        $ref = "$prefix-$program.json"
        & $py -X utf8 -B source/tools/check_paper_interleaved_reference.py @common @opt @flow --save-reference $ref
        if ($LASTEXITCODE) { throw "Control failed for $program" }
        $match = @('--reference',$ref)
        if ($sequence -eq 'idle') { $match = @('--after-no-order','approved','--idle-reference',$ref) }
        & $py -X utf8 -B $probe @common @base @subscription @opt @match
        if ($LASTEXITCODE) { throw "Recovery failed for $program" }
    }
    & $py -X utf8 -B source/tools/compare_paper_callbacks.py "$prefix-python.json" "$prefix-rust.json" --builtin "$prefix-builtin.json" @flow
    if ($LASTEXITCODE) { throw "Comparison failed for $sequence" }
}
```

The direct and idle cases use distinct control schemas. A no-order must reach the Worker checkpoint before the next market input. For separate built-in negative runs use `@common @base --builtin-snapshot` with one of `--overlap-cut handoff|image|admission`, `--after-no-order worker|gateway` or `--fee-dispute conflict|missing|other-trade`. Choose one value, omit comparison files and retain the logs. The [decision record](docs/adr/0112-paper-snapshot.md) explains why a refresh adds no EMA sample.

### Compare a managed Rust process

Use the [interleaved procedure](#compare-interleaved-paper-delivery) to set `$py`, `$pg`, `$probe`, `$options` and `MYRMEON_TEST_PYTHON`. Use the retained Windows SDK executable and the matching controlled set. Keep each of the four installations separate. Both probes reject a different Rust executable before preparing a database. An alternate build needs a new review even if it has the same file name.

```powershell
$env:TEMP = $env:TMP = (Resolve-Path 'plans/2.5.0/work/r4-rust-fills').Path
$env:MYRMEON_DATA_ROOT = "$env:TEMP/private-data"
$bin = "$env:TEMP/controlled-01"
$fixture = @('--bin-dir',$bin,'--pg-bin',$pg,'--test-owner',"$bin/test-owner.exe")
$rust = @('--rust-fills',"$env:TEMP/sdk-target/debug/examples/paused_fill_count.exe")
$prefix = Join-Path $env:TEMP ("comparison-" + [guid]::NewGuid())
foreach ($language in 'python','rust') {
    $extra = @()
    if ($language -eq 'rust') { $extra = $rust }
    $ref = "$prefix-$language.json"
    & $py -X utf8 -B source/tools/check_paper_interleaved_reference.py @fixture @extra --save-reference $ref
    if ($LASTEXITCODE) { throw "Continuous run failed for $language" }
    & $py -X utf8 -B $probe @fixture @options @extra --reference $ref
    if ($LASTEXITCODE) { throw "Recovery failed for $language" }
}
& $py -X utf8 -B source/tools/compare_paper_callbacks.py "$prefix-python.json" "$prefix-rust.json"
if ($LASTEXITCODE) { throw 'Callback comparison failed' }
```

For each Rust interruption or withdrawal case, use `@fixture @options @rust` with one fault selection from the next section. Omit the reference on those runs. Require rejection of a same-length replacement before admission, an intact stopped sibling and a single settlement of each execution. See [the record](../plans/2.5.0/evidence/engine/rust-fills.md) for the exact SDK build, results and scope.

### Compare interleaved PAPER delivery

Use the [controlled build](#managed-paper-input-continuity-and-observations) and PowerShell 7. Keep the same private binaries for both runs. Each process creates a separate loopback lane and temporary database. Use a fresh reference from the first invocation. The file by itself cannot attest that a Worker ran.

```powershell
$py = '..\testpy\Scripts\python.exe'
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$env:MYRMEON_TEST_PYTHON = (Resolve-Path $py).Path
$env:TEMP = $env:TMP = (Resolve-Path 'plans/2.5.0/work/r4-interleaved').Path
$env:MYRMEON_DATA_ROOT = "$env:TEMP/private-data"
$bin = "$env:TEMP/controlled-03"
$fixture = @('--bin-dir',$bin,'--pg-bin',$pg,'--test-owner',"$bin/test-owner.exe")
$probe = 'source/tools/check_shared_paper_settled.py'
$options = @('--batch','--overlap','--observe','--fill-policy','three','--partial','--repeat-reports','--fee-confirmation','--interleaved')
$reference = Join-Path $env:TEMP ("reference-" + [guid]::NewGuid() + ".json")
& $py -X utf8 -B source/tools/check_paper_interleaved_reference.py @fixture --save-reference $reference
if ($LASTEXITCODE) { throw 'Continuous control failed' }
Get-FileHash -LiteralPath $reference -Algorithm SHA256
& $py -X utf8 -B $probe @fixture @options --reference $reference
if ($LASTEXITCODE) { throw 'Resumed sale comparison failed' }
```

Keep Python assertions enabled. Check the printed reference file hash and compare the two result digests. Require a single sale followed by an accepted no-order. The control consumes five live inputs. The recovered callback crosses the same five observations without replaying a market trigger or advancing the old decision cursor. Verify both stopped histories after the sale.

For separate fault runs, keep `@fixture @options` and omit `--reference`. Use one selection per invocation.

- Use `--overlap-cut` with `before-callback`, `first-partial`, `first-fill`, `first-terminal`, `second-fill`, `before-save` or `handoff`. Require two stopped starts with neither a new decision nor a send.
- Use `--after-no-order` with `approved`, `gateway` or `worker`. Only the intact pair permits the later sale.
- Use `--fee-dispute other-trade` to check a balanced statement with the wrong native trade. Preserve the previous head and both stopped strategies.

See [the run record](../plans/2.5.0/evidence/engine/interleaved.md) for builds, failures and exclusions.

### Stop an acknowledged PAPER order before first delivery

Run each command separately with the private Windows controlled set. Each invocation prepares a new loopback lane and temporary PostgreSQL cluster. It installs only the sibling. The second allocation must remain untouched.

```powershell
$py = '..\testpy\Scripts\python.exe'
$env:MYRMEON_TEST_PYTHON = (Resolve-Path $py).Path
$env:TEMP = $env:TMP = (Resolve-Path 'plans/2.5.0/work/r4-sibling').Path
$env:MYRMEON_DATA_ROOT = "$env:TEMP/private-data"
$bin = (Resolve-Path 'plans/2.5.0/work/r4-sibling/controlled-01').Path
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$fixture = @('--bin-dir',$bin,'--pg-bin',$pg,'--test-owner',"$bin/test-owner.exe")
$probe = 'source/tools/check_paper_sibling_pending.py'
& $py -X utf8 -B source/tools/test_paper_pause_witness.py
if ($LASTEXITCODE) { throw 'Witness oracle failed' }
& $py -X utf8 -B $probe @fixture
if ($LASTEXITCODE) { throw 'STOP with delayed delivery failed' }
& $py -X utf8 -B $probe @fixture --loss
if ($LASTEXITCODE) { throw 'STOP followed by owner loss failed' }
```

Require a durable ACK before scoped STOP. The first path releases the report after clean STOP. The second terminates the test owner and lets an ordinary Service recover t1 from the original tape. Both use two ordinary replacement owners. Verify the original sealed files, one accepted order, one fill and one terminal. The second replacement can report a settlement proof even though the Worker has no pause. Neither replacement may launch or send. See the [process evidence](../plans/2.5.0/evidence/engine/sibling.md).

### Confirm an existing fee after a managed pause

Run on Windows from the checkout with only the dedicated temporary PostgreSQL clusters created by the probe. Use the [controlled build](#managed-paper-input-continuity-and-observations) for the same source revision. The retained set below includes nine debug executables and their matching library test owner. Run each process probe to completion before starting the next. No external venue or existing account is needed.

```powershell
$py = '..\testpy\Scripts\python.exe'
$env:MYRMEON_TEST_PYTHON = (Resolve-Path $py).Path
$env:TEMP = $env:TMP = (Resolve-Path 'plans/2.5.0/work/r4-confirm').Path
$env:MYRMEON_DATA_ROOT = "$env:TEMP/private-data"
$bin = (Resolve-Path 'plans/2.5.0/work/r4-confirm/controlled-02').Path
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$fixture = @('--bin-dir',$bin,'--pg-bin',$pg,'--test-owner',"$bin/test-owner.exe")
$probe = 'source/tools/check_shared_paper_settled.py'
$whole = @('--batch','--overlap','--observe','--fill-policy','three')
$partial = $whole + @('--partial','--repeat-reports')
$options = $partial + @('--fee-confirmation')
& $py -X utf8 -B source/tools/test_paper_pause_witness.py
if ($LASTEXITCODE) { throw 'Account witness tests failed' }
foreach ($case in 'conflict','other-trade','missing') {
    & $py -X utf8 -B $probe @fixture @options --fee-dispute $case
    if ($LASTEXITCODE) { throw "Fee dispute failed for $case" }
}
foreach ($cut in 'first-partial','handoff') {
    & $py -X utf8 -B $probe @fixture @options --overlap-cut $cut
    if ($LASTEXITCODE) { throw "Fee restart failed for $cut" }
}
foreach ($case in 'gateway','worker','approved') {
    & $py -X utf8 -B $probe @fixture @options --after-no-order $case
    if ($LASTEXITCODE) { throw "First write failed for $case" }
}
& $py -X utf8 -B $probe @fixture @options
if ($LASTEXITCODE) { throw 'Direct fee-bearing sale failed' }
& $py -X utf8 -B $probe @fixture @partial
if ($LASTEXITCODE) { throw 'Zero-fee partial comparison failed' }
& $py -X utf8 -B $probe @fixture @whole
if ($LASTEXITCODE) { throw 'Whole-order comparison failed' }
```

Expect a single account confirmation of the existing 0.0202 USDT t3 commission, even with two copies in each statement. The status of a disputed replacement must be `BLOCKED` for the specific fee history mismatch. A successful sale must leave 299.2985 USDT in the target. Check both stopped restarts after the sale separately from those after an interruption. See [the evidence and limits](../plans/2.5.0/evidence/engine/confirmation.md).

### Native partial fills on a paused Worker

Use the matching [controlled build](#managed-paper-input-continuity-and-observations), Windows test interpreter and a fresh disposable PostgreSQL cluster per case. The main series uses the retained controlled-02 set. Two further probes use controlled-03 with the same nine programs and a test owner that redelivers stored reports. Run the probes sequentially. Never point them at an existing lane. The Worker and original test owner must use the same pinned Python sources.

```powershell
$py = '..\testpy\Scripts\python.exe'
$env:MYRMEON_TEST_PYTHON = (Resolve-Path $py).Path
$env:TEMP = $env:TMP = (Resolve-Path 'plans/2.5.0/work/r4-partial').Path
$env:MYRMEON_DATA_ROOT = "$env:TEMP/private-data"
$bin = (Resolve-Path 'plans/2.5.0/work/r4-partial/controlled-02').Path
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$fixture = @('--bin-dir',$bin,'--pg-bin',$pg,'--test-owner',"$bin/test-owner.exe")
$probe = 'source/tools/check_shared_paper_settled.py'
$base = @('--batch','--overlap','--observe','--fill-policy')
$options = $base + @('three','--partial')
& $py -X utf8 -B $probe @fixture @options
if ($LASTEXITCODE -ne 0) { throw 'Three-fill sale failed' }
foreach ($cut in 'before-callback','first-partial','first-fill','first-terminal','second-fill','before-save','handoff') {
    & $py -X utf8 -B $probe @fixture @options --overlap-cut $cut
    if ($LASTEXITCODE -ne 0) { throw "Interrupted partial delivery failed for $cut" }
}
foreach ($case in 'gateway','worker','approved') {
    & $py -X utf8 -B $probe @fixture @options --after-no-order $case
    if ($LASTEXITCODE -ne 0) { throw "First actual write check failed for $case" }
}
foreach ($threshold in 'two','three') {
    & $py -X utf8 -B $probe @fixture @base $threshold
    if ($LASTEXITCODE -ne 0) { throw "Whole-order control failed for $threshold" }
}
$bin = (Resolve-Path 'plans/2.5.0/work/r4-partial/controlled-03').Path
$fixture = @('--bin-dir',$bin,'--pg-bin',$pg,'--test-owner',"$bin/test-owner.exe")
& $py -X utf8 -B $probe @fixture @options --repeat-reports
if ($LASTEXITCODE -ne 0) { throw 'Repeated report control failed' }
& $py -X utf8 -B $probe @fixture @options --repeat-reports --overlap-cut first-partial
if ($LASTEXITCODE -ne 0) { throw 'Interrupted repeated report failed' }
```

Require the two 0.2 BTC trades to have different native IDs and the same order, time and price. Check 80.8 USDT reserved after the first posting and 60.6 after the second. The 0.6 BTC trade completes the other order while the history cursor is open. The staged callback must see three fills and two terminals. A fresh non-sale book is published through the local Reader before launch. Keep the normal deadline checks. At each volatile cut require the original candidate file. At handoff require the verified replacement. Compare two later ordinary starts to the stored launch receipt and both strategy accounts. See [observed results and limitations](../plans/2.5.0/evidence/engine/partial.md).

### Interrupt a managed callback before publication

Use the same [ten-program controlled build and disposable profile setup](#paused-python-fill-policy). Keep test cases sequential. The retained set contains nine binaries and a matching Runtime test owner, built without the additional covered Journal feature.

```powershell
$py = '..\testpy\Scripts\python.exe'
$env:MYRMEON_TEST_PYTHON = (Resolve-Path $py).Path
$env:TEMP = $env:TMP = (Resolve-Path 'plans/2.5.0/work/r4-window').Path
$env:MYRMEON_DATA_ROOT = "$env:TEMP/private-data"
$bin = (Resolve-Path 'plans/2.5.0/work/r4-window/controlled-01').Path
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$fixture = @('--bin-dir',$bin,'--pg-bin',$pg,'--test-owner',"$bin/test-owner.exe")
$probe = 'source/tools/check_shared_paper_settled.py'
$options = @('--batch','--overlap','--observe','--fill-policy','two')
foreach ($cut in 'before-callback','first-fill','first-terminal','second-fill','before-save','handoff') {
    & $py -X utf8 -B $probe @fixture @options --overlap-cut $cut
    if ($LASTEXITCODE -ne 0) { throw "Callback interruption failed for $cut" }
}
& $py -X utf8 -B $probe @fixture @options
if ($LASTEXITCODE -ne 0) { throw 'Uninterrupted callback control failed' }
```

At each of the first five cuts require the managed PID, exact partial Python memory digest, unchanged source and candidate files, launch receipt, both consumed approvals, unchanged Journal and a stopped gateway. Once the Worker exits, retire both interruption signals before starting the ordinary Services. At handoff require the verified replacement image instead. Inspect the stopped status, original receipt and new approval refusal on both restarts. See [measured outcomes and scope](../plans/2.5.0/evidence/engine/window.md).

### Paused Python fill policy

Use the [managed observation build](#managed-paper-input-continuity-and-observations) with the matching pinned sources, interpreter and controlled features. Keep the disposable PG clusters sequential. Set the temporary parent before starting the Python harness. Each run stages a private interpreter profile, SDK, host and [reviewed callback](tools/research/paused_fill_count.py). An external profile is unnecessary. Use the debug binaries built from those exact sources. The retained example follows.

```powershell
$py = '..\testpy\Scripts\python.exe'
$env:MYRMEON_TEST_PYTHON = (Resolve-Path $py).Path
$env:TEMP = $env:TMP = (Resolve-Path 'plans/2.5.0/work/r4-fills').Path
$env:MYRMEON_DATA_ROOT = "$env:TEMP/private-data"
$bin = (Resolve-Path 'plans/2.5.0/work/r4-fills/controlled-02').Path
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$fixture = @('--bin-dir',$bin,'--pg-bin',$pg,'--test-owner',"$bin/test-owner.exe")
$probe = 'source/tools/check_shared_paper_settled.py'
$options = @('--batch','--overlap','--observe','--fill-policy')
foreach ($threshold in 'two','three') {
    & $py -X utf8 -B $probe @fixture @options $threshold
    if ($LASTEXITCODE -ne 0) { throw "Fill decision check failed for $threshold" }
}
foreach ($cut in 'callback','observer','handoff') {
    & $py -X utf8 -B $probe @fixture @options two --overlap-cut $cut
    if ($LASTEXITCODE -ne 0) { throw "Checkpoint check failed for $cut" }
}
foreach ($review in 'approved','worker','gateway') {
    & $py -X utf8 -B $probe @fixture @options two --after-no-order $review
    if ($LASTEXITCODE -ne 0) { throw "Delayed placement failed for $review" }
}
```

For this initial synthetic stream only, use 750 ms between updates to keep cold interpreter start separate from the stale-position test. Refuse any unexpected historical rejection. Match any single outstanding checkpoint proposal at freeze to its own accepted no-order in PostgreSQL. Require the actual pause to drain all proposals. Check four ordered observations on the original target and no market or accepted-decision cursor advance during catch-up. At a 100.5 bid two fills should suffice for one sale with threshold two, while threshold three should accept a no-order. The [independent oracle](tools/paper_paused_fills.py) compares raw engine contents and callback digests with Journal-derived history. See [the evidence and limits](../plans/2.5.0/evidence/engine/fills.md).

### Managed PAPER input continuity and observations

Use [the same checkout, build environment and four controlled features](#revision-4-local-readers-and-stopped-recovery). Set the test interpreter before running the selected tests. The Python epoch test must print `CALLBACK_EPOCH`. Use the new test executable printed by Cargo together with the corresponding nine binaries in a separate directory. The example refers to the retained private build. For another checkout, use a separate temporary directory and replace the retained executable path with the new copy. Keep the clusters disposable and the runs sequential.

```powershell
$env:MYRMEON_TEST_PYTHON = (Resolve-Path $py).Path
$env:TEMP = $env:TMP = (Resolve-Path 'plans/2.5.0/work/r4-managed').Path
$env:MYRMEON_DATA_ROOT = "$env:TEMP/private-data"
cargo +1.100.1 test --locked --offline --manifest-path $manifest -p myrmeon-runtime --lib --features $features -j 2 -- worker_checkpoint:: shared_paper_ paused_ catch_up_checkpoint_ recovery::overlap:: service::lifecycle::resume:: worker::tests:: task02_service task03_ service::tests::task0 external_events_restore_after_process_restart_and_commit_only_valid_replies --test-threads=1 --nocapture
cargo +1.100.1 build --offline --locked --manifest-path $manifest -p myrmeon-runtime --bins --features $features -j 2
cargo +1.100.1 check --locked --offline --manifest-path $manifest -p myrmeon-runtime --lib --bin myrmeon-trading-service --bin myrmeon-strategy-worker -j 2
$bin = (Resolve-Path 'plans/2.5.0/work/r4-managed/controlled-02').Path
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$fixture = @('--bin-dir',$bin,'--pg-bin',$pg,'--test-owner',"$bin/test-owner.exe")
$probe = 'source/tools/check_shared_paper_settled.py'
& $py -X utf8 -B $probe @fixture --batch --overlap --observe
if ($LASTEXITCODE -ne 0) { throw 'Observed sale failed' }
foreach ($cut in 'observer','handoff') {
    & $py -X utf8 -B $probe @fixture --batch --overlap --observe --overlap-cut $cut
    if ($LASTEXITCODE -ne 0) { throw "Observed interruption failed for $cut" }
}
foreach ($review in 'approved','worker','gateway') {
    & $py -X utf8 -B $probe @fixture --batch --overlap --observe --after-no-order $review
    if ($LASTEXITCODE -ne 0) { throw "First placement check failed for $review" }
}
& $py -X utf8 -B $probe @fixture --batch --loss --split --after-no-order approved
if ($LASTEXITCODE -ne 0) { throw 'Ordinary split control failed' }
```

Require the [independent projection](tools/paper_paused_observer.py) to match exactly two fills and two terminals on the paused target alone. The five original market fields must survive the account refresh. Changing the old checkpoint must leave the installation paused and the new approval pair unused. Replacing the observed count in a newer pending generation must block first admission. Retain the two ordinary replacements after a lost handoff. In the delayed placement runs, require a durable no-order before retaining or removing a review, then match the trade to the simulator tape or the refusal to an unchanged book. See [the controlled evidence](../plans/2.5.0/evidence/engine/managed.md).

### Paused Worker progress by Journal position

Use the same four controlled features and offline toolchain as [the stopped recovery procedure](#revision-4-local-readers-and-stopped-recovery). Run the library selection and build all nine programs. Copy the matching library test executable reported by Cargo as `test-owner.exe` alongside the nine programs in a new `plans/2.5.0/work/r4-callback/controlled-NN` directory. Keep an adjacent `controlled-NN.json` array of ten `file` and SHA-256 `Hash` pairs and `controlled-NN-native.json` containing the result of `integrated.content(integrated.SOURCE / "native")` from the plan harness. The driver compares both manifests, native files, the private staged executables and callback dependencies. A different source tree requires a new build. The [retained results](../plans/2.5.0/evidence/engine/callback.md) identify the input versions.

Run from the checkout root against disposable loopback PostgreSQL. The label below illustrates one new retained set. Replace it with an unused number. Leave old evidence intact. Keep assertions enabled.

```powershell
$env:RUSTUP_TOOLCHAIN = '1.100.1'
$work = 'plans/2.5.0/work/r4-callback'
$bin = "$work/controlled-02"
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$py = '..\testpy\Scripts\python.exe'
$env:MYRMEON_TEST_PYTHON = (Resolve-Path $py).Path
cargo +1.100.1 test --locked --offline --manifest-path $manifest -p myrmeon-runtime --lib --features $features -j 2 -- shared_paper_ paused_ catch_up_checkpoint_ recovery::overlap:: service::lifecycle::resume:: worker::tests:: task02_service task03_ service::tests::task0 external_events_restore_after_process_restart_and_commit_only_valid_replies --test-threads=1 --nocapture
cargo +1.100.1 build --offline --locked --manifest-path $manifest -p myrmeon-runtime --bins --features $features -j 2
```

Require the `CALLBACK_EPOCH` line from the live Python fixture. Set the interpreter even if the test name is reported as passing. Stage the matching executables and manifests as described above before continuing.

```powershell
foreach ($binding in @('python','rust_process','builtin')) {
    $log = "$work/$binding-new.log"
    if (Test-Path -LiteralPath $log) { throw "Retained log exists" }
    & $py -X utf8 -B plans/2.5.0/harness/pg_run.py --pg-bin $pg --rv5-retained $bin --ignored-lib rv5_pg_paused --rv5-service --rv5-capture --rv5-fee --rv5-handoff --rv5-contract $binding *> $log
    if ($LASTEXITCODE -ne 0) { throw "Paused step failed for $binding" }
}
& $py -X utf8 -B plans/2.5.0/harness/check_rv5_steps.py "$work/python-new.log" "$work/rust_process-new.log" "$work/builtin-new.log"
```

For each binding, compare every step and the first decision with its own uninterrupted reference. Verify two reads per acknowledgement, all original anchors, independent capture and restore PIDs, full service readback, no second fee and no peer request. The built-in receives no callbacks. A source change after the build, missing preparation, altered candidate, blocked confirmation, loss of the final Journal pin or incorrect rejection must fail. The [retained harness](../plans/2.5.0/harness/pg_run.py) never grants a send lease. Its [separate comparison](../plans/2.5.0/harness/check_rv5_steps.py) checks the three logs against each other.

### Paused PAPER snapshot and concurrent delivery

Keep the environment and controlled builds from [the stopped recovery procedure](#revision-4-local-readers-and-stopped-recovery). Run from the checkout root. Use a separate copy of the nine executables and matching Runtime test binary for a fresh run. The retained selection below is specific to this [private experiment](../plans/2.5.0/evidence/engine/overlap.md). Keep assertions enabled and PostgreSQL disposable. Run the process cases in sequence.

```powershell
cargo +1.100.1 test --locked --offline --manifest-path $manifest -p myrmeon-runtime --lib --features $features -j 2 -- shared_paper_ catch_up_checkpoint_ recovery::overlap:: service::lifecycle::resume:: worker::tests:: task02_service task03_ service::tests::task0 --test-threads=1
cargo +1.100.1 check --locked --offline --manifest-path $manifest -p myrmeon-runtime --lib --bin myrmeon-trading-service --bin myrmeon-strategy-worker -j 2
$bin = (Resolve-Path 'plans/2.5.0/work/r4-overlap/controlled-03').Path
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$fixture = @('--bin-dir',$bin,'--pg-bin',$pg,'--test-owner',"$bin/test-owner.exe")
$probe = 'source/tools/check_shared_paper_settled.py'
& $py -X utf8 -B $probe @fixture --batch --overlap
if ($LASTEXITCODE -ne 0) { throw 'Paused delivery failed' }
foreach ($cut in @('image','admission','handoff')) {
    & $py -X utf8 -B $probe @fixture --batch --overlap --overlap-cut $cut
    if ($LASTEXITCODE -ne 0) { throw "Paused delivery failed for $cut" }
}
```

Require [the observer](tools/paper_pause_overlap.py) to select the first terminal, hold the cursor through the next fill and terminal, then reconcile two overlapping rows with all four original events. Check one saved refresh before a successful reply. Expect one new sale only in the uninterrupted case. A replaced file must block before ACK. Changed overlap evidence must block at first admission. Loss after storage must leave two subsequent starts stopped. Require unchanged sibling, pause, usage records and economic effects. The extra observer and interruption switches belong only to test owners. Preserve the original no-order and interrupted refusal checks separately.

### Witnessed PAPER refusal

Use the four controlled features and build variables from [the stopped recovery checks](#revision-4-local-readers-and-stopped-recovery). For the process check use a separate directory containing the nine matching programs and the library test executable printed by Cargo, copied as `test-owner.exe`. The retained directory below is for this experiment alone. Use the local test interpreter, disposable database and synthetic peers only.

```powershell
cargo +1.100.1 test --locked --offline --manifest-path $manifest -p myrmeon-runtime --lib --features $features -j 2 -- shared_paper_ service::lifecycle::resume:: worker::tests:: --test-threads=1
cargo +1.100.1 check --locked --offline --manifest-path $manifest -p myrmeon-runtime --lib --bin myrmeon-strategy-worker -j 2
$bin = (Resolve-Path 'plans/2.5.0/work/r4-receipt/controlled-02').Path
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$fixture = @('--bin-dir',$bin,'--pg-bin',$pg,'--test-owner',"$bin/test-owner.exe")
& $py -X utf8 -B source/tools/check_shared_paper_settled.py @fixture --batch --loss --split --first-cut two-inputs-approved --receipt-restart --resolve-held-rejection
```

Keep Python assertions enabled. The [parent](tools/paper_held_rejection.py) must witness the frame held before socket delivery, verify the live Worker executable and derive the final unclean checkpoint before using it. Require a failed read after the first cut, a single synced publication at the second cut, a lock conflict for both competing processes at each cut and two identical reads per replacement. Match the original approval use, stopped Service, balances, sibling, tape, historical command reply and Journal. An ordinary restart without the extra switch stays diagnostic. For the separate clean route repeat the three [first placement checks](#shared-paper-first-placement-after-no-order) using this same retained directory.

Run `check_local_depth.py`, `check_local_simulation.py`, `check_cash_extension.py`, `check_signal_target.py` and `check_covered_session.py` under `plans/2.5.0/harness` with the same interpreter and the retained `myrmeon-replay.exe` as the only argument. [Scope and results](../plans/2.5.0/evidence/engine/receipt.md) distinguish the synthetic markets from the shared Worker test.

### Shared PAPER first placement after no order

Use the preceding environment variables and the later controlled snapshot. Keep the observer, market peer, credentials and PostgreSQL confined to the synthetic fixture. Each process scenario creates a new installation. The Python driver uses the real shared pause with two orders and a split across restarts. It submits one idle book before the sell signal. Leave both original resume approvals intact for the positive case. For each withdrawal change only the selected approval in the disposable file.

```powershell
cargo +1.100.1 test --offline --locked --manifest-path $manifest -p myrmeon-runtime --lib --features $features -j 2 -- shared_paper_ service::lifecycle::resume:: recovery::spot_archive:: local_depth:: local_spot_probe:: --test-threads=1
$bin = (Resolve-Path 'plans/2.5.0/work/wave0-r4/controlled-05').Path
$fixture = @('--bin-dir',$bin,'--pg-bin',$pg,'--test-owner',"$bin/test-owner.exe")
foreach ($case in @('approved','worker','gateway')) {
    & $py -X utf8 -B source/tools/check_shared_paper_settled.py @fixture --batch --loss --split --after-no-order $case
    if ($LASTEXITCODE -ne 0) { throw "Shared PAPER failed for $case" }
}
& $py -X utf8 -B source/tools/check_shared_paper_settled.py @fixture --batch --loss --split --first-cut two-inputs-approved --receipt-restart
```

Require the approved case to use the economic revision of the durable no-order receipt. Match the only sale with the simulator trade and unchanged sibling. Each withdrawal must stop at the first order and preserve the earlier receipt, original usage records and tape. The separate in-memory Gateway barrier changes the approval file after queueing but before the writer samples it. Check [the review boundary](docs/adr/0088-shared-paper-first-placement.md) before interpreting these tests.

### Local cash depth and interrupted simulation

Use the variables above. The [inspection check](../plans/2.5.0/harness/check_local_depth.py) passes a byte-pinned request on standard input, checks the effective role and repeats the same query. The two isolated database runs each use a fresh cluster. Run them separately. The ignored Journal child is started by its parent only.

```powershell
cargo +1.100.1 check --offline --locked --manifest-path $manifest -p myrmeon-runtime --lib --bin myrmeon-replay -j 2
cargo +1.100.1 build --offline --locked --manifest-path $manifest -p myrmeon-runtime --bin myrmeon-replay --features $features -j 2
& $py -X utf8 -B plans/2.5.0/harness/check_local_depth.py "$env:CARGO_TARGET_DIR/debug/myrmeon-replay.exe"
cargo +1.100.1 test --offline --locked --manifest-path $manifest -p myrmeon-runtime --lib --features $features -j 2 -- local_depth:: local_spot_probe:: --test-threads=1 --nocapture
& $py -X utf8 -B plans/2.5.0/harness/pg_run.py --jobs 2 --features $features --ignored-lib local_pg_paper_loss
& $py -X utf8 -B plans/2.5.0/harness/pg_run.py --jobs 2 --features $features --ignored-lib local_pg_backtest_loss
```

Compare [the four economic traces](../plans/2.5.0/evidence/engine/spot.md) and both PostgreSQL cuts. The unclaimed observers must retain 80.08 USD twice at sequence 12. Only with the original response and matching history can the recovery harness post the partial through 14 and cancellation through 15. Require zero new simulator orders, unchanged earlier epochs, two cold comparisons and cleanup. The simulator parent, strategy test process and Journal are separate. This does not exercise a product Service restart or a real strategy Worker takeover.

## Native transport measurements

Use the same isolated target as the launcher. Run the [connection fault controls](native/myrmeon-runtime/src/native_http/transport_faults.rs) from the repository root before or after timing. Keep the test executable unchanged during timing.

```powershell
$env:CARGO_TARGET_DIR = (Resolve-Path plans/2.5.0/work).Path + '\settle10'
$env:CARGO_BUILD_BUILD_DIR = $env:CARGO_TARGET_DIR
cargo test --manifest-path source/native/Cargo.toml --features interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures -p myrmeon-runtime --locked --offline -j 1 --lib -- native_http::latency_fixture::faults:: --test-threads=1
```

Check complete and fragmented ticket delivery separately from unsolicited HTTP bytes, expiry and ambiguous replies. A refused first write must send zero request bytes. A possible write must never trigger automatic resubmission.

Use the [loopback latency procedure](../plans/2.5.0/evidence/phase0/transport-pair.md#current-controlled-transport) for the optional four-policy comparison. It uses an ignored test in the controlled Runtime library. Allow five minutes after compilation for actual 60-second intervals. The separate two-order baseline check uses its own pinned inputs.

## Private 2.5.0 controlled integration

### Two pending orders in shared PAPER

Use the existing controlled four-feature PAPER binaries and the matching Runtime library test owner described below. Run from the checkout root with Python assertions enabled. The process test starts its own temporary PostgreSQL server. For the original incremental checkout use its isolated development binary directory and the exact owner path printed by the library test.

```powershell
$py = "..\testpy\Scripts\python.exe"
$probe = "source/tools/check_shared_paper_settled.py"
$bin = "plans/2.5.0/work/settle10/debug"
$owner = "$bin/build/myrmeon-runtime/ce4360a9bae5a8f6/out/myrmeon_runtime-ce4360a9bae5a8f6.exe"
$fixture = @("--bin-dir",$bin,"--pg-bin","D:\myrmeon-pg-win\pgsql\bin","--test-owner",$owner)
& $py -B source/tools/test_paper_pause_witness.py
& $py -B $probe @fixture --batch
& $py -B $probe @fixture --batch --loss
& $py -B $probe @fixture --batch --loss --split --receipt-restart
& $py -B $probe @fixture --batch --prior-mismatch
& $py -B $probe @fixture --batch --first-cut worker
& $py -B $probe @fixture --batch --loss --first-cut sibling
& $py -B $probe @fixture --batch --loss --split --first-cut gateway
& $py -B $probe @fixture --batch --loss --split --first-cut expiry
& $py -B $probe @fixture --batch --loss --split --first-cut callback-state
& $py -B $probe @fixture --batch --loss --split --first-cut published-gateway
& $py -B $probe @fixture --batch --loss --split --first-cut candidate-pending
& $py -B $probe @fixture --batch --loss --split --first-cut candidate-extra
& $py -B $probe @fixture --batch --loss --split --first-cut candidate-receipt
& $py -B $probe @fixture --batch --loss --split --first-cut two-inputs
& $py -B $probe @fixture --batch --loss --split --first-cut two-inputs-approved
& $py -B $probe @fixture --batch --loss --split --first-cut two-inputs-approved --receipt-restart
```

[Process evidence](../plans/2.5.0/evidence/phase5/worker-checkpoint.md#two-pending-orders-in-shared-paper) includes the delivery split, stopped replacements and refusal controls. The split option requires batch and loss. Check PostgreSQL before the first interruption, both ledger allocations and the approval registry. The incremental directory is not a release snapshot.

### Historical Spot ownership after order loss

For [original Service receipts](../plans/2.5.0/evidence/phase3/resource-fence.md#original-service-placement-receipts), use the same controlled `$bin` and `$py` as above. The test directory must support hard links. Include the freshly built four-feature trading service. These checks run private supervised Workers, a loopback peer and separate disposable database clusters.

```powershell
$pg = "D:\myrmeon-pg-win\pgsql\bin"
& $py -X utf8 -B source/tools/check_desk_funding.py $bin $pg --scenario parallel-receipt-cut
& $py -X utf8 -B source/tools/check_desk_funding.py $bin $pg --scenario parallel-receipts
```

The first case stops the original Service after acceptance of the third POST and before response headers. Expect five capital links, two ACKs and four holds totaling 21.021 USDT. The second case tests an earlier four-link copy and a complete import. Expect eight rejections of altered inputs, 18.9189 USDT held through fee confirmation and 10.5105 after the ninth observation. Check the [two-book settlement](../plans/2.5.0/evidence/phase3/resource-fence.md#settlement-after-contract-activation), three operator lease refusals across both commands, zero recovery writes and two exhausted replays per import.

With the four-feature test owner and `$py` and `$fixture` defined above, run the [quarantined Service case](../plans/2.5.0/evidence/phase3/resource-fence.md#quarantined-replacement-service) separately. The command creates a temporary writer, local HTTPS peer, isolated credential profile and disposable PostgreSQL cluster. It deliberately kills its own test processes. Use the library test executable from the matching controlled build.

```powershell
& $py -X utf8 -B source/tools/check_spot_archive_service.py @fixture --faults --interrupt
```

Require a killed six-placement writer, rejection of an altered owner before compilation and six rejected Service starts. Each of 18 committed observations must be interrupted before the Service applies its Journal reply. Expect 21 blocked boots with fresh Journal processes, zero recovery writes, a terminal prefix of 18 and two unchanged final replays. The independent Journal test below instead interrupts the client before it reads the reply.

From the checkout root run the [controlled receipt and history cases](../plans/2.5.0/evidence/phase3/resource-fence.md#historical-spot-ownership-after-order-loss) against the existing isolated test targets. The opt-in PostgreSQL command below selects only the Runtime library. It needs the local PostgreSQL tools and the existing harness environment. The harness creates and removes a disposable loopback database.

```powershell
..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/test_pg_evidence.py
..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/pg_run.py --jobs 1 --features interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures --ignored-lib rv1_pg_origins
```

Require a rejected absent watermark, a verified epoch-one zero and seventeen commits with unread replies. At prefix seven expect two fills on 701, a canceled 702, open 703 and 704 and fees of 0.004 and 0.006 USDT. Require 36.036 USDT held after terminal identification and 26.026 after separate [unfilled cancellation confirmation](../plans/2.5.0/evidence/phase3/resource-fence.md#confirming-unfilled-cancellations). After [posting 701](../plans/2.5.0/evidence/phase3/resource-fence.md#posting-after-order-loss), require 19.99 USDT and 0.1 BTC in A, unchanged siblings, and 20.02 USDT still held. The Journal and Gateway checks do not exercise the desktop.

Continue through [the later batches](../plans/2.5.0/evidence/phase3/resource-fence.md#successive-spot-postings). Require the manual purchase at prefix nine, the open strategy sale at ten and the settled sale at twelve. At this intermediate cut only 704 stays held. Verify the remaining A lot references 9002 and the desk owns its separate 0.1 BTC. The earlier prefix-seven figures describe the intermediate cut.

Advance through [partial terminals](../plans/2.5.0/evidence/phase3/resource-fence.md#partial-terminals-after-order-loss). Require 17 replacements with unread replies, 18 events and 19 streams. After prefix 18 only 704 remains held. Require the six original signed POSTs and no replacement writes. For an exact full page, the separate signed history scanner must recheck the origin even after an empty successor. The missing-tail case must still reach the closing wallet and fail reconciliation. With both fixture features, verify 11 complete 12-request reads plus the additional 702 omission. Change only one digest per refusal and require an unchanged ledger before the positive payment.

### Existing controlled integration procedures

Run from the private checkout with assertions enabled, a Visual Studio x64 developer prompt, the harness Python with pg8000 and disposable PostgreSQL. See [shutdown replies](../plans/2.5.0/evidence/phase1/drain.md#withheld-close-acknowledgement-and-simultaneous-writers) for controlled features and expected D values. Never substitute these binaries for product builds.

```powershell
$bin = "plans/2.5.0/work/integrated-27-window/bin"
$pg = "D:\myrmeon-pg-win\pgsql\bin"
..\testpy\Scripts\python.exe -B source/tools/check_desk_funding.py $bin $pg --scenario grant-switches
..\testpy\Scripts\python.exe -B source/tools/check_desk_funding.py $bin $pg --scenario auto-renew --renewal-boundary two-occurrences
```

For [private Grants](../plans/2.5.0/evidence/phase4/authority.md#explicit-controlled-renewal-watcher) check each independent switch, cold replay and original receipts. The two-occurrence watcher test has short wall-clock deadlines. Check both PostgreSQL intent and confirmation pairs, command identities, unchanged generation and the hard end cap. A timeout is inconclusive.

[Window verification](../plans/2.5.0/evidence/phase7/desktop-reports.md#reopening-a-native-report-in-webview2) requires a custom-protocol debug application with a private identifier, a staged consumer, CPython 3.12 and separate Playwright test dependencies. Run [desktop_window.py](../plans/2.5.0/harness/desktop_window.py) with the consumer directory and `--research`, then the same consumer and `--reopen <sandbox path>`. Check task identity and both fill rows in the second window.

### Shared PAPER and simultaneous orders

From the private checkout root, run [the delayed attribution probe](../plans/2.5.0/evidence/phase3/resource-fence.md#postgresql-commit-without-a-client-acknowledgement) with the local disposable cluster harness. Without a snapshot this selection uses only the incremental checkout library under work/settle10. It does not certify an executable suite.

```powershell
..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/pg_run.py --jobs 1 --features interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures --ignored-lib rc3_pg_attribution
```

Require commits 28 and 30, two Journal restarts, zero new order writes, 30 database events, three stream epochs and cluster teardown. Run the shared PAPER terminal-gap mode without the test owner.

The shared13 commands below describe a historical build. Substitute a matching current snapshot and owner for new runs. The snapshot guard rejects stale sources. Exclude incomplete shared14. With current binaries also run the settlement probe with `--loss --disputed-timeline` to check rejection before any fill posting.

For [shared pause before fill delivery](../plans/2.5.0/evidence/phase5/worker-checkpoint.md#shared-pause-before-fill-delivery) use a pinned four-feature controlled build with its matching library test owner. The first owner holds delivery after SimVenue's write. The first replacement exposes both actual ledgers. The activation owner is ordinary except during the explicit receipt interruption. Two further ordinary owners in that case must stay stopped.

```powershell
$py = "..\testpy\Scripts\python.exe"
$bin = "plans/2.5.0/work/integrated-27-shared13/bin"
$owner = "plans/2.5.0/work/shared-13-test-owner.exe"
$pg = "D:\myrmeon-pg-win\pgsql\bin"
$probe = "source/tools/check_shared_paper_settled.py"
$fixture = @("--bin-dir",$bin,"--pg-bin",$pg,"--test-owner",$owner)
& $py -B $probe @fixture
& $py -B $probe @fixture --loss
& $py -B $probe @fixture --prior-mismatch
& $py -B $probe @fixture --loss --receipt-restart
& $py -B $probe @fixture --loss --replay-terminal --receipt-restart
& $py -B $probe @fixture --loss --disputed-service
& $py -B source/tools/check_shared_paper_resume.py @fixture --mode first-account
& $py -B source/tools/check_shared_paper_resume.py @fixture --mode first-typed
& $py -B source/tools/check_desk_funding.py $bin $pg --scenario parallel-joint
& $py -B source/tools/check_desk_funding.py $bin $pg --scenario parallel-conflict
```

Use `--replay-terminal` only with `--loss`. The probe appends one duplicate after the terminal in each of two private copies. One repeats the occurrence time and the other changes it by one nanosecond. Require SimVenue to exit before READY for the specific closed-order conflict. The clean lane resumes from the untouched tape. For `--disputed-service` the simulator uses the original and the replacement Service sees the disputed copy. Require a blocked recovery, no new fill or terminal in PostgreSQL, the held purchase still open, unchanged approval use and zero sends. This probe ends at that replacement.

For [delayed attribution and earlier history](../plans/2.5.0/evidence/phase3/resource-fence.md#delayed-spot-placement-receipts), select `rc3_`, `rc4_`, `spot_history_scan`, `venue::history`, `paper_terminal`, `shared_paper` and `paper_settlement` in the controlled Runtime library. Select `rc3_placement` for Core with client-range-fixtures. Run each ignored PostgreSQL probe separately in its guarded harness.

For [first typed admission](../plans/2.5.0/evidence/phase5/worker-checkpoint.md#same-boundary-with-a-typed-schedule) require RESUME_FIRST_TRIGGER_CHANGED with both approvals unchanged. The test owner changes only the trigger schedule and derived digest. For [joint settlement](../plans/2.5.0/evidence/phase4/authority.md#joint-settlement-after-two-incomplete-histories) require two separately verified terminals in epoch 5. For the conflict case check each quarantined client. The original ACK remains unchanged through epochs 3 and 4 even though quantities match in epoch 4. Neither restart may write to the synthetic venue. Run desk scenarios separately from heavy builds. A stale book is a refused preview, never a completed test.

Check that the old protocol refuses the held IOC. For both permitted deliveries, require independent receipt, order and fill identities plus the exact pre-fill and final heads. Missing, stale and downgraded evidence must fail before consuming approval. A mismatched first statement must prevent release even when the next statement is correct. A changed first market account must block the first proposal without a new decision. Preserve the originals, including the stopped sibling files. The [history guards](../plans/2.5.0/evidence/phase3/resource-fence.md#opening-wallet-time-and-cumulative-quantity) are selected by the Runtime filters `rc4_` and `spot_history_scan`.

For new controlled builds use [target isolation](../plans/2.5.0/evidence/joined.md#controlled-target-isolation). Retain legacy names below only to identify historical runs. Do not use shared8 or the retired matrix target. A matching manifest alone cannot certify an older shared build. The owner check compiles a separate temporary controlled client. Its normal branch never opens a desktop window.

```powershell
$py = "..\testpy\Scripts\python.exe"
& $py -B plans/2.5.0/harness/test_integrated.py -v
$root = "plans/2.5.0/work/integrated-" + [guid]::NewGuid().ToString("N").Substring(0,8)
& $py -B plans/2.5.0/harness/integrated.py $root build
if ($LASTEXITCODE) { throw "Controlled build failed" }
& $py -B source/tools/check_desk_funding.py "$root/bin" D:\myrmeon-pg-win\pgsql\bin --scenario parallel-external
```

For [the external bid](../plans/2.5.0/evidence/phase4/authority.md#missing-external-bid-and-fee-retention), require exactly three signed POSTs and five read-only replacements. Check the first refused observation, four inventory digests, null usable funds and the retained 20 bps fee floor after the rate returns to 10. Local reservations must stay at 15.76575 USDT.

Use the private Windows checkout. The [integrated harness](../plans/2.5.0/harness/integrated.py) takes a fresh source snapshot for each build and checks all nine controlled executables. Preserve existing snapshots. For another build choose an unused `integrated-*` name under the same private work directory. Use the matching four-feature Runtime library test executable for the four explicit interruption modes. Never run a normal Service in its place.

```powershell
$bin = "plans/2.5.0/work/integrated-27-shared5/bin"
$pg = "D:\myrmeon-pg-win\pgsql\bin"
$py = "..\testpy\Scripts\python.exe"
$pair = "source/tools/check_shared_paper_resume.py"
& $py -B source/tools/test_desk_parallel.py -v
& $py -B source/tools/test_paper_pause_witness.py -v
& $py -B source/tools/check_desk_funding.py $bin $pg --scenario parallel-gtc
& $py -B source/tools/check_shared_pause_boundary.py --bin-dir $bin --pg-bin $pg
foreach ($case in "decision","terminal-gap","sibling-stop","trade") {
    & $py -B $pair --bin-dir $bin --pg-bin $pg --mode $case
    if ($LASTEXITCODE) { throw "Failed shared PAPER case $case" }
}
$TestOwner = "plans/2.5.0/work/shared-05-test-owner.exe"
& $py -B $pair --bin-dir $bin --pg-bin $pg --mode first --test-owner $TestOwner
& $py -B $pair --bin-dir $bin --pg-bin $pg --mode first-worker --test-owner $TestOwner
& $py -B $pair --bin-dir $bin --pg-bin $pg --mode first-sibling --test-owner $TestOwner
& $py -B $pair --bin-dir $bin --pg-bin $pg --mode receipt --test-owner $TestOwner

$bin7 = "plans/2.5.0/work/integrated-27-shared7/bin"
$owner7 = "plans/2.5.0/work/shared-07-test-owner.exe"
& $py -B source/tools/check_desk_funding.py $bin7 $pg --scenario parallel-dual
& $py -B source/tools/check_desk_funding.py $bin7 $pg --scenario parallel-equal --parallel-switches
& $py -B source/tools/check_desk_funding.py $bin7 $pg --scenario parallel-external
& $py -B source/tools/check_shared_paper_inflight.py --bin-dir $bin7 --pg-bin $pg --test-owner $owner7
& $py -B source/tools/check_shared_paper_inflight.py --bin-dir $bin7 --pg-bin $pg --test-owner $owner7 --loss
& $py -B $pair --bin-dir $bin7 --pg-bin $pg --mode first-expiry --test-owner $owner7
& $py -B $pair --bin-dir $bin7 --pg-bin $pg --mode receipt-restart --test-owner $owner7
```

The [GTC probe](../plans/2.5.0/evidence/phase4/authority.md#complementary-gaps-across-restarted-owners) expects three signed POSTs, three concurrent holds, two opposite single-trade omissions, full B retention until one complete response and exactly one settlement per trade. The [history check](../plans/2.5.0/evidence/phase3/resource-fence.md#cross-checking-recent-spot-history) separately exercises recent and forward arrays in the RC4 synthetic account. Do not infer complete venue history from point queries.

The [dual gap](../plans/2.5.0/evidence/phase4/authority.md#two-unknown-gtc-histories) requires two simultaneous unknowns, complementary incomplete trade pages and B settling before A. The [in-flight checks](../plans/2.5.0/evidence/phase5/worker-checkpoint.md#shared-ioc-delivery-after-scoped-stop) hold the second simulated IOC after the venue tape write. Require shared pause refusal, scoped STOP, a 101 USDT hold and either delivery or original owner loss. Check each ledger independently with the instrumented library owner at both restarts. Leave both strategies stopped. For first-expiry hold the first proposal past the common approval expiry with both approvals still present. A run that misses the pre-expiry marker is inconclusive.

Use the [shared9 owner](../plans/2.5.0/evidence/joined.md#shared9-controlled-snapshot) for the two [reviewer changes](../plans/2.5.0/evidence/phase5/worker-checkpoint.md#changing-one-reviewer-before-the-first-decision). Both consumed references must remain present. Require only the selected approval digest to change and no post-pause decision after both replacement owners close.

```powershell
foreach ($mode in "first-worker-change","first-gateway-change") {
    ..\testpy\Scripts\python.exe -B source/tools/check_shared_paper_resume.py --mode $mode --bin-dir plans/2.5.0/work/integrated-27-shared9/bin --test-owner plans/2.5.0/work/shared-09-test-owner.exe --pg-bin D:\myrmeon-pg-win\pgsql\bin
    if ($LASTEXITCODE) { throw "Failed admission case $mode" }
}
```

With `parallel-equal`, the personal order and both strategy bids are each 0.05 BTC at 105. Require three different native order IDs and 15.76575 USDT held. The optional switch matrix opens four independent synthetic accounts. The Task and both contracts remain bounded in all four. Verify each [capital and transport record](../plans/2.5.0/evidence/phase4/authority.md#three-identical-bids). With `receipt-restart`, lose the first resumed sale receipt after settlement and require a replacement Worker to restore it. Stop that Worker. Start two more ordinary Services. Replay the same authorization command and market prefix and supply one fresh depth update to each Service. Require the original launch receipt, both STOPs and zero new postings other than recovery observations. See [post-sale recovery](../plans/2.5.0/evidence/phase5/worker-checkpoint.md#stopped-restarts-after-a-shared-sale).

For `parallel-external` leave all three bids open. The synthetic account adds order 9904 with A's client ID and no matching local installation. First withhold both wallet commission fields and require refusal. Next supply the 10 basis point rates and verify one account-level inventory event. Omit 9904 on the next page. Require the original liability to survive and compare the independently reconstructed projection with the Journal digest. All owners must remain stopped after the initial placements. This case performs no external placement or cancellation.

For [shared authorization](docs/adr/0068-shared-paper-restart.md), begin each case with two managed installations, settled purchases and an explicit sibling STOP. Verify the original approval, a separate Gateway approval, two uses recorded for one command, the first durable decision and unchanged sibling evidence. Expect a missing terminal to prevent launch despite matching balances. After a second sibling STOP and writer loss require both fences at the fourth owner. The sale should produce a single new fill and 299.5 USDT for the target. The sibling keeps 1 BTC and 99 USDT. At first admission, withdraw only Gateway approval, withdraw only Worker approval or change one byte of the stopped sibling checkpoint. Require a new PAUSED_RESUME_BLOCKED record for the target and the exact reason after the hold. After both owners exit, verify the two stream prefixes and query for zero decision, order, fill and transport records in both epochs. The receipt interruption replaces the Worker after the durable sale. See [process results](../plans/2.5.0/evidence/phase5/worker-checkpoint.md#shared-paper-restart-with-two-approvals).

### Additional connected checks

Use the reconciliation snapshot for the withdrawn watcher and funding checks. The installed application must never use fixture binaries.

```powershell
$bin = "plans/2.5.0/work/integrated-27-reconcile/bin"
$pg = "D:\myrmeon-pg-win\pgsql\bin"
$desk = "source/tools/check_desk_funding.py"
..\testpy\Scripts\python.exe -B $desk $bin $pg --scenario grant-mixed
..\testpy\Scripts\python.exe -B $desk $bin $pg --scenario grant-mixed --manual-fill
..\testpy\Scripts\python.exe -B $desk $bin $pg --scenario grant-mixed --manual-fill --manual-restarts
..\testpy\Scripts\python.exe -B $desk $bin $pg --scenario order-overlap
..\testpy\Scripts\python.exe -B $desk $bin $pg --scenario overlap-cut
..\testpy\Scripts\python.exe -B $desk $bin $pg --scenario settlement-cut
..\testpy\Scripts\python.exe -B source/tools/check_shared_pause_boundary.py --bin-dir $bin --pg-bin $pg
..\testpy\Scripts\python.exe -B $desk $bin $pg --scenario extension-workers --concurrent-manual
..\testpy\Scripts\python.exe -B $desk $bin $pg --scenario auto-renew --renewal-boundary cancel-after-receipt
```

The first two commands require four separate switch combinations, each with a single manual order, two funded Tasks, and either a cancelled hold or an attributed IOC fill. The restart variant keeps both Tasks funded, so no principal returns should mask an erroneous balance. The extension variant requires both running Workers to survive a review made before a manual reservation. The watcher case requires the cancelled rule to remain cancelled after receipt reconciliation. See [controlled authority](../plans/2.5.0/evidence/phase4/authority.md).

Both overlap cases require Worker trades 22 and 33 while the manual bid holds 10.1101 USDT. The ordinary case cancels the bid after both fills. The cut case kills the disposable process tree before B receives the response and retains the bid. Check the signed requests, contract pages, balances and durable events after two stopped restarts. The settlement case repeats a manual IOC across all four switch combinations. Require the same PostgreSQL prefix before and after losing the first recovery collector, then one settlement and no further writes. See [Spot interruption evidence](../plans/2.5.0/evidence/phase4/authority.md#spot-interruptions-and-overlapping-orders).

The [shared PAPER check](../plans/2.5.0/evidence/phase5/worker-checkpoint.md#shared-paper-authorization-boundaries) requires two active sessions to retain their original authority after pause refusal. Its second database checks resume refusal after adding a managed name at restart. A third database keeps the lane exclusive and compares the first authorized decision with the uninterrupted baseline. Keep the synthetic approval and native Replay wrapper confined to the disposable fixture.

Use the [database selections](../plans/2.5.0/evidence/joined.md#default-libraries-and-journal-fault-checks) with a dedicated debug target. For the last command, build the matching debug control client first and prepare the [private Tauri window](../plans/2.5.0/evidence/phase7/desktop-reports.md#reopening-a-native-report-in-webview2). Keep the locked Python 3.12 runtime and the separate Playwright test environment available.

```powershell
$env:CARGO_TARGET_DIR = (Resolve-Path plans/2.5.0/work/joined-native).Path
$flags = "interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures"
..\testpy\Scripts\python.exe -B plans/2.5.0/harness/library_pg.py
..\testpy\Scripts\python.exe -B plans/2.5.0/harness/library_pg.py --journal
..\testpy\Scripts\python.exe -B plans/2.5.0/harness/library_pg.py --capacity
..\testpy\Scripts\python.exe -B plans/2.5.0/harness/pg_run.py --jobs 1 --features $flags --ignored-lib x01_pg_replacement_history --x01-window
```

The optional `--x01-refusal-profile plans/2.5.0/work/product-27b` requires the matching [optimized client and inventory](../plans/2.5.0/evidence/phase8/consumers.md#source-identity-and-the-latest-optimized-rerun) in the product target. It adds six negative control queries. The optimized program must reject the private fixture opening with code 2, no returned data and the reviewed-opening diagnostic. Only the controlled client may serve the positive WebView2 reads. See [scope and precise results](../plans/2.5.0/evidence/phase5/order-history.md#independent-review-and-the-product-boundary).

Require two groups of four held readers, independent heads 12 and 18, two [desktop database reads](../plans/2.5.0/evidence/phase5/order-history.md#desktop-queries-against-the-disposable-journal), an unchanged final prefix, window cleanup and cluster removal. To exercise the [two-generation layout](../plans/2.5.0/evidence/phase8/consumers.md#two-desktop-generations-in-webview2), run `selection_window.py` under the isolated 3.12 interpreter with the staged consumer and the completed research sandbox as arguments. Pass both arguments plus the printed private prefix to `selection_refusals.py`. Check normal close, replacement refusal while active, the three distinct refusal messages and exit code 1 for each refused launch.

## Retained Windows consumers

Use the locked Windows CPython 3.12 x64 venv. Run from the private development root. The first three checks target dependency availability, checkout-free imports and deterministic license evidence. The component collector uses the already-generated bundle.

```powershell
python -I -B source/release/runtime/probe_python_dependencies.py source/mcp/requirements.lock.txt
python -I -B plans/2.5.0/harness/retained_consumers.py --strict
python -I -B plans/2.5.0/harness/license_bytes.py --strict
python -I -B source/tools/collect_third_party_licenses.py --root source --check
pwsh -NoProfile -NonInteractive -File plans/2.5.0/harness/desktop_runtime.ps1
python -I -B plans/2.5.0/harness/desktop_diagnostics.py
python -I -B source/desktop/bridge/tests/test_fault_observations.py
python -B source/tools/test_verify_cpu_affinity.py
```

On a Windows host with eligible complete SMT cores, use a new disposable output directory and matching native executables for `python -I -B source/tools/verify_cpu_affinity.py --bin $bins --output $fresh --python $pythonExe --bridge source/desktop/bridge/workbench_bridge.py`. Require a ready and hello exchange, independent mask observation and restoration. From `source/desktop` run `node tests/check_lane_faults.cjs`. Verify real displayed run labels and account controls separately. See [Windows evidence](../plans/2.5.0/evidence/phase8/consumers.md#windows-runtime-retirement).

## Windows selection and recovery controls

From the private development root run each fixture under Windows PowerShell 5.1 and PowerShell 7. Use an isolated temporary directory. These checks create synthetic packages and selectors under `plans/2.5.0/work`. Never pass a product prefix. Require the [phase 8 outcomes](../plans/2.5.0/evidence/phase8/consumers.md#physical-selection).

```powershell
foreach ($hostExe in 'powershell.exe','pwsh.exe') {
    foreach ($probe in 'uninstall_slot','uninstall_action','install_selection','selection_recovery') {
        & $hostExe -NoProfile -NonInteractive -File "plans/2.5.0/harness/$probe.ps1"
        if ($LASTEXITCODE) { throw "$probe failed" }
    }
}
python -B -I plans/2.5.0/harness/upgrade_preview.py
python -B source/desktop/bridge/tests/test_installed_selection.py
```

From `source/mcp` run `python -B -m unittest tests.test_session_entry tests.test_workbench_open tests.test_ai_capabilities`. From `source/desktop/src-tauri` run `cargo test --locked --offline -j1 --lib installed_selection -- --test-threads=1`. For the native process checks run `cargo test --offline --locked -j1 -p myrmeon-platform --lib -- proc:: --test-threads=1` from `source/native`. Verify actual desktop launch, emergency STOP, detached children and release compatibility separately.

## Combined callback and connected desk controls

With matching fixture binaries and disposable PostgreSQL, run the scenarios separately from the private development root. For the callback check repeat with `builtin` and `rust_process` in place of `python`. The peer must refuse each proposed draft, with zero sends through five owner replacements. The desk cases each require one posting after a lost response and a cold retry.

Use the explicit snapshot option below for new controlled runs. See [isolated callback verification](../plans/2.5.0/evidence/phase5/worker-checkpoint.md#isolated-shared11-callback-runs). Require a private capture path under a new rv5-pg directory, the snapshot Worker hash at every check, one contract match, two exclusions, three rejected restored proposals, 34 events and seven streams for the combined fee and handoff case. The default shared directory does not prove the same provenance.

```powershell
..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/pg_run.py --jobs 1 --snapshot plans/2.5.0/work/integrated-27-shared13 --features interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures --ignored-lib rv5_pg_paused --rv5-service --rv5-capture --rv5-contract python --rv5-fee --rv5-handoff
python -B source/tools/check_desk_funding.py $bins $pg --scenario task-addition
python -B source/tools/check_desk_funding.py $bins $pg --scenario revoked-exit
python -B -m unittest discover -s source/desktop/bridge/tests -p "test_funding*.py"
```

Set `$bins` to the matching debug executable directory and `$pg` to the test PostgreSQL binary directory. From `source/desktop` also run `node tests/check_funding_form.cjs`. Check the overview and selected Task independently in an actual window before release.

## Recovered controlled sale and revoked desk

From the checkout root, use the [shared13 controlled snapshot](../plans/2.5.0/evidence/joined.md#shared13-controlled-snapshot) with the four additional library inputs. Use the isolated PostgreSQL harness with its local prerequisites. Run the positive case once, then repeat with one `--rc4-cut` selected from `stop`, `reader`, `gap`, `expiry`, `deficit`, `open-replaced`, `approval` and `revision`. Do not combine these ignored library cases on one database.

```powershell
..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/pg_run.py --jobs 1 --snapshot plans/2.5.0/work/integrated-27-shared13 --features interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures --ignored-lib rc4_pg_independent_sale
```

Require the [peer and Journal results](../plans/2.5.0/evidence/phase3/resource-fence.md#recovered-sale-through-the-first-write), including unchanged A and B identities and holds. From `source/native`, run `cargo test --locked --offline -j 1 -p myrmeon-core --test capital_management -- desk::revoked_exit:: --test-threads=1` for [revocation controls](../plans/2.5.0/evidence/phase4/authority.md#revocation-with-a-sibling-order).

For license inputs use `python -B -I source/tests/test_license_inventory.py -v` and `python -B -I plans/2.5.0/harness/license_bytes.py --strict` from the checkout root. The non-strict mode can demonstrate refusal with incomplete inputs. Only strict mode qualifies a successful regeneration.

**English** · [简体中文](TESTING_CN.md)

## Explicit pause and first admission

From the source root, use a private PostgreSQL installation, a Python environment with the prepared PAPER probe dependencies and one matching set of debug executables. These examples use the default Cargo target directory. Override the paths for an isolated build. The probe creates a disposable lane, test approvals and a temporary database. Never direct it at a running lane.

```powershell
python -B tools/check_managed_paper_pause.py --bin-dir native/target/debug --pg-bin $PgBin --resume
python -B tools/check_managed_paper_pause.py --bin-dir native/target/debug --pg-bin $PgBin --resume-trade
python -B tools/check_managed_paper_pause.py --bin-dir native/target/debug --pg-bin $PgBin --resume-cut first --test-owner $TestOwner
```

Use the Runtime library test executable printed by Cargo for `$TestOwner`. Build it with the same features as the binaries, including `interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures` for the joined checks. The harness copies the library test executable and matching Strategy Worker into a temporary directory. The Windows interruption cases use `revoke`, `approval`, `expiry`, `owner`, `first` and `receipt`. Only the test executable holds these windows. The normal run compares a funded decision before pause with the first resumed decision. The trade variant uses a controlled depth update to sell the original BTC position. Verify one new simulated fill, the next empty decision, the final balance and clean STOP. Verify [the actual observations and exclusions](../plans/2.5.0/evidence/phase5/worker-checkpoint.md#pinned-first-decision).

## Controlled Spot service restarts

Run `..\testpy\Scripts\python.exe -B plans/2.5.0/harness/test_pg_evidence.py -v` to check the [process evidence guard](../plans/2.5.0/evidence/phase3/resource-fence.md#rejecting-an-abnormal-child-exit). RC4 and paused RV5 must have no reported child panic or fatal runtime error. RC4 also requires a single matching result and final event and stream counts of 24 and 1 for cold history, 29 and 2 for a successful independent sale, or 28 and 2 for an interrupted attempt. For independent sales, accept only the exact scenario reason and an explicit owner_exit=0 after the parent validates the final Journal digest. The child waits at the final observation for one acknowledgement byte. The cold-history test still deliberately terminates its blocked owners.

From the private root in the Windows x64 developer shell, use the disposable PostgreSQL harness and the prepared offline dependencies. The harness selects the ignored process test and removes its cluster. Keep the Rust library tests serial.

```powershell
..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/pg_run.py --jobs 1 --features interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures --ignored-lib rc4_pg_cold_history
```

Use the current original-checkout library target for this case. Require a failed first archive match, nine blocked Service owners, unchanged Journal head and no sends. Substitution and changed terminal facts must report an archive conflict. Require 12 ordinary GETs per full traversal, seven for recent disagreement and zero with changed credentials. Each consistent owner repeats the traversal for a paired read, totaling 24 ordinary history GETs, 30 counted GETs and two watch GETs. Preserve the independent archive requirement during the lost-pair test. See [current evidence](../plans/2.5.0/evidence/phase3/resource-fence.md#terminal-ownership-and-archive-continuity).

In the matching third epoch require `counted_gets=20`. The [four counted reads](../plans/2.5.0/evidence/phase3/resource-fence.md#counted-resource-checks-after-restart) exercise a valid resource comparison for C, a replaced bid, changed commission and missing trade. Require refusal when A or B uses the same ETH sale or when C's evidence expires. The other epochs must report zero counted requests. The final Runtime regression uses the same controlled features with `--lib -- clean_restore_ rc4_ rv5_paused_fills_two_replays --test-threads=1 --nocapture`. Run the PostgreSQL opt-in separately as above.

## Offline Gateway writer stress

From the private root with the same joined target and x64 developer environment, run the unpaced version of the ignored writer test. The default when the pacing variable is absent is zero seconds. Use a fresh shell or preserve your existing setting.

```powershell
$previous = $env:MYRMEON_SOAK_SECONDS
try {
    $env:MYRMEON_SOAK_SECONDS = '0'
    cargo test --offline --locked -j 1 --manifest-path source/native/Cargo.toml -p myrmeon-runtime --features interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures --lib -- --ignored execution_writer_soak --test-threads=1 --nocapture
    if ($LASTEXITCODE) { throw 'Offline Gateway test failed' }
} finally {
    $env:MYRMEON_SOAK_SECONDS = $previous
}
```

Expect 300,000 starts, 300,000 handoffs, an ordered sequence and zero in flight. This synthetic transport has no exchange or network latency. The unpaced run measures a fixed event count and gives no extended duration guarantee.

## Controlled Spot order continuity

Use the `rc4_known_orders` Runtime filter with the four controlled features below. Check that order time, status, fee, trade ID and missing trade changes leave both files untouched. A new page boundary alone is accepted. Verify an empty legacy terminal list migrates and an ID-only legacy terminal list fails closed. See [ADR 0069](docs/adr/0069-controlled-spot-terminal-facts.md). The broader `rc4_` selection also checks matching and conflicting signed counted reads with a retained ordinary history. Require the time and commission controls to revoke the prior acquisition and refuse admission without changing either file.

From the private root in the Windows x64 developer shell, use the local joined target. Both fixture features are required for the controlled Spot reader. The tests create synthetic accounts and use local peers.

```powershell
$env:CARGO_TARGET_DIR = Join-Path $PWD 'plans/2.5.0/work/joined-native'
cargo test --offline --locked -j 1 --manifest-path source/native/Cargo.toml -p myrmeon-runtime --features interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures --lib -- rc4_known_orders --test-threads=1 --nocapture
cargo check --offline --locked -j 1 --manifest-path source/native/Cargo.toml -p myrmeon-runtime --lib
```

Check both reader orders after replacing the capital owner. A conflicting ID, a changed known creation time or an inconsistent file pair must block the exception. The child process must load the record without an in-memory digest. Each failure at sync, rename or read-back of either file must leave a parked sale unsent and release its hold once. Confirm the positive counted control still reaches the peer. The two guarded database cases and the offline writer exercise require separate opt-ins. See [results](../plans/2.5.0/evidence/phase3/resource-fence.md#controlled-spot-order-continuity).

## Verified PAPER replacement

From the private root in the Windows x64 developer shell, use the joined target and disposable PostgreSQL environment. The optional flag interrupts only the simulation's managed Worker, once before arming and once after execution. The test verifies process identity, the replacement checkpoint, one simulated IOC and the recovered receipt after a writer restart. The Reader continues between checkpoints. Empty decisions can advance the accepted cursor without placing orders.

```powershell
$manifest = 'source/native/Cargo.toml'
$features = 'interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures'
$env:CARGO_TARGET_DIR = Join-Path $PWD 'plans/2.5.0/work/joined-native'
cargo build --locked --offline -j 1 --manifest-path $manifest -p myrmeon-core --example validate_strategy_manifest
cargo build --locked --offline -j 1 --manifest-path $manifest -p myrmeon-runtime --features $features --bin myrmeon-strategy-worker --bin myrmeon-replay --bin myrmeon-trading-service --bin myrmeon-control --bin myrmeon-reader --bin myrmeon-journal --bin myrmeon-sim-venue
cargo test --locked --offline -j 1 --manifest-path $manifest -p myrmeon-runtime --features $features --lib -- spot_history_scan rc4_ rv5_ gateway:: journal_admission_ worker_checkpoint managed_worker final_boundary catch_up_checkpoint_ durable_worker_tests --test-threads=1 --nocapture
..\testpy\Scripts\python.exe -X utf8 -B source/tools/check_prepared_paper_once.py --bin-dir plans/2.5.0/work/joined-native/debug --pg-bin D:\myrmeon-pg-win\pgsql\bin --replace-worker
```

For [repeated read-only inspection](VALIDATION-2.5.0.md#repeated-clean-paper-attachment) use the same binaries and Windows environment. The harness enables ordinary PAPER writer recovery on a temporary lane, generates local test approvals and stops only its own processes. Keep Python assertions enabled. Expect a sealed Worker exit, three writer replacements, two authenticated attachments and two Worker exits on owner loss. PostgreSQL stays online. In both attached epochs require rejection of a new activation with the old approval. A restart request with the inspection approval must stop at the missing independent account witness. This process denial precedes approval checks. The separate Runtime test `clean_restore_only_cannot_report_execution_readiness` covers both positive recovery messages with ordinary and read-only sessions.

```powershell
..\testpy\Scripts\python.exe -X utf8 -B source/tools/check_prepared_paper_once.py --bin-dir plans/2.5.0/work/joined-native/debug --pg-bin D:\myrmeon-pg-win\pgsql\bin --restore-clean
```

For the simulated callback control, use the same developer shell and variables. The focused selection includes the separately guarded cold history case, which Cargo skips here. The [paired fill check](../plans/2.5.0/evidence/phase5/worker-checkpoint.md#read-only-callback-isolation) inspects the queued event and simulated Journal.

```powershell
cargo test --locked --offline -j 1 --manifest-path $manifest -p myrmeon-runtime --features $features --lib -- lifecycle::tests:: catch_up_checkpoint_ managed_worker final_boundary durable_worker_tests worker_checkpoint cross_service_clean_restore rc4_books rv5_paused_fills --test-threads=1 --nocapture
```

For separate cross-Service evidence run the capture command below. See [results and limitations](VALIDATION-2.5.0.md#verified-paper-replacement).

## Deterministic PAPER fault windows

Run the build commands above in the same shell. These four checks need the Runtime library test executable. The harness copies that executable and the ordinary Worker into a temporary directory to preserve the Service's sibling lookup. It starts a fresh local PostgreSQL database for each run.

```powershell
$artifacts = cargo test --offline --locked -j 1 --manifest-path $manifest -p myrmeon-runtime --lib --features $features --no-run --message-format=json
if ($LASTEXITCODE) { throw 'Runtime test build failed' }
$owner = $artifacts | Where-Object { $_.StartsWith('{') } | ForEach-Object { $_ | ConvertFrom-Json } |
    Where-Object { $_.reason -eq 'compiler-artifact' -and $_.target.name -eq 'myrmeon_runtime' -and $_.profile.test -and $_.executable } |
    Select-Object -ExpandProperty executable
if (@($owner).Count -ne 1 -or !(Test-Path -LiteralPath $owner)) { throw 'Expected one Runtime test executable' }
foreach ($case in 'revoke', 'expiry', 'receipt', 'owner') {
    ..\testpy\Scripts\python.exe -X utf8 -B source/tools/check_prepared_paper_once.py --bin-dir plans/2.5.0/work/joined-native/debug --pg-bin D:\myrmeon-pg-win\pgsql\bin --test-owner $owner --recovery-cut $case
    if ($LASTEXITCODE) { throw "PAPER recovery cut failed for $case" }
}
```

Require a matching `CATCH_UP_AUTHORITY_LOST` rejection at verified generation zero after the scoped STOP. For expiry, use the fixture's shortened PAPER delegation. Require the same replacement PID on both sides of expiry without any STOP while the verified result is withheld. Require the same rejection, blocked recovery with no ready session, denied arming, zero Gateway sends and an empty tape. For the receipt case require an independent committed Journal read before terminating the identified Worker, then an equivalent restore across the held input with the same last accepted key. Require one simulated execution, unchanged receipt and tape and no duplicate Journal entries after the ordinary Service restarts. The owner case holds the same receipt while terminating the test Service. Require automatic Worker exit, a private checkpoint behind the held input and two distinct ordinary writer restarts. Count one installation, one writer start and one handoff across all epochs. On restart two, require the Reader to advance the market sequence before checking for an inactive strategy, no Worker PID and zero additional Gateway sends. PostgreSQL remains online. The [fault hooks](native/myrmeon-runtime/src/service/paper_recovery_cuts.rs) exist only in the library test build. See [run records](../plans/2.5.0/evidence/phase5/worker-checkpoint.md#deterministic-paper-fault-windows).

## Independent sale and paused Worker checks

Use a Windows x64 developer shell from the private checkout root, with the offline dependency cache, isolated test Python environment and local PostgreSQL binaries described below. Run serially. The guarded harness looks for freshly built executables in the joined target and creates and removes its own loopback cluster.

```powershell
$manifest = 'source/native/Cargo.toml'
$features = 'interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures'
$env:CARGO_TARGET_DIR = Join-Path $PWD 'plans/2.5.0/work/joined-native'
cargo test --locked --offline -j 1 --manifest-path $manifest -p myrmeon-core --lib --test personal_request --test account_observations --test capital_management -- --test-threads=1
cargo build --locked --offline -j 1 --manifest-path $manifest -p myrmeon-runtime --features $features --bin myrmeon-strategy-worker --bin myrmeon-replay
cargo test --locked --offline -j 1 --manifest-path $manifest -p myrmeon-runtime --features $features --lib -- spot_history_scan rc4_ rv5_ gateway:: journal_admission_ worker_checkpoint managed_worker final_boundary --test-threads=1 --nocapture
..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/pg_run.py --jobs 1 --features $features --ignored-lib rv5_pg_paused
..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/pg_run.py --jobs 1 --features $features --ignored-lib rv5_pg_paused --rv5-service
..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/pg_run.py --jobs 1 --features $features --ignored-lib rv5_pg_paused --rv5-service --rv5-handoff
..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/pg_run.py --jobs 1 --features $features --ignored-lib rv5_pg_paused --rv5-service --rv5-fee
..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/pg_run.py --jobs 1 --features $features --ignored-lib rv5_pg_paused --rv5-service --rv5-capture
..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/pg_run.py --jobs 1 --features $features --ignored-lib rv5_pg_paused --rv5-service --rv5-capture --rv5-contract python --rv5-fee
..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/pg_run.py --jobs 1 --features $features --ignored-lib rv5_pg_paused --rv5-service --rv5-capture --rv5-contract rust_process --rv5-handoff
..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/pg_run.py --jobs 1 --features $features --ignored-lib x01_pg_replacement_history
```

The Runtime filter includes the [13 signed-history cases](../plans/2.5.0/evidence/phase3/resource-fence.md#signed-spot-history) plus five scanner and ten [ordinary array cases including pagination](../plans/2.5.0/evidence/phase3/resource-fence.md#signed-pagination). In the [Service variant](../plans/2.5.0/evidence/phase5/worker-checkpoint.md#trading-service-process-recovery) require three distinct owner processes, matching snapshots at 24 and 27, three `RV5_PEER` results with zero observed bytes, and a reverified boundary at 31. Both PostgreSQL variants must print `RV5_FRESH` for each SDK with six restored paths, one new input, an unchanged accepted cursor, seven duplicate refusals and `PG_CLEANUP stopped=true removed=true`. Verify the two origins separately.

| Option | Pause checkpoint | Required first draft |
| --- | --- | --- |
| `--rv5-service` | Prior trade 900, 11 observations, book 1, accepted cursor 17. Reject five modified origins per SDK. | Book 2, cursor 17, eight stale refusals per SDK. |
| No Service option | Empty image, zero input and accepted cursors. Restart the Journal twice. | Book 1, cursor zero, seven stale refusals per SDK. |

The Core selection includes five [late Spot fee regressions](native/myrmeon-core/tests/account_observations/late_spot_fee.rs). Check both orders of a malformed duplicate, an early cutoff, a reused ID, wrong fee evidence and exact redelivery after replay. In each Service run require `RV5_COMPONENT anchor` at 23 before the first owner starts, `first` at 27 and `handoff` at 29 or 31 for the fee case. Require `RV5_BUILTIN` with EMA samples 1 and 2, zero callbacks, accepted cursor 17 and ten rejected controls. Only the two external SDKs are parked during the handoff.

The [order continuity cases](../plans/2.5.0/evidence/phase3/resource-fence.md#order-identity-across-refreshes) cover both reader orders and a failed refresh. Require matching order IDs regardless of list order and check creation time against the first observed update. A refusal must leave the recording peer at three requests.

Add `--rv5-capture` only to a Service run. The [managed PAPER case](../plans/2.5.0/evidence/phase5/worker-checkpoint.md#managed-paper-checkpoints) requires three `RV5_CAPTURE` markers before the first owner. Require three new Worker processes and `RV5_RESTORE` markers after the reference decision. Check equivalent restore and the intermediate file while input 2 waits in the Worker queue. Require silence before verification, then a matching proposal and a clean file after rejection. All three retain accepted cursor 17. The ordinary Worker communicates with a synthetic owner. Require zero venue writes throughout.

Select one original Worker with `--rv5-contract` during capture. The default is `builtin`. The commands above select the Python and Rust artifacts for the fee and handoff variants. The activation records the manifest and program before any order is seeded. Check the `RV5_CONTRACT` line for one match and two exclusions after the final owner read. All three Workers are still comparison processes. No proposal has execution authority.

Use `--rv5-service --rv5-fee` separately from the handoff interruption. Expect a fourth owner, the `RV5_FEE` marker for trade 902, one confirmation, no duplicate debit or observation and restoration at 29. Require the final account read at 33 and four monitored peers. The fee was included in the original fill.

The extra `--rv5-handoff` option requires `--rv5-service`. Require a fourth owner PID and zero-byte monitor, the `RV5_HANDOFF` marker after the first batch and before handoff publication, and restoration at 29 while both Worker processes are waiting to save. The fourth owner must reproduce the previous ledger and suffix from the authenticated Journal.

For both origins require fills 901, 902 and 903 exactly once in committed state and a single draft of 0.0524693 BTC at 101. Neither the initial no-order evaluation nor the first post-pause draft may submit a decision.

Check [the fourth receipt and first-write controls](../plans/2.5.0/evidence/phase3/resource-fence.md#independent-sale-under-ambiguity). Require both SDK results and successful cleanup for [paused observations](../plans/2.5.0/evidence/phase5/worker-checkpoint.md#external-worker-interruptions). A Rust library test alone omits the external Worker checks. The disposable SDK build uses the [example lockfile](examples/custom-strategy/process/Cargo.lock) with the temporary package name. Keep external trading and live credentials out of these runs.

## Focused 2.5.0 recovery and replay checks

From the private checkout root use the same offline toolchain and test environment as the joined checks below. Keep these runs serial. The [paused fill selection](../plans/2.5.0/evidence/phase5/worker-checkpoint.md#paused-fill-selection) uses simulated Journal acknowledgments. A passing select does not establish Worker callback durability. The [scheduled execution checks](../plans/2.5.0/evidence/phase6/replay.md) include the two replay front ends. Compare principal and fees by order across depth splits.

```powershell
$manifest = 'source/native/Cargo.toml'
$features = 'interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures'
cargo test --offline --locked -j 1 --manifest-path $manifest -p myrmeon-core --lib -- client_ranges::inventory_ simulation::spot_rounding_tests:: --test-threads=1
if ($LASTEXITCODE) { throw 'Core inventory or rounding check failed' }
cargo test --offline --locked -j 1 --manifest-path $manifest -p myrmeon-runtime --features $features --lib -- rv5_paused_fills_two_replays rc4_ f1_ b1_empty_spot --test-threads=1
if ($LASTEXITCODE) { throw 'Controlled recovery check failed' }
cargo test --offline --locked -j 1 --manifest-path $manifest -p myrmeon-runtime --features $features --test replay_scheduled_execution -- --test-threads=1
if ($LASTEXITCODE) { throw 'Scheduled execution check failed' }
```

## Joined 2.5.0 checks

Run from the private repository root in an x64 MSVC developer environment with a dedicated target for the current tree. Use an isolated temp and data root, clear inherited account and database variables and use the prepared test Python environment.

```powershell
$env:CARGO_TARGET_DIR = Join-Path $PWD 'plans/2.5.0/work/joined-native'
..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/joined_native.py core
..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/join_python.py
..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/joined_native.py runtime
..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/joined_native.py gateway
..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/library_pg.py --capacity
```

For the lost cancellation and placement controls, use the same shell and isolated database installation. The harness creates a disposable loopback cluster and kills its own child writers after observing peer receipts.

```powershell
..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/pg_run.py --jobs 1 --features interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures --filter venue_tail:: recovery_crash_pg
```

The `venue_tail::` group includes the [five strategy Service cases](../plans/2.5.0/evidence/phase2/cancel-tail.md#strategy-service-restarts). Use `--filter rc5_service_` for those cases alone. Require a LIVE_PG marker per case and verify both recovery epochs, peer writes and teardown. A skipped test without the database is insufficient. The older missing-placement control passes when it reproduces the legacy collision.

For the [Service's own writer](tools/check_strategy_writer_recovery.py), use the four-feature executable set built by the preceding PostgreSQL command. The script launches a supervised Journal, Service, Worker and synthetic TLS peer. The missing cancellation and first-event cases select a [controlled test Worker](native/myrmeon-runtime/examples/rc5_strategy_cancel.rs) for the initial proposal only. They restore the reviewed graph Worker on both restarts. The harness terminates the fixture tree at peer receipt. Cases with stalled inserts lock the private table and can cancel a blocked backend in that disposable database. Run the builds and individual cases sequentially. Use the private checkout root with the isolated test Python. Leave assertions enabled. Adjust the PostgreSQL binary directory to the prepared local installation.

```powershell
$bin = (Resolve-Path 'plans/2.5.0/work/joined-native/debug').Path
$pg = 'D:\myrmeon-pg-win\pgsql\bin'
$env:PATH = "$pg;$env:PATH"
$features = 'interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures'
$env:CARGO_TARGET_DIR = (Resolve-Path 'plans/2.5.0/work/joined-native').Path
cargo build --manifest-path source/native/Cargo.toml --offline --locked -j 1 -p myrmeon-runtime --features $features --example rc5_strategy_cancel
if ($LASTEXITCODE -ne 0) { throw "Recovery test Worker build failed" }
foreach ($test in 'b1_pg_empty_spot_predecessor','x01_pg_replacement_history') {
    ..\testpy\Scripts\python.exe -X utf8 -B plans/2.5.0/harness/pg_run.py --jobs 1 --features $features --ignored-lib $test
    if ($LASTEXITCODE -ne 0) { throw "PostgreSQL check failed for $test" }
}
$cases = 'post-open','post-canceled','post-gap','post-gap-gone','canceled','open','missing','trade-gap',
         'post-conflict','post-duplicate','post-malformed','post-count','post-transient','post-side',
         'post-cumulative','post-uid','post-wallet-timeout',
         'mixed-open','mixed-alias','mixed-gone','strategy-open','strategy-missing','strategy-trade-gap',
         'strategy-canceled','post-empty','post-empty-gone'
foreach ($case in $cases) {
    ..\testpy\Scripts\python.exe -X utf8 -B source/tools/check_strategy_writer_recovery.py $bin $pg --scenario $case
    if ($LASTEXITCODE -ne 0) { throw "Service writer case failed for $case" }
}
```

Require two distinct cold recovery epochs, exact closed prefixes, signed reads only after interruption, unchanged write counts and one cleanup marker per [scenario](../plans/2.5.0/evidence/phase2/cancel-tail.md#service-writer-interruption). A refused witness leaves external evidence required. A timeout before the page must preserve independently verified order monitoring. Inspect the recovery diagnostics and the durable Journal independently of the boot flag.

For the paired Runtime library checks use the same features and `--lib -- binance:: recovery:: history:: cancel_ownership_tests:: rc4_ e3_ b1_ --test-threads=1 --nocapture`. The in-memory replacement test uses simulated acknowledgments. The opt-in database test appends the controlled events to a real Journal. Require the LIVE_PG marker, native and bridge comparisons and cleanup. Confirm a changed digest across different cuts even for an unchanged row. The B1 database check exercises the event envelope and the empty predecessor separately from economic replay. The [first-event scenario](../plans/2.5.0/evidence/phase2/cancel-tail.md#first-event-spot-quarantine) requires a prior zero watermark, one account observation, no strategy attribution and two blocked restarts.

In the same isolated shell run the following from the private repository root. The [inventory test](native/myrmeon-core/src/spot_inventory_tests.rs) checks per-order fee shortfalls and historical replay. Compare scoped totals and original revisions in the [history evidence](../plans/2.5.0/evidence/phase5/order-history.md).

```powershell
cargo test --manifest-path source/native/Cargo.toml --offline --locked -j 1 -p myrmeon-core --lib --test personal_request -- --test-threads=1
cargo test --manifest-path source/native/Cargo.toml --offline --locked -j 1 -p myrmeon-runtime --features interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures --lib -- history:: e3_ rc4_ w3_ b1_ v09_stop_cancel_ --test-threads=1 --nocapture
..\testpy\Scripts\python.exe -X utf8 -B source/tests/test_desktop_funding.py
..\testpy\Scripts\python.exe -X utf8 -B source/desktop/bridge/tests/test_operator_history.py
```

From `source/desktop`, run `node tests/check_order_history.mjs`, `node tests/check_contract_labels.mjs` and the Chromium STOP fixture below. Set `CHROMIUM_PATH` to the local headless shell when the default browser is absent. Verify the incomplete-page warning and restart using the original receipt.

For the [manual Spot crash test](tools/check_owner_cancel_recovery.py), use the same isolated shell, the controlled build of Supervisor, Service, Journal, Reader, Control, Replay and Worker with the four features above, and a PostgreSQL bin directory on PATH. From `source`, run `python -B tools/check_owner_cancel_recovery.py BIN_DIR PG_BIN --scenario canceled`. Repeat serially with `open`, `missing`, `trade-gap`, `post-open` and `post-canceled`. Use absolute directory arguments. The harness terminates only its own Windows test trees. Require the [observed order and recovery sequences](../plans/2.5.0/evidence/phase2/cancel-tail.md#manual-spot-owner-restarts), no extra signed writes and no release on incomplete evidence. The joined Runtime selection also requires the [paired checkpoint checks](../plans/2.5.0/evidence/phase5/worker-checkpoint.md) and [external bid](../plans/2.5.0/evidence/phase3/resource-fence.md#one-external-bid).

For the G1 and G5 checks, require the controlled catalogue, late ACK, full outbox, competing consent, fill and cross-language markers. The [Python extension adapter](native/myrmeon-runtime/tests/extension_review.py) accepts an in-memory owner projection and checks the original receipt against both financial revisions. Run `node tests/check_funding_form.cjs` and `node node_modules/typescript/bin/tsc --noEmit` from `source/desktop` for form rendering and type checking. These checks do not operate an installed desktop.

For the cross-language G2 test the harness sets `MYRMEON_TEST_PYTHON` to the same test interpreter. [The offline adapter](native/myrmeon-runtime/tests/replacement_review.py) reads a synthetic native STATUS document from standard input and returns the digest computed by the production bridge. The Rust test checks the digest and attempts the same replacement before and after one contract closes. Check the named G2 marker. A standalone run without the interpreter cannot establish this result.

The Gateway suite leaves the separate observer case ignored. Pass the absolute test executable path printed by this run and a fresh output directory under `plans/2.5.0/work` to [verify_gateway_partial_stop.py](tools/verify_gateway_partial_stop.py) as its two positional arguments. Check the frame prefix, post-ACK body length, unrelated delivery, reservation and test binary digest in `result.json`.

Check [the five cuts](../plans/2.5.0/evidence/phase2/cancel-tail.md), the retained legacy collision and cleanup separately. The joined suites also cover the [resource controls](../plans/2.5.0/evidence/phase3/resource-fence.md), [grant and receipt checks](../plans/2.5.0/evidence/phase4/authority.md) and [scoped STOP](../plans/2.5.0/evidence/phase5/scoped-stop.md). A reproduction of the old collision is expected to pass its test while keeping release blocked.

The guarded Python command covers desk, funding and personal policy. The capacity harness creates and removes its own PostgreSQL cluster and selects the controlled Runtime features. Check the named fixtures, skip diagnostics and cleanup marker. See the [joined log](../plans/2.5.0/evidence/joined.md) for scope, failed attempts and retests. A backend test cannot verify a packaged desktop interaction.

## Strategy recovery and contract evidence

Use the same isolated test interpreter and the joined build directory. From `source/native`, run `cargo test --offline --locked -j 1 -p myrmeon-runtime --test adaptive_strategy --test depth_quality_recovery --features interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures -- --test-threads=1`. Include both the mismatched repair and the valid sibling repair. The Core selection includes five [mixed spread comparisons](../plans/2.5.0/evidence/phase7/strategy-state.md). The Runtime selection sets `MYRMEON_TEST_PYTHON` and requires the native [STOP adapter](native/myrmeon-runtime/tests/strategy_stop_receipt.py), [trace reader](native/myrmeon-runtime/tests/paper_trace_page.py) and Worker identity checks.

From `source/mcp`, run these synthetic selections with the prepared interpreter. The first test file uses temporary PAPER registries and trace files. The staging tests use temporary methods and candidate folders.

```powershell
python -X utf8 -B -m unittest discover -s tests -p test_paper_trace.py -v
python -X utf8 -B -m unittest discover -s tests -p test_candidate_staging.py -v
python -X utf8 -B -m unittest discover -s tests -p test_session_entry.py -k existing_workspace_and_reviewer_rollback -v
```

From `source/desktop`, run `node tests/check_strategy_stop.mjs` with Playwright Core and its local Chromium available. Set `PLAYWRIGHT_CORE` if the module is outside normal resolution. Run `node node_modules/typescript/bin/tsc --noEmit`. The [STOP fixture](../plans/2.5.0/evidence/phase5/desktop-evidence.md) uses intercepted IPC. Separately verify the actual installed inspector with an unavailable Service, an outstanding order and a changed registration.

## Callbacks and experimental learning

In an x64 MSVC developer shell from the repository root, set a private target as above. Keep the legacy pin discrepancy visible in [validation](VALIDATION-2.5.0.md). The focused command excludes that single unresolved assertion and includes the frozen Windows continuation control.

```powershell
Push-Location source/native
cargo test --offline --locked -j 1 -p myrmeon-core --features candle --lib -- strategy::candle_learning::tests:: s03_only_the_sdk_block --skip round9_final_async_checkpoint_v3_roundtrip_rejects_v2_and_keeps_old_bytes --test-threads=1
cargo test --offline --locked -j 1 -p myrmeon-runtime --features candle --test mc_worker_e2e -- ordered_model_adoption:: --nocapture --test-threads=1
cargo test --offline --locked -j 1 -p myrmeon-runtime --test mc_worker_e2e -- ordered_model_adoption:: --nocapture --test-threads=1
Pop-Location
```

Compare the EMA checkpoint and ordered proposal digests from both builds. Repeat the `ordinary_ema_restores_without_learning_or_adoption` filter for timing comparisons. These are local synthetic CPU checks. See [scope and results](../plans/2.5.0/evidence/phase7/callbacks-and-refits.md).

The Python and Rust fixtures require the test Python interpreter and the external Rust SDK example. Build the latter offline in an isolated copy of `source/tools/research/rust-strategy` with `cargo build --offline -j 1 --example economic_callback`. The local check seeded that copy with the workspace lock for cached versions. Set `MYRMEON_TEST_ECONOMIC_CALLBACK` to the resulting executable and `MYRMEON_TEST_PYTHON` to the absolute interpreter path. From `source/native` run the following selection.

```powershell
cargo test --offline --locked -j 1 -p myrmeon-runtime --lib --features interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures -- python_worker::economic_callback:: --ignored --test-threads=1
```

Run `python -X utf8 -B -m unittest discover -s tests -p test_experimental_learning.py -v` from `source/mcp`. Run `node tests/check_contract_labels.mjs` and the strategy STOP check above from `source/desktop`. Set `CHROMIUM_PATH` to a compatible local executable when the Playwright default is unavailable.

## Research report checks

Use the matching private checkout, the test environment and isolated temporary data. Start at the private repository root. The renderer needs existing desktop dependencies and the path to a locally installed Chromium browser. The script uses a new temporary profile and synthetic IPC. It does not start Tauri.

```powershell
$python = (Resolve-Path ..\testpy\Scripts\python.exe).Path
Push-Location source\desktop
& $python -X utf8 -B tests\verify_registrations.py
& $python -X utf8 -B tests\verify_report_links.py
node tests/check_report_links.mjs
node tests/check_report_view.mjs 'C:\Program Files\Google\Chrome\Application\chrome.exe'
node tests/check_report_view.mjs 'C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe'
foreach ($name in 'report_revisions','experiments','result_coverage','prediction_coverage') {
    & $python -X utf8 -B -m unittest discover -s bridge/tests -p "test_$name.py"
}
Pop-Location
Push-Location source\mcp
& $python -X utf8 -B -m unittest discover -s tests -p test_report_proof.py
& $python -X utf8 -B -m unittest discover -s tests -p test_outcome_semantics.py
& $python -X utf8 -B -m unittest discover -s tests -p test_research_experiments.py -k test_cursor_ties_more_than_fifty_and_filters
Pop-Location
$previous = $env:PYTHONPATH
$env:PYTHONPATH = (Resolve-Path source\mcp).Path
Push-Location source\ui
try {
    & $python -X utf8 -B -m unittest discover -s tests -p test_report_identity.py
} finally {
    Pop-Location
    $env:PYTHONPATH = $previous
}
```

Use a dedicated target for `source/desktop/src-tauri` and run `cargo test --offline --locked -j 1 --lib -- --test-threads=1` from that directory in an x64 MSVC environment. From `source/desktop` run `node node_modules/typescript/bin/tsc --noEmit` and direct Vite to a new isolated output path. Check for unexpected maps. The [report record](../plans/2.5.0/evidence/phase7/desktop-reports.md) distinguishes browser interactions from required Windows clipboard, native picker, cancellation and packaged-host checks.

## Isolation across source copies

Use a separate Cargo target directory for each isolated copy of the native workspace. Confirm that the expected test names occur in the log and that each selected binary reports a final result. A shared target once executed an obsolete capital-management test binary with stale source line numbers. A dedicated target included the new managed approval case and passed all seven selected integration cases. See [cancellation evidence](VALIDATION-2.5.0.md#cancellation-evidence).

## Scoped recovery checks

From `native` in an x64 developer shell with offline dependencies run the focused selection below. From the source root, set the Python module path to `mcp` and `release/runtime` and use isolated profile, state and data directories for the two unittest commands.

```powershell
cargo test --offline --locked -j 2 -p myrmeon-runtime --lib --features interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures -- recovery::tests::account_witness recovery_proof_survives narrow_scope_requires liability_recovers_without liability_blocks
Set-Location ..
python -B -m unittest discover -s mcp/tests -p test_session_entry.py
python -B -m unittest discover -s desktop/bridge/tests -p test_account_registration.py
```

Independently test two actual Service restarts against an isolated Journal and venue. Compare the writer, basis, correction end, durable prefix and original POST count at direct confirmation and after a delayed ACK. Change formatting and remove a pinned file in separate runs. Both must stay blocked. See [validation](VALIDATION-2.5.0.md#account-recovery-evidence).

### Verified native evidence

Use only disposable accounts and loopback peers. From `native` in the same shell, supply the controlled Python interpreter and temporary data root as described below. The standalone filters do not exercise Service restart.

```powershell
cargo test --locked --offline -j 2 -p myrmeon-runtime --lib --features interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures -- prediction_registry recovery::tests::native_open recovery::tests::account_witness recovery_progress_rejects binance::tests::spot_recovery polymarket::transport::identity_tests --test-threads=2
cargo test --locked --offline -j 2 -p myrmeon-core --lib -- client_ranges::inventory_ rv1_unaliased
```

With the [test-only identity fault controls](native/myrmeon-runtime/src/polymarket/identity_tests.rs), check all 24 explicit BUY and SELL save failures across GTC, GTD, FAK and FOK. No placement may reach its first write. A retained candidate and HTTP 404 cannot prove acceptance or a terminal. Keep the implicit budget FAK control free of synchronous identity saves. Allowance checks are disabled in this isolated persistence selection.

With the disposable PostgreSQL settings below, run the account cut test separately. Require a live PostgreSQL trace, a fresh database and the signed peer counts. Compare the holdings on replay and after compact restore. Never use a production data root.

```powershell
cargo test --locked --offline -j 2 -p myrmeon-runtime --features capital-controlled-fixtures,polymarket-native,client-range-fixtures --test recovery_crash_pg inventory_multi -- --nocapture --test-threads=1
```

On a separate synthetic GTC lane, stop the test process after the original POST but before the response. Withhold lookup through startup. Then supply the original OPEN, or a partial fill and terminal. Check the same writer, no extra send, one acknowledgement, durable correction and stopped gateway. Restart again. Test a cutoff before the first order, wrong account and incomplete coverage before repeating an unchanged successful statement. Compare the two time fields in [lane operations](docs/lane-operations.md#stop-drain-and-retain-evidence).

### Native terminal and partial-order checks

Run in the isolated x64 developer shell from `native`. These library tests use synthetic orders and loopback transports. Keep all production account and endpoint variables out of the test environment.

```powershell
cargo test --locked --offline -j 1 -p myrmeon-core --lib -- a6_ a7_ --test-threads=1
cargo test --locked --offline -j 2 -p myrmeon-runtime --lib --features interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures -- terminal_checks:: binance::tests::list_checks:: binance::tests::rejection_tests:: interrupted_partial_ resumed_spot_ cold_trigger_handoff interrupted_bound_ polymarket::transport::refusal_tests:: polymarket::transport::h1_tests:: --test-threads=1
```

Run `controlled_pg_terminal_correction_cuts` separately with the disposable `interval_test` loopback database and test PG variables. This ignored test seeds committed prefixes. A normal pass skips it. Verify one new fill across each prefix and its correction, then one retained marker for the conflict. For lists fail one leg, recheck a sibling three times and hold the last execution at the funded total until all children settle. For rejection compare the original signed order, an untriggered parent and a triggered child. A trigger or a missing field cannot establish zero execution. Fail a page or receipt after observing two executed units. Present a stale cancellation for one, then the two original receipts. Only the missing execution may post. For a missing native order ID also retain the finalized transaction that established the binding.

Require one posting for the missing 0.5, the same order and fee across replay, and retained settlement restrictions when expiry contradicts cancellation. Compare full and compact images. Check both directions of reader compatibility separately. A partial order that reaches its full size during a stale LIVE response can post its verified executions. It cannot issue a new OPEN correction at full size. Preserve the original Retry-After and stale-observation checks. See [terminal evidence](VALIDATION-2.5.0.md#terminal-evidence).

### Capacity checks

Use an isolated x64 developer shell from `native`. The first selection uses synthetic mappings. The final command requires a dedicated disposable loopback PostgreSQL database and all five PG variables described below. The test creates synthetic Journal rows and leaves them for the fixture owner to remove with the cluster. Run only in that disposable environment.

```powershell
cargo test --locked --offline -j 2 -p myrmeon-runtime --lib --features interval,polymarket-native,capital-controlled-fixtures,client-range-fixtures -- prediction_registry::capacity --test-threads=1 --nocapture
cargo test --locked --offline -j 2 -p myrmeon-core --lib -- recovery_obligations_cover_residuals_pending_and_images performance_order_index_retains_incomplete_terminal_unknown_and_pending
cargo test --locked --offline -j 2 -p myrmeon-runtime --lib -- --ignored --test-threads=1 --nocapture controlled_pg_paged_full_replay
```

Require the `LIVE_PG B4 checks` trace for the 3,500-event case. Check replayed state, unresolved sets and authority against the control. A count guard alone cannot demonstrate full-scale replay. See [validation](VALIDATION-2.5.0.md#recovery-capacity).

## 2.5 development controls

Run [the missing-order controls](native/myrmeon-runtime/tests/support/venue_tail.rs) with an empty disposable PostgreSQL database, loopback only, Rust 1.100.1 and Python 3. Set all five `MYRMEON_TEST_PG_` variables listed in [the parent suite](native/myrmeon-runtime/tests/recovery_crash_pg.rs) and point `MYRMEON_TEST_PYTHON` to the test interpreter. From `native` run the following in an x64 developer shell.

```powershell
cargo test --locked --offline -p myrmeon-runtime --features capital-controlled-fixtures,polymarket-native --test recovery_crash_pg venue_tail -- --test-threads=1 --nocapture
```

Require both `LIVE_PG` cases and authenticated peer counts. A missing port skips PostgreSQL work. The legacy lost-tail case can print `B1 GAP` with a successful test exit. This is a characterization test. Compare the durable prefix, surviving hold, missing order, next ordinal and actual wire counts on both restores with [the validation record](VALIDATION-2.5.0.md). Keep controlled features and generated fixture profiles out of delivered binaries.

Run the following separately. The second command requires the same disposable database and an actual `LIVE_PG` execution. The allocator and closure marker are controlled fixtures. The last two commands check Reader behavior without a venue account.

```powershell
cargo test --locked --offline -p myrmeon-core --test legacy_manual_240 --test personal_request
cargo test --locked --offline -p myrmeon-runtime --features capital-controlled-fixtures,polymarket-native,client-range-fixtures --test recovery_crash_pg reserved_gtc -- --test-threads=1 --nocapture
cargo test --locked --offline -p myrmeon-runtime --features interval,polymarket-native --lib phase6_
cargo test --locked --offline -p myrmeon-runtime --features interval,polymarket-native --test r1_public_adapter real_reader_public_ws_fixture_e2e_reports_controlled_transport
```

To exercise the [unassigned Spot branch](native/myrmeon-runtime/tests/support/external_spot_pg.rs), use the same disposable PG fixture and change the second command's filter from `reserved_gtc` to `rv1_external`. Require the controlled peer's three scans, nine authenticated reads, one original POST, zero DELETEs and two fresh restores with one unassigned liability each. A missing witness, an empty tape or a client ID never authorizes reopening.

The [deferred Reader check](tools/check_personal_resume.py) accepts `--candidate-switch --refused-shutdown`. With controlled binaries and disposable PostgreSQL, run `python -B tools/check_personal_resume.py <bin_dir> <pg_bin> --candidate-switch --refused-shutdown` from the source root. Repeat with `--fault reader-launch`, `--fault changed-reader` and `--fault late-stop`. The launch case temporarily obstructs the synthetic Reader log. Require one stable Reader PID after repair and zero order posts. The fixture supplies a synthetic review projection.

The optional rolling-prefix case requires a dedicated new PostgreSQL cluster on loopback 55435 or 55436. With all five fixture settings bound to that cluster and no existing data, run `cargo test --locked --offline -p myrmeon-runtime --features capital-controlled-fixtures,polymarket-native,client-range-fixtures --test journal_batch_ack round9_rolling_prefix_legacy_admission_gap_epoch_and_corruption -- --exact --ignored --test-threads=1 --nocapture` from `native`. Require an accepted identical resend and refusals for changed history and a corrupt envelope.

For the Windows Candle compatibility fixture run `cargo test --locked --offline -p myrmeon-core --features interval,candle --lib candle_240_checkpoint`. The older `round9_final_async_checkpoint_v3_roundtrip_rejects_v2_and_keeps_old_bytes` digest assertion still fails. Run the full combined suite with `cargo test --locked --offline --no-fail-fast -p myrmeon-core -p myrmeon-runtime --lib --features myrmeon-runtime/interval,myrmeon-runtime/polymarket-native,myrmeon-runtime/candle`. Report both outcomes.

From the source root with fresh test-only profile, data and temp directories, run `python -B -m unittest discover -s desktop/bridge/tests -v`. For [account STOP](desktop/tests/check_account_stop.mjs) and [research recovery](desktop/tests/check_research_submission.mjs), use the pinned desktop dependencies and a local Playwright Core with Chromium. Mocked browser IPC and native loopback checks each have narrower scope than a packaged desktop session. Test the matching renderer, host and bridge together before delivery.

**2.4.0** · From native run `cargo test -p myrmeon-runtime --features polymarket-native,interval,candle --lib polymarket`. A strategy can finish while an order remains open. A live acknowledgement without further fills is normal. If the order result is unknown, check open orders, fills and order history on the exchange before resubmitting. An empty lookup alone cannot prove cancellation. For Polymarket, inspect the reply field in service-status.faults.jsonl for TIMEOUT, DISCONNECTED, INVALID_RESPONSE, READ_ERROR, NO_RESPONSE_HANDLE or HTTP status and connection reuse. A network failure alone cannot identify an IP block. No global lock or automatic resend was added.

Use the controlled build and isolated PostgreSQL for `python -B tools/check_personal_resume.py <bin_dir> <pg_bin> --candidate-switch`. Expect zero order posts. Repeat with `--fault late-stop` to verify a later emergency stop wins. Run the extracted Python environment probe with Windows PowerShell and PowerShell 7.

**Cash worker regression** · On Windows use a controlled build with polymarket-native and capital-controlled-fixtures, a disposable PostgreSQL installation and the desktop Python environment with test dependencies. Run `python -B tools/check_desk_prediction_worker.py <bin_dir> <pg_bin>` for one signed loopback GTC order and the ACK. Run `python -B tools/check_desk_funding.py <bin_dir> <pg_bin> --scenario activation --worker-file examples/custom-strategy/inventory_target.py` and repeat with the compiled inventory-target.exe. Omit --worker-file for the dropped reply and recovery scenario.

**Order history and contract generation** · Run tools/check_personal_scope.py and tools/check_funding_scope.py with Chrome and synthetic IPC. Verify 25-row page boundaries in the native account_activity_pages test, including a strategy order after 25 requests. Check snapshot restore, replay and account changes. Run mcp/tests/test_generate_contract.py under MCP discovery and tests/test_custom_worker_template.py with MYRMEON_MCP_REPLAY_BIN set. Verify the [draft example](docs/contract-generator.md) with a temporary inbox.

Manual tickets default to immediate submission after confirmation. Only delayed GTC tickets show a deadline. Editing the deadline preserves consent. TypeScript and offline Chrome checks passed for the 16 px checkbox, visibility, draft changes and order type switches. Source only.

Market subscription success previously appeared as an error and required another manual review. The desktop now requests a fresh order preview and waits for explicit submission. TypeScript and offline Chrome checks passed for unchanged order terms, a fresh ID, neutral status, no automatic submission and late account responses. The user confirmed a Polymarket fill on the previous preview. This UI change has not been deployed.

Market registration stopped polling after three seconds and could leave a completed check uncollected. The desktop launcher now polls for up to 30 seconds within the original expiry and reports the last known stage. Eight tests in tests/personal_market.py passed, including delayed verification without order submission. Preview only, live registration unverified.

Check both Binance products, a changed fee, a lower cap and mismatched responses in the synthetic launcher test. Verify that refreshing a Polymarket ticket replaces the old tick and rate with tools/check_personal_scope.py.

Check optional strategy fees with `tests/launcher_native.py BIN_DIR CONTROL_EXE` · `tools/check_personal_contract.py BIN_DIR PG_BIN --venue polymarket`

## Dispatch and recovery

Use disposable PostgreSQL and synthetic loopback peers. With controlled binaries, run `tools/check_personal_gtc.py BIN_DIR PG_BIN` without a Reader and `tools/check_waiting_journal.py BIN_DIR PG_BIN` with a required quote. Expect one fill per GTC case, no duplicate posts, and zero posts during the outage and withdrawal case.

For Polymarket, use a separate directory containing just the Reader, Service, Supervisor, Control and Journal binaries. Run `python tools/check_owner_claims.py BIN_DIR PG_BIN --personal --no-reader`. The Reader executable supplies claim metadata offline. No Reader session starts. A duplicate request must produce a single post and fill.

Run `tools/check_supervised_execution.py --bin-dir BIN_DIR --pg-bin PG_BIN` and `tools/check_prediction_recovery.py --bin-dir BIN_DIR --pg-bin PG_BIN` for strategy signals, native transport and settlement. Use a [direct interpreter](docs/python-worker-isolation.md) for isolated callbacks. In the crash case, require service readiness while finality is withheld and verify the original order after finality. Treat an active Worker with no trigger as activation evidence only.

Run `python tools/check_personal_scope.py` with Chrome and desktop dependencies. After a simulated submission, verify Activity, Agent proposals, Import contract and Order show their own content with a single confirmation.

Run `python -B -m unittest discover -s desktop/bridge/tests -p test_contract_funding.py` for the synthetic first-transfer and recovery cases. On desktop, verify that an existing book shows zero transfer even after a loss. Inspect the original receipt after an interrupted confirmation. Check worker status independently of contract persistence.

Run `python -B tools/check_desk_funding.py BIN_DIR PG_BIN --scenario extension` from `source` for the [private extension scenario](tools/check_desk_extension.py) with the controlled binaries and a fresh local operator environment. Require one matching intent and one timely [confirmation](docs/adr/0039-grant-confirmation-replay.md) across STOP and cold recovery, the original receipt after the operator reply is discarded, unchanged generation, 9,200 free, 800 allocated and zero order posts. The scenario uses no active Worker. The supervised fixture simulates the LIVE approval projection on resume.

Use the same command with the following scenario names. Run one at a time on the isolated Windows fixture. Keep Python assertions enabled. Use an empty scratch folder and a disposable PostgreSQL cluster. Do not point the binaries at an installed profile.

| Scenario | Required observation |
| --- | --- |
| [extension-workers](tools/check_desk_extension_workers.py) | Feed one update per second. Require a stale B activation refusal and no receipt before a fresh review. Generation 3 retains both PIDs through a one-millisecond and a further 24-hour extension across unrelated decisions. A closes on its own deadline while B continues. No new launch after STOP. |
| [takeover](tools/check_desk_takeover.py) | One loopback setup buy establishes a 0.1 BTC lot. Confirm the extension and transfer 0.06 BTC. Suppress the reply. First check the transfer receipt after cold recovery. Require one transfer, exact fee and cash reconciliation, 0.04 BTC left in Manual and no additional order. |
| [takeover-stale](tools/check_desk_takeover.py) | Suppress the extension reply, resolve it by original ID and review a transfer. Add 50 to A independently before transmitting the reviewed transfer. Require rejection, no new transfer receipt and no inventory movement. |
| [extension-cut](tools/check_desk_extension_cut.py) | Hold the durable intent acknowledgement until the original deadline, withhold the linked closure and terminate the test process tree without a STOP command. Require the old deadline, one fresh-epoch closure, original receipt, retained funds and zero orders. |
| [extension-proof](tools/desk_extension_boundary.py) | Pass the timely intent acknowledgement and hold the proof acknowledgement. The live caller and longer term remain pending. Kill the fixture and restore the original receipt and confirmed term under STOP. |

Both crash scenarios keep PostgreSQL running. They exercise process loss and Journal delivery, with no physical storage fault or installed desktop interaction.

For the controlled expiry case run `python tools/check_desk_funding.py BIN_DIR PG_BIN --scenario expiry`. During the short acknowledgement interval verify that the expired grant cannot fund a book. Require a durable projection before explicit exit and verify the original balance and zero orders.

**Account and risk checks** · Run the bridge suite below and filter the controlled runtime library tests by `risk_dispatch_`. Verify one cancel, a protected sell, a simulated claim exit, STOP before dispatch, loss of the writer lease and replay without resending. Run `live_journal_commits_durable_prefix_through_mature_pg_client` only against a disposable PostgreSQL cluster with `MYRMEON_TEST_PG_*` settings. Require the `LIVE_PG` marker. The test changes the first envelope while retaining the boundary ID. A skipped database test gives no database evidence.

**Journal outage** · Run `python tools/check_journal_idle.py BIN_DIR PG_BIN` with controlled binaries and a temporary database. A 66 s idle period kept the same session. STOP closed the gateway while PostgreSQL was down. After restart the same service persisted the event without submitting orders. This covers a controlled Spot service only.

## 2026-12-21 · Status and account isolation

Run `tools/check_funding_scope.py`, `node tools/check_funding_returns.cjs` and `python -m unittest discover -s desktop/bridge/tests`. The candidate passed 17 browser cases, 18 arithmetic checks and 108 bridge tests. The isolated Tauri funding page showed 6.25 for two synthetic strategies and a dash after switching to an incomplete book. Selecting and refreshing the masked real account showed both PostgreSQL and legacy configuration notices. The desktop used a read-only adapter. A separate native credential read verified authentication, matching balances and empty open orders and positions.

Run `v06_history_curve` with ignored tests enabled in the controlled runtime. Windows debug medians in microseconds for 0 / 100 / 1,000 / 10,000 completed orders, one fill each and three active obligations, were 216 / 227 / 245 / 219 for status (40 samples each) and 259 / 352 / 1,484 / 15,511 for historical reporting (5 each). These measure the status handler only. [Decision](docs/adr/0014-status-history.md)

## Polymarket personal principal and recovery

Run the first three commands at the repository root and the last two under native. Use synthetic accounts only.

```text
python -I -B -m unittest discover -s desktop/bridge/tests -p test_funding_bridge.py
python -I -B -m unittest discover -s tests -p "test_desk*.py"
python tools/check_funding_scope.py
cargo +1.100.1 test --offline --locked -p myrmeon-core --test capital_management --test prediction_redemption --test personal_request --test prediction_budget
cargo +1.100.1 test --offline --locked -p myrmeon-runtime --lib --features polymarket-native,capital-controlled-fixtures operator_sim::
```

Check active top-up refusal, original receipts, redemption deduplication, external holds, unattributed differences and read-only fallback. Verify over-limit and in-limit previews separately in an isolated desktop with a current test clock.

## Paper receipts and strategy stops

Run one prepared contract in an isolated Paper lane. Count bridge methods and native control calls. Check that the post-confirmation view includes the original operation ID and receipt without a separate status request in that round. Verify one fill. Stop the strategy without clicking refresh and check the title, acknowledgement, worker exit and position.

## Refresh after submission

Run `python tools/check_funding_scope.py` and `python tools/check_personal_scope.py`. Count submissions, receipts and balance reads with synthetic IPC. Check terminal receipt reuse, follow-up by original ID on partial completion and immediate Activity reuse after a manual order. Separately test default-off, manual and optional timed refresh on an isolated Paper desktop.

## Paper recovery in the desktop

In a disposable stopped Paper lane, vary matching approvals from zero to one to two. Verify disabled, preselected and explicit selection states respectively. Recheck by original ID and compare approval use, STOP, send generation and send count.

## Choosing a check

Start with a test that exercises the changed behavior. For ledger changes, run the Core suite. For routing or recovery changes, include the gateway and replay tests. For changes that span processes, check the service binaries and run the relevant restart scenarios. Record the revision, toolchain, filters and exit codes. Keep pass, failure, ignored and filtered counts separate.

The examples below cover G01 spot funding. See the [2.3.1 validation report](VALIDATION-2.3.1.md) for results at `29c17a1`. Check `git rev-parse HEAD` and `git status --short` before comparing results.

## Setup

Use an isolated checkout, Rust 1.100.1 as specified in the [toolchain pin](native/rust-toolchain.toml), Windows build tools and a local cache of the locked dependencies. Run the blocks in order from the repository root in one PowerShell session. Check each exit code and stop on failure.

Allow only loopback traffic. Keep production data and real account credentials out of the test environment. Cargo's `--offline` flag only controls dependency resolution.

## Focused G01 checks

```powershell
$env:CARGO_TARGET_DIR = Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString())
$common = @('--manifest-path','native/Cargo.toml','--locked','--offline')
$features = 'interval,polymarket-native,capital-controlled-fixtures'
cargo +1.100.1 test @common -p myrmeon-core --test capital_management -- desk_loss_evidence
cargo +1.100.1 test @common -p myrmeon-runtime --features $features --lib -- revolving_exit_with_loss desk_exit_ desk_boundary_requires_ack full_return_preserves_valuation full_split_zero_source service::protection::loss::
```

Confirm both commands select tests and report zero failures. Core checks current risk records, cancellation history and incomplete records during recovery. The simulated service covers journal acknowledgments, revaluation, open positions, loss thresholds, replay and day rollover. These filters cover a subset of the historical Runtime selection and will not reproduce its 249 passes.

## Core, gateway, replay and build checks

```powershell
cargo +1.100.1 test @common -p myrmeon-core --lib --tests
cargo +1.100.1 test @common -p myrmeon-runtime --test gateway_r1_i04_submit --test gateway_r1_i06_stop --test gateway_v2 --test gateway_writer --test mc_replay_equivalence
$services = @('--bin','myrmeon-trading-service','--bin','myrmeon-control','--bin','myrmeon-supervisor')
cargo +1.100.1 check @common -p myrmeon-runtime --features 'interval,polymarket-native' @services
cargo +1.100.1 check @common -p myrmeon-runtime --features $features @services
```

The gateway and replay targets use default features. The two compilation checks cover the service, control client and supervisor with controlled fixtures disabled and enabled. Count overlapping Core tests only once.

## Process tests and cold restarts

Use Python with assertions enabled, `pg8000` and the local exchange simulator's dependencies. Put the PostgreSQL directory containing both `initdb` and `pg_ctl` on PATH. The harness creates a disposable cluster in a temporary directory and connects to a local exchange simulator. Never reuse an existing database or active account directory. Keep the seven controlled debug binaries out of production.

```powershell
$pg = Split-Path (Get-Command initdb.exe -ErrorAction Stop).Source
$other = @('--bin','myrmeon-journal','--bin','myrmeon-reader','--bin','myrmeon-replay','--bin','myrmeon-strategy-worker')
cargo +1.100.1 build @common -p myrmeon-runtime --features $features @services @other
if ($LASTEXITCODE -ne 0) { throw 'Controlled build failed' }
$bins = Join-Path $env:CARGO_TARGET_DIR debug
foreach ($scenario in 'split','activation','lifecycle','late-renewal','expiry','extension') {
    python tools/check_desk_funding.py $bins $pg --scenario $scenario
    if ($LASTEXITCODE -ne 0) { throw "Scenario failed: $scenario" }
}
foreach ($risk in 'account','statistics') {
    python tools/check_desk_funding.py $bins $pg --scenario split --split-risk $risk
    if ($LASTEXITCODE -ne 0) { throw "Split failed: $risk" }
}
```

Check each scenario's PASS lines and exit code. After an interruption, verify that the child processes and temporary database have stopped before removing the test directories. Redact local paths, temporary credentials and account details before sharing logs.

## Desktop funding and risk

With the controlled binaries and disposable PostgreSQL setup above, run `python tools/check_desktop_funding_bridge.py $bins $pg --policies`. Verify original receipts, no posting on out-of-scope or excessive requests, a final balance of 10,000 and zero submitted orders. This script covers the bridge and services only.

For window acceptance, use a separate application identifier, empty configuration and synthetic account. Open Strategy center → Live → Funds & risk. Verify the alias, environment, three amounts and restrictions. Cancel a preview, then check a valid operation, an excessive amount and retrieval by original ID. Record post-restart results. Also test Paper, disconnection, account changes, both languages and narrow windows. Recheck isolation before each confirmation.

Match the runtime script, desktop, bridge and native binaries. Mixed versions may show a receipt without verified balances. In a test environment with Playwright and Chrome, run `python tools/check_funding_scope.py` and `python tools/check_personal_scope.py`. These exercise real components with synthetic IPC. Test Live authority separately with the native `live_desk` filter.

For Paper integration, also build `myrmeon-sim-venue`, `myrmeon-paper-exit` and the Core example `validate_strategy_manifest`. Run `python desktop/bridge/tests/check_paper_funding.py --bin-dir $bins --pg-bin $pg` in the isolated setup above. Check three contract modes, recovery, the original approvals and receipts after restart. See [Paper approvals](docs/adr/0008-paper-capital-approvals.md).

## 2026-12-21 · First owner protection checks

Independent unreleased candidate following `6ad9c8a`. Published 2.3.1 retains its original validation scope. [ADR-0011](docs/adr/0011-owner-loss-controls.md)

Run the targeted Windows regression below from `native`. Check order sends after revocation and verify lock state after replay and independent recovery. [Validation scope](VALIDATION-2.3.1.md#owner-controls)

```powershell
cargo test --offline --locked -p myrmeon-runtime --features polymarket-native,capital-controlled-fixtures --lib -- operator_sim:: protection::loss::tests:: --test-threads=1
```

## 2026-12-21 · Dynamic cancellations and profit evidence · Unreleased

Run from native using the simulated writer.

```powershell
cargo test --offline --locked -p myrmeon-runtime --features polymarket-native,capital-controlled-fixtures --lib -- desk_owner_cancel --test-threads=1
cargo test --offline --locked -p myrmeon-core --test capital_management
```

Each market covered personal cancellation while active, expired, revoked and renewed, plus automatic cancellation. The simulated writer received each original order ID once and nothing before acknowledgement. Personal redelivery did not send again. Stale revisions, wrong contracts and wrong principals failed. Group readiness stayed false without a lease. Automatic cancellation waited for both journal acknowledgements.

Then from the repository root run `python -B -m unittest discover -s desktop/bridge/tests -p "test_funding*.py"` for POL, pUSD and missing evidence.

## 2026-12-21 · Fill ordering and Windows regression

Run the first two commands under native and the last two at repository root. Check reversed hashes and log indices 2 and 10.

```powershell
cargo test --offline --locked -p myrmeon-core --jobs 2 -- --test-threads=2
cargo test --offline --locked -p myrmeon-runtime --features polymarket-native,capital-controlled-fixtures --lib -- polymarket::transport:: polymarket::receipt:: --test-threads=1
python -I -B -m unittest discover -s desktop/bridge/tests
node desktop/tests/check_funding_form.cjs
```

Live arrival across polls and orders, and correction after FIFO lots have already been consumed, remain unresolved. Identical principal commitments under every arrival order have not been demonstrated.

## Cancellation after Grant renewal (unreleased)

Renewal previously stranded resting orders. The core retains the original Grant generation. The runtime checks the order, execution ID, allocation and current contract. Cancellation waits for renewal acknowledgement. The owner can then cancel the original order without restoring automated cancellation or trading rights. Spot and prediction simulations replayed the renewal journal, restored the core from a checkpoint, matched both semantic digests and cancelled once. Full process restart and contract replacement remain unverified.

`cargo test --locked -p myrmeon-runtime --lib --features polymarket-native,capital-controlled-fixtures desk_owner_cancel -- --test-threads=1` (run in native).

## Archive an unused Polymarket service · unreleased

Isolated credential tests passed 40 with one ignored. Coverage includes an occupied writer, unavailable observations, nonempty orders or positions, retention of the other account, old revision rejection and an independently approved new lease. The wizard has not been run against a real account.

`cargo test --locked -p myrmeon-runtime --lib --features polymarket-native,capital-controlled-fixtures credentials:: -- --test-threads=1` (in native) [ADR-0013](docs/adr/0013-polymarket-handoff.md)

The expiry check failed once on 9149856. A diagnostic rerun observed a blocked ordinary return with no state change and a successful explicit exit. The revised test waits for durable grant expiry before comparing projections and reports refusal and state differences separately. The original failure did not identify which assertion failed.

## Windows shutdown report polling

A temporary sharing violation on supervisor-report.json interrupted shutdown observation. The launcher now retries only the read within its existing deadline and verifies launch and command IDs. A test supervisor that already exited no longer masks the first error during cleanup. Six launcher identity checks passed. The USD-M restart, synthetic fill and shutdown rerun passed. All 54 accept.py stages ran in segments on Windows with PostgreSQL 16.15. The original package reported PostgreSQL 17.12. The final 12 stages used the corrected launcher and the same native build. The expiry case passed with durable expiry and explicit exit. Browser checks passed 16, manual replay passed 15 and Tauri IPC passed 5. This is an uninstalled candidate.


## Desktop account setup and connectivity

From a clean profile, test both languages and narrow widths. Verify the saved and inherited proxy routes, TLS errors and stale balances. With a synthetic account, click Authorize trading without any form, restart, verify the permission, revoke and authorize again. Check a new credential revision does not inherit the old permission. Test first order and contract reviews on both venues, one registered service, no order on authorization, and no repeated account approval. Verify a strategy without a funded Grant cannot spend cash. Check duplicate replay and existing funded contract activation separately.

## Desktop market data library

Check the packaged Markets view without editable dates. Start recording directly against a loopback feed, stop it and inspect the recording and a retained import through the Data library filters. Confirm that the instrument links preserve the available scope.

For a restored unknown order, simulate a direct 404 and unavailable market trade history. Count requests across idle time, fresh independent submissions and STOP. Verify the original hold, no duplicate POST, signal-only wake and shutdown transfer. Active orders and identified fills must retain normal monitoring.

## Market status desktop update

Check the support and current status columns without an instrument form. Compare configured and offline accounts and verify the library links. This revision updates expected UI labels only. No regression run was performed.
