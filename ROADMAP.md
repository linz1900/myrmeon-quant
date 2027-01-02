# Myrmeon roadmap

The development MCP catalog now advertises [strategy-bound Paper stop eligibility](mcp/README.md#tool-audience). Default Parent scope, native request syntax and Quant grants remain unchanged. This is a source change only.

## Agent discovery · 2027-01-02

Implemented [tool audiences](mcp/README.md#tool-audience) in source and checked SDK serialization. Packaging and installed-client validation remain open.

Source now advertises [synchronous research execution](mcp/README.md#synchronous-research) separately from role scope. Existing asynchronous operations still require task-specific handling.

## Backtest observation · 2027-01-01

Implemented a [read-only task timeline](mcp/README.md#backtest-diagnostics) and opt-in Replay codes in source. Isolated Windows MCP and CLI checks passed. Packaging, installed upgrade checks, desktop acceptance and real workload evidence remain open. See [validation](VALIDATION-BACKTEST-DIAGNOSTICS.md).

## 2.5.1 · Windows x64

[Order review and recovery](docs/adr/0231-order-reservations-and-recovery.md) covers Worker disconnection, preview isolation, uncertain cancellations, Spot limits, verified partial remainders, independent operator actions and refusal provenance. The local UI-KIT-08 archive passed [targeted verification](VALIDATION-2.5.1.md#local-release-archive), including both desktop submission outcomes. The original 07a refusal still lacks evidence for attribution. Preserve historical uncertainty and future diagnostic evidence separately.

Markets and feeds share one setup surface with per-source depth limits and custom book depth. The library combines recordings, Reader sessions and paginated imports. Stopped public recordings have their own reversible trash operation and confirmed permanent deletion. The strategy and settings views separate execution status, observed data and authorization. The order changes cover delayed exits, explicit cancellation retry and waiting request terms. See [validation](VALIDATION-2.5.1.md). Publication and installation are separate decisions. The MCP surface adds public capture actions, Paper lifecycle management, default-off live reads and desktop connection checks. The dynamic research workspace remains undecided.

### Lifecycle follow-up

[Contract closure and report review](docs/adr/0230-contract-closure-and-report-review.md) scopes completed exits by generation and rechecks pending orders after economic reports. Keep the original obligations and explicit STOP authority. Trace the intermittent pre-send refusal observed once during an order and trade query outage before declaring that case resolved. A remaining history task is to address an explicitly reused contract name by original Worker generation. See [current evidence](VALIDATION-2.5.1.md) for the verified paths and limits.

## Order independence and balance explanations

The development candidate applies order-level checks to request changes and verifies the attempt before releasing a hold. It exposes external order reserves, original budgets and specific allowance refusals. Keep same-account concurrency and lost-response replay in package acceptance. Production exchange behavior remains outside loopback evidence.

## Orders during background reconciliation

Implemented [per-order revalidation](docs/adr/0226-placement-revalidation.md) and local refusal details. Keep same-account overlapping writes, fee-inclusive boundaries and restored manual submission as separate release checks.

## Concurrent order delivery

Implemented [reservation-aware observation](docs/adr/0225-reservation-overlap.md) for managed resource reads. Track packaged parallel evidence separately from serial callback and desktop checks.

## Three follow-up reviews

Implemented in development. First-use navigation, explicit read retries, expiry of balance verification and [controlled strategy ownership](docs/adr/0222-controlled-desk-owner.md) now cover the paths identified in the follow-up review. The follow-up below uses an independent desktop submission check.

## Desktop submission follow-up

The candidate unifies desktop ticket preparation and removes the separate receipt screen. The local candidate aggregates unresolved tasks across pages. The additional strategy flow now supports a registered private controlled writer from desktop review through order history. The [native window check](TESTING.md#desktop-submission-and-order-history) exercises the actual form and inspects the loopback delivery separately. First-ticket settings, history refresh, late fee notices, verified read-only cash and per-account price coverage are included. Production venue acceptance, installation and publication are separate.

## Account balance follow-up

In local development after 2.5.0, new ordinary personal Spot and registered prediction strategies can reserve account cash at order admission without a principal transfer. Dedicated allocations remain optional. The desktop uses the current service balance, retains strategy attribution and folds advanced research tools. See [design](docs/adr/0220-account-funded-contracts.md) and [verification limits](VALIDATION-2.5.0.md).

The [seven reviewed changes](docs/post-250-review.md) are implemented in the local candidate. They cover single-task additions, damaged receipts, pending orders across pages, individual market observations, dataset discovery, connection testing and build identity. Existing contracts keep their funding model. Production account migration and deployment remain separate.

## 2.5.0 cash availability

Implemented same-domain idle cash reuse on recorded closure. See [ADR 0216](docs/adr/0216-expired-cash.md) and the validation record for evidence boundaries.

## 2.5.0 scoped recovery and market data

Implemented independent order checks through first write, early inventory attribution, background history after a lookup miss, and the public observation and capture workflow. [Validation](VALIDATION-2.5.0.md) distinguishes source checks, the Windows package and installation. Keep remaining current-wallet coverage, legacy open-liability evidence and external trading validation explicit. The [operator entry](START-HERE.md) and [dataset workflow](mcp/README.md#register-a-local-research-dataset) describe the supported interfaces.

## 2.5.0 retained requests

The follow-up prioritizes independent placement through an unavailable historical endpoint. Preserve the original liability and account authorization across restart. Scope review lists the remaining dependencies. Operator installation, account-specific diagnosis and external execution remain separate from local archive validation.

## Market data and scoped continuation

Market and source discovery, running sibling continuation and opt-in journal startup are implemented in market-handoff-02. The login entry is enabled locally. The staged native window passed. The offline installation completed at sign-in and the installed window was verified. Do not infer personal prediction readiness from the controlled Worker runs.

## Offline installation after a legacy STOP

The [operator helper](docs/adr/0213-offline-maintenance.md) passed isolated installation checks. The local version switch and visible desktop were verified by direct invocation after login. The automatic sign-in trigger did not run before intervention. A graceful in-process drain of the legacy writer remains unavailable for an inherited STOP with unresolved LIVE obligations.

## 2.5.0 · Independent continuation and shared settlement cash

The workspace implements paired account refresh, individual continuation for approved running strategies and shared cash reservations under [ADR 0212](docs/adr/0212-shared-recovery.md). See [validation](VALIDATION-2.5.0.md) for the tested market and build boundaries. Preserve legacy contract scope. External callbacks, online models, missing restart history and unexplained shared liabilities require separate handling. No installation or public deployment follows from this milestone.

## 2.5.0 · Order isolation

The working tree implements [order scope](docs/adr/0211-order-isolation.md) across restart, activity, strategy dispatch and first write. See [validation](VALIDATION-2.5.0.md) for the exact evidence by path. Keep scoped review independent of full account recovery. Require adapter-specific peer evidence before claiming a venue and strategy combination. Live operation, arbitrary legacy ownership reconstruction and publication have no acceptance claim here.

## 2.5.0 · Account status follow-up

[Account connection and service checks](docs/lane-operations.md#account-connection-and-local-service-checks) now distinguish a failed startup from an unconfirmed exit. Local recovery remains explicit. This change does not extend the checkpoint-capable PAPER pause workflow to all live contracts. The operator excluded a separate permanent contract termination action from this follow-up on 30 December 2026. Keep the existing STOP, cancellation and recovery checks. Do not classify a send stop as permanent termination. See [validation](VALIDATION-2.5.0.md#account-service-repair).

## 2.5.0 · Independent Spot order follow-up

Implemented the selected extension to B3, RV1, RC4 and X-M3. A verified continuous contract can use an independently funded standalone GTC or IOC limit on the same or a different pair while disputed bids remain held. See [conditions](docs/controlled-execution.md#funding-during-disputed-placements), [decision 0210](docs/adr/0210-independent-spot-limits.md) and [validation](VALIDATION-2.5.0.md). The earlier namespace and callback boundaries still apply. External venue testing, broader account migrations, new markets and online learning are outside this follow-up.

## 30 December 2026 UTC · Windows rebuild 4

The three reopened paths now include cross-asset Spot inventory and Desk transfers, native ID registration with an independently retained ceiling, and reviewed custom PAPER transitions with a late fee. The normal build includes the [Service options](docs/controlled-execution.md) and external callback examples. Continue to fence unprovable account history, unsupported disputes and unverifiable callback state. No installation, production account, venue certification or publication follows from this work.

## 30 December 2026 UTC · Three controlled execution paths

The normal Windows build now includes proof-bound Spot isolation, opt-in native strategy ranges and reviewed PAPER event recovery. Scope and evidence distinguish the controlled paths from real account coverage. Larger or unproved risk scopes, unsupported native histories and arbitrary replay callbacks remain blocked. Real deployment, installation, managed signing, live cross-account aggregation and new markets are outside this handoff.

## 30 December 2026 UTC · Windows 2.5.0 rebuild 2

The distribution now includes the local numbering and recovery changes. Installation lifecycle and external publication remain separate. Release evidence and limitations

## 29 December 2026 UTC · Development after the 2.5.0 distribution

Local range renewal, shared Worker recovery and ownership checks are complete for the recorded profiles. A future distribution must incorporate these source changes. LIVE migration, arbitrary callback recovery and installation lifecycle checks remain outside this evidence.

## 29 December 2026 UTC · Windows x64 release 2.5.0

The Windows x64 distribution passed the selected local acceptance checks. The earlier packaging hold is superseded. The packaged market and recovery checks now cover selected T1–T8 paths and two pending buys at the later managed pause. Preserve the reviewed market and recovery limits. Installation, host upgrade and rollback, publication and any real venue activation remain separate decisions.

## 2.5.0 · Recovery follow-up before packaging

The targeted follow-up adds [repeated shared PAPER settlement](docs/adr/0203-repeated-paper-settlement.md) and closes the current Windows S08 regression against the independently archived producer. Independent holdings and covered local accounting passed their focused checks. Keep the original unexplained digest and outstanding clipboard result visible. Preserve the 0803 joint and 0804 desktop evidence separately. Formal distribution, version and dependency review, installation and rollback remain outside private qualification.

## 2.5.0 · Local qualification before any distribution decision

The three private implementation batches cover [PAPER ownership and repeat pauses](docs/adr/0202-paper-ownership-and-program-selection.md), [local tiers and portfolio returns](docs/adr/0201-local-volume-and-returns.md) and [stopped program changes](docs/adr/0200-program-boundary.md). The 0803 joint checks and 0804 navigation check passed in private development. See the current comparison for retained requirements, exclusions and remaining limits. Keep installation, signed artifacts, publication and external accounts outside this run. Preserve the historical Candle discrepancy and original RC01 evidence.

## 29 December 2026 UTC · Build 08 review and later source fixes

Keep combined acceptance on hold. Review each retained requirement against the source and its focused checks before qualifying a current candidate. Keep unproved fund ownership restricted. The earlier compiled inventories predate the latest dispute, approval and reporting fixes. No production activation, new real venue, online learning, installer run or release is planned in this step. See [validation](VALIDATION-2.5.0.md).

## 29 December 2026 · Build 07 stopped after targeted acceptance

Build 07 results leave the manual claim chain and native PAPER account switch unverified. Retain all passing cases. The development directory is available. Full acceptance and formal packaging are pending.

## 29 December 2026 · Safety fixes after Build 06

The post-Build 06 record closes the specific paused publication gap, tightens trade and redemption evidence, separates PAPER account views and corrects installer and notice checks. Keep the pre-packaging stop. Joint product evidence, unresolved custody, wider contract rules, deployed upgrade and distribution review remain open within the qualification limits.

## 29 December 2026 · Build 06 combined local results

Build 06 combined results complete the planned six-group local comparison on one application inventory. Keep unresolved qualification limits separate from this milestone. No release or installation decision follows.

## 29 December 2026 · Development build 05 and deferred fees

Local checks now include Build 05 with the inactive grant display and both K93Z listings with a fee received after the owning Worker exited. Keep independent recovery and wider market acceptance open.

## 29 December 2026 · Registered wallet recovery

Intermediate wallet records are checked on registered PAPER reopen. Independent custody after the parent is lost and cross-registration ownership remain open.

## 29 December 2026 · Optimized development build 04

Recovery after delayed publication is verified across three stopped owners. Missing source data and running recovery remain separate.

The ordinary build 04 covers the optimized order history and three intact-tape cash recoveries. The connected funding review passed with the controlled CLI. Independent recovery, cross-market qualification and a final product decision remain open.

## 29 December 2026 · Reserved funds on an interrupted PAPER lane

Book-level diagnosis is implemented for an incomplete stopped PAPER recovery. Joint reactivation and recovery of history without independent evidence remain open.

## 29 December 2026 · Returning revoked Spot inventory

Return holdings is now connected to the existing private funding workflow. The first component checks preceded the connected window.

Controlled partial return now has ledger, operator and connected recovery evidence. Keep unplanned loss across shared targets and qualification of the later product changes open. The frozen RC01 package predates these changes.

## 29 December 2026 · Current private integration

The second post-RC01 inventory adds stopped restart evidence and an optimized Trading Records window. Keep the later amount display and interrupted resume explanation with the next functional integration. Prioritize unresolved ownership, shared capital and lifecycle gaps. Retain the limits on execution after loss and use existing capacity evidence. Eight-market acceptance and release remain open.

## Order history and bounded shutdown · 29 December 2026

Reuse the completed scoped checks. Prioritize missing behavior for original orders, shared funds and recovery. Retain the measured Core timing without additional tuning rounds. Combine the changed Trading Records host with the next private integration. Keep original acceptance requirements visible where evidence is partial.

## One identified post-RC01 integration · 29 December 2026

The optimized tree passed staging, two window flows and local strategy comparisons. Two opaque listings reached a new sale after a shared pause. Two controlled positions returned cash after revocation and finality. Continue the financial loss, history, capacity and delivery gates in the original matrix. No full market qualification, version promotion or release decision.

## One settled shared pause and ordinary supervised exit · 29 December 2026

Mixed Spot history passed for a single approved target. Supervised exit waited for report and SQL completion. Retain joint launch, incomplete history, interrupted publication, queue saturation under supervision and integrated product assessment as open work.

## Shared funds and recovery progress · 29 December 2026

Ordinary PAPER now distinguishes a shared writer from two independent books under the same label. T5–T7 adds delivery across three database losses. Retain combined transfer and shared-risk checks, loss without complete archives, controlled market comparisons and joined optimized desktop acceptance as open work.

## Shared PAPER shortage recovery · 29 December 2026

The controlled first-write shortage now has two stopped replacements per Worker type. The two-Worker run adds concurrent buys and two stopped replacements for each of three outcomes. A fresh purchase passed for one explicitly paused target after two risk refusals. Keep independent funding custody, joint resume and reactivation after an unplanned loss open. Cash-reader compatibility covers two listings and three executables. Persistent writer migration remains open.

## T8 SQL evidence · 29 December 2026

Interrupted T8 streams now cover a partial trade, a terminal release and review after process exit. The joined ordinary two-Worker loss and late charge remain open. Preserve the original blind submission separately.

## Offline cash history consistency · 29 December 2026

Earlier responses and final scope are now checked on the missing final ACK route. Independent evidence loss and the combined managed cash recovery case remain open.

## Isolated arrival effects · 29 December 2026

X-M2 now covers latency, quantity and fee changes separately for two funded AAPL strategies. Keep alternative execution models and full candidate acceptance open.

## First-write BTC comparison across Worker types · 29 December 2026

Three Worker types now have exact and short external BTC checks after a fresh NO_ORDER. Keep production custody, other first-write races and interrupted-owner execution separate.

## Shared PAPER recovery after a refused first sale · 29 December 2026

Two stopped replacements per lost session now preserve both ledgers and distinguish the prior pause from current completion. Keep fresh execution after interruption, broader custody failures and ordinary product qualification open.

## Additional fixed perpetual books · 29 December 2026

Fixed USD-M receipts now have controlled native and separate optimized desktop observations for one filled opening order and a stale ledger. Running USD-M also covered a changing ledger in a separate build. The prediction window now covers a controlled opening fill. Recovery without independent custody, eight-market acceptance and final product checks remain open.

## Registered desktop backtest · 29 December 2026

The registered Spot comparison now includes actual submission, receipt and result inspection from an optimized window. Keep product-specific contract checks, eight-market qualification and single-build validation open where indicated.

## Cross-mode claims and pending delivery · 29 December 2026

Scoped claim comparison and registered delivery disputes add isolated T3 settlement and the first registered decision with unavailable FX proceeds. Outcome identity now has controlled reader evidence. Independent result discovery, original-record loss and end-to-end managed recovery remain open.

## Shared PAPER session checks · 29 December 2026

The first placement after a hold now retains the verified session identities through the first positive write. Independent process loss and the connected built-in Worker have evidence. Direct Spot gap recovery passed through a stopped private owner replacement and a separate continuous control. Keep callback overlap, loss of original custody and recovery across the remaining markets open.

## Terminal and delivery review · 29 December 2026

Controlled partial stop history and registered import interruption now cover retained original evidence. Keep missing original decisions, independent attribution, first write after a verified pause and interruption during wallet publication open. Full market and optimized product qualification remain pending.

## Recovery regression coverage · 29 December 2026

RC5 and RC6 now include a lost cancellation response through Journal replacement and a changed witness before Reader startup. Keep the remaining work focused on loss of original evidence, independent account coverage and the first authorized action after recovery. Partial child history and complete market acceptance remain open.

## Recovery evidence preservation · 29 December 2026

Unsent account review now checks for prior conflict and changed inputs. Complete account history and independent reverse inventory remain open.

## Stopped observation and cancellation · 29 December 2026

Earlier idle checkpoints and USD-M conditional cancellation have focused evidence. Keep restored execution and the interrupted cancellation on the financial safety list.

## Cash receipt recovery · 29 December 2026

Offline acceptance comparison distinguished missing venue evidence from a retained Journal acknowledgment. Joined owner recovery remains open.

## Claim and perpetual history · 29 December 2026

Contract projections reached native and desktop development. Joined activation queries and optimized window checks remain open.

## Recovery of positions · 29 December 2026

Owner-specific transfer checks reached the private reader. Keep combined history loss, independent venue evidence and joined restart open.

## Controlled continuity · 29 December 2026

Offline recheck covers independently varied outside histories. Fresh production observations and compatible writer transitions remain open.

## FX delivery · 29 December 2026

Single-listing FX now reconciles opposite orders across two funded strategies. Combined portfolio and takeover qualification remain open.

## PAPER recovery · 29 December 2026

Within-process pointer continuity passed focused comparisons. Independent freshness and joined crash qualification remain open.

## Original historical inputs · 29 December 2026

One controlled inventory covers original configuration, historical files and one recorded decision. Production capture, execution equivalence and writer transitions remain open.

## Emergency STOP with a full PAPER queue · 29 December 2026

Full report channel now has a measured PAPER shutdown. Keep process interruption, the joined supervisor and current product checks open.

## Forward reconstruction on a private copy · 29 December 2026

Stopped copy reconstruction covers missing checkpoints in a retained canonical stream. Preserve original history and keep new writer qualification and independent manifest custody open.

## Local security returns and replay identity · 29 December 2026

One security across two strategies now reconciles across two modes. Keep joint account coverage and current client parity open.

## Spot ownership and interrupted control · 29 December 2026

Post-freeze work adds cross-book Spot attribution and an interrupted manual STOP comparison. Prioritize missing product behavior with targeted checks. Keep the joined desktop, report pressure and release decisions open.

## Post-RC01 review · 29 December 2026

Controlled recovery and market checks narrowed the first-write and history gaps. T2 PAPER recovery now checks first-breach economics during replay. T3 recovery checks retained redemption records. Shared resumption remains restricted. The packaged window ran. It exposed an extra-file defect with a separately verified correction. A manual sale survived a full-history restore and a lost reply. The controlled receipt handoff survived an interrupted managed save without granting a send. Capacity at first write passed with supplied observations. The built-in post-queue authority cases confirmed both vetoes and retained an older Worker image after automatic STOP. The competing order comparison verified actual Core reservations in two Spot books and two prediction writers. Stale queued placements now fail after the account restriction clears. Registered PAPER owners now cover declared aliases and lane loss under one retained registration. Prioritize independently sourced custody, nonparticipating writers and continuous account observation at first write. A separate test parent now supplies a competing inventory hold after queueing. Concurrent purchase holds were verified during pause and settled before that write. The embedded debug window reached a running Service for one active contract and verified a separate stale summary. A controlled window now reads both generations after a terminal order lookup correction. Verify this path on one identified optimized product. The joint T5–T7 handoff passed with retained history. Registered replacement covered three pending obligations and the posted balances across two new Journals. The T4 and T8 Worker recovered with original simulator evidence. The ordinary T4 and T8 Service now has a single-strategy PostgreSQL comparison. Reuse the comparison with two ordinary PAPER Workers after completed purchases. Prioritize missing originals and delayed charges during placement. Interrupted native cancellations now retain uncertainty across three products. The prediction remainder check joined an explicit refusal to one fresh cancellation and excluded uncertain reservations from capital eligibility. Reuse revoked returns, interrupted Spot lists and the offline USD-M close. Reuse linked USD-M history for a closed synthetic wallet. Verify missing list intent, conditional cancellation and connected redemption. Registered client comparisons reached the desktop bridge. Verify this workflow in the optimized window. Reuse the manual shutdown and wait tests while qualifying saturated queues and interrupted delivery. Full acceptance remains open.

## RC01 · 29 December 2026

Feature scope is frozen. One optimized development snapshot now exists. Resolve the remaining financial and product gates in grouped reviews before any release decision.

## Registered portfolios · 29 December 2026

Shared registered inputs reached the local SDK and a controlled recovery fixture. Reuse the common account checks across listings. Prioritize outstanding qualification decisions before adding further simulation variants.

## Delivery clocks · 29 December 2026

Settlement from a frozen dataset now covers isolated registered simulations. Extend to durable Journal replacement, shared portfolios and client parity.

## Local dataset strategy runs · 29 December 2026

Registered snapshots now reach private operator simulations. Extend evidence through settlement and restart, explicit provider receive times and client parity. Keep negotiated Worker retirement and independent history coverage open.

## Market data, economics and recovery · 28 December 2026

Controlled wallet recovery now detects working orders after local record loss and rejects incomplete pages. Completed orders can now be detected from registered-condition trade pages and finalized receipts. USD-M history now finds missing terminal executions under a bounded synthetic catalog. Independent evidence when both sources omit a trade, point-observation handoff, broader margin rules and authorized recovery remain open.

Frozen PAPER history can now be reconstructed from a complete separately retained management and economic record. Continue work on missing origin evidence, later unknown events, independent venue coverage and authorized Worker handoff. Keep candidate qualification open.

Controlled recovery now preserves a genuine pause across two empty database replacements. Continue independent evidence custody, disputed histories and recovery when local management state is missing. Keep universal acceptance open.

Recent wallet logs now detect one-sided omissions from the controlled trade list. Continue independent custody, final outcomes and attribution of reverted costs.

Pending refusals now covers the previously buffered final refusal. Interrupted receipt consumption now survives another process loss on an isolated checkpoint copy. Two native Worker replacements under the original Service applied the refusal once. Stopped recovery identifies a missing original or an incomplete input. Continue independent attribution and keep trading authority separate. Preserve the pause and authorization checks.

Contract history links orders, fills and accepted or rejected decisions across two versions in an isolated Tauri window. Recorded fill fees and unresolved order counts are available. Complete transfers, positions, other charges and outstanding obligations. Order loss with margin exposed the limit of account and position snapshots. Partial claims show the remaining held cash and unallocated expense. Continue independent history, unknown working remainders and final settlement.

Private comparison covers the first fully closed controlled wallet and independent single-instrument Replay and PAPER agreement. Continue loss with liabilities, payment coverage, claim attribution and the first authorized decision.

Controlled Services now demonstrate funding continuity and a stopped restart after verified redemption. Reverted fees remain unassigned. The funded secondary close also survived replacement. Next compare independent Replay and PAPER paths and verify the replacement Worker's receipt boundary.

Core lifecycle tests now join perpetual close and confirmed funding, and two-outcome claim settlement. Continue with adapter evidence, separate mode comparisons and interrupted recovery. Preserve the limits on liquidation modeling and independent resolution.

Private W5 research now covers source selection, import discovery, typed validation and reversible library management. [Large Bar CSV imports](docs/adr/0132-large-bar-datasets.md) now support indexed access. Continue M03/M04 with correction-aware bars, multi-source Worker comparisons and large imports beyond Bar CSV. Prioritize the economic gaps in funding, liquidation, settlement and cross-currency attribution. W4 still needs wider recovery proofs after the stopped owner comparison. Keep the independent extension and common candidate gates open.

## Shared first-write continuity · 28 December 2026

The direct placement path now covers a failed first write and a refused proposal before terminal ACK. Keep interrupted pending verification, independent recovery custody, mixed ownership and the integrated gates open.

## Interleaved simulation · 28 December 2026

Successive observations add two-source CLI continuity to the earlier funded program comparison. Keep the original recovery obligations, controlled first writes, durable custody, platform parity and candidate checks open.

## Managed recovery · 28 December 2026

Deferred placement now includes a rapid first sale, known checkpoint replacement and late changes to stopped files. Keep the joint authority races, independent custody and integrated market gates open. Continue section 6 with queued proposals and zero-byte outcomes.

## Strategy-led recovery · 28 December 2026

Reported program fees cover split fills at a single arrival, passive corrections, sibling debt and a withheld publication. Continue the separate managed callback and first-write work under the recovery gate. Retain the cross-market and candidate gates.

## Dated recovery · 28 December 2026

The simulated Service and Journal now share one strategy history. Frozen inspection and competing strategies now cover the single reserved event. Continue W4 with late changes, independent custody and overlap during callback handoff. Keep the default Journal and managed authorization boundaries in place.

## Dated Service recovery · 28 December 2026

Controlled local handoff now covers fresh decisions and settlement while paused. The next integration needs independent durable history, interrupted handoff and dispute handling under the same owner. Keep the ordinary managed protocols and native routes constrained to their existing eligibility.

## Isolated strategy execution · 28 December 2026

Worker and Journal comparisons now cover interrupted local strategies. Carry the verified input and receipt boundaries into managed handoff. Preserve independent authorization, fresh-book eligibility and the existing recovery restrictions.

## Independent schedules and two-sided programs · 28 December 2026

Visible inputs now cover warmup, entry, exit and dated posting. Next connect managed Worker inputs and durable receipts to these profiles. Keep common-account calendar recovery, disputed evidence and real pause and approval comparisons open.

## Program-driven local markets · 28 December 2026

Shared native sizing reaches BTC/USD and three dated markets. Prioritize visible incremental inputs and full Worker and Journal integration for the new markets. Keep remaining historical funding controls in scope. Avoid broad repetitions of unchanged legacy fixtures.

## Ordinary cash input and historical funding · 28 December 2026

W2 incremental input now reaches the same simulation and portfolio as batch input. W4 late desk placement now covers both receipt outcomes. Offline inspection now joins retained input and execution evidence at an incomplete row. Next verify a managed source frontier across observer loss and exercise historical revocation and transfer. The general adapter contract, multi-product funding controls, client parity, T8 and candidate qualification remain open.

## W4 · Controlled first debit

The managed first-fee comparison now covers a fixed, unsold Spot purchase. Keep general liability recovery, independent evidence for missing order records, multi-model Worker eligibility and all integrated market checks open. Preserve the separate no-pause refusal. A stable, unified candidate still needs W6.

## First fee on a settled PAPER buy · 28 December 2026

The shared Core experiment handles a controlled first charge and its restart. Next carry the separate versioned fee history through the managed owner, keeping its current confirmation route. Require independent evidence, renewed authority checks and uninterrupted controls for all three programs. Market and release qualification remain open.

## Managed snapshot strategy · 28 December 2026

The three-program comparison now covers the built-in refresh and both first decisions on the interleaved Spot fixture. Next separate first-time late charges from confirmations in the shared owner. Preserve the [private delayed-fee model](docs/adr/0107-reported-covered-fees.md), existing readers and all authority checks. Independent custody, wider shared resource changes, remaining markets and integrated qualification stay open.

## Managed Rust process · 28 December 2026

The Rust and Python controls now cover the same bounded interleaved delivery. Next compare the managed built-in strategy with its own uninterrupted run. Preserve its market state and require one authoritative refresh without invoking an external callback. A first late charge in this Worker, independent custody, broader resource changes and full market qualification remain open.

## Shared PAPER event coverage · 28 December 2026

The managed Python comparison now covers first posting for the stopped sibling between two partial fills and a matching first sale after recovery. Extend the same controls to a managed Rust process and a built-in snapshot strategy. Verify a first late charge separately from confirmation of an existing fee. Keep RV1, new market paths, the independent extension and release qualification open.

## Shared PAPER fee confirmation · 28 December 2026

Existing fee confirmation now covers linked partial fills and a later account record on a managed Python installation. Next bind a genuinely new posting for another stopped owner and verify the projected events against an uninterrupted reference. Keep first-time late charges, managed contract parity, RV1 custody and all integrated release gates open.

## Native partial delivery · 28 December 2026

One controlled Python policy now distinguishes three executions on two orders from the original two-execution path. Next join independent fee evidence and interleaved ownership to the same verified interval. Preserve the original pause and later write checks. The built-in and Rust comparisons, native product paths and complete market matrix remain open.

## Delayed quote fees · 28 December 2026

The funded reported session now preserves outstanding estimates, quote fee corrections and FIFO attribution through repeated reconstruction. Next join independent execution and report evidence to the original managed subscription. Exercise partial fills, callback interruption on either side of persistence, first fresh admission and first actual write on one authorized PAPER account. Keep alternate fee assets, external provenance, RC1–RC6, the blind market and candidate qualification open.

## Covered depth checkpoint · 28 December 2026

Multi-level matching now shares admission, depth and delivery with the earlier profile. Actual database replacement now covers both value dates. The reported simulation above extends fee timing. Connect the same execution evidence to the managed decision work. Keep product selection, arbitrary strategy enrollment and market qualification open.

## Verified event-dependent decision · 28 December 2026

One bounded Python policy now consumes a paused interval on the original managed PAPER account. Keep the separate three-fill comparison as a reference. Bring partial executions, fees and interruption before durable save under one authority and history model. Extend the funded market paths without changing historical fee results. Keep general callback admission, wider market support, review independence and product qualification open.

## Managed observation checkpoint · 28 December 2026

The controlled observer ties a four-event interval to an original managed installation, its clean checkpoint and its next account snapshot. Extend the proof to a strategy that consumes callbacks under a reviewed deterministic contract. Preserve the single-market guard while qualifying separate order shapes, fees, recovery across owner loss and review of the first actual write. Retain the existing market and client gates.

## Per-event recovery checkpoint · 28 December 2026

The controlled callback comparison now includes a lost individual step reply. Carry the verified economic boundary into the ordinary managed owner under a proven replay policy. Qualify a real pause, independent new approvals and first actual placement on the same PAPER account. Retain the current external Worker guard until that protocol is verified. Independent history and the full release matrix remain open.

## Snapshot recovery checkpoint · 28 December 2026

The overlap experiment exercised a second fill while a PostgreSQL history cursor was open. The existing paused Worker now waits for publication of its snapshot boundary. Continue RV5 with a subscribed Worker, partial fills, unrelated delivery and a late fee. Prove interrupted callbacks against uninterrupted state for all three implementations. Keep independent market extension and qualification open.

## Worker recovery checkpoint · 28 December 2026

The controlled receipt-only case has a verified pre-socket witness and interrupted publication. Keep RV5 open. Next connect independent callback progress to a genuine paused owner, reconcile concurrent fills and check the first decision and actual write across the required Workers. The controlled receiver grants no authority.

## Covered delivery checkpoint · 28 December 2026

Wave 3 evidence now covers synthetic joint postings, clocks, visible valuation, interrupted delivery and selected historical compatibility. Keep all integrated gates open.

Account-free research now runs on the three local definitions.

Shared top-of-book matching now covers scripted competition and fixed delays. Continue with strategy-driven execution, comparative fill models and durable recovery.

One reference-driven purchase now uses only the selected ordinary spot book. Extend the funded session to strategy-generated instructions. Retain the original entry classifications.

Single-epoch recovery now covers a later valid order, partial fill and independent signal in both modes. Multi-writer and Worker acceptance remain open.

Covered delivery recovery now spans two disposable database losses per mode, a partial equity execution, the ETF and both currency directions. Keep the ordinary and dated simulator gates separate.

Successive simulated writers now have a pinned statement check and an interrupted Journal comparison. Outstanding work includes independent account-wide coverage, competing shared fund authorities and a genuine paused Worker across a market closure.

Complete loss across writer generations is demonstrated for the synthetic covered account. The next boundary is a genuine paused strategy across a closed session with a proved first executable decision. Production history and concurrent writer authority remain open.

## Local extension checkpoint · 28 December 2026

The bounded cash extension passed the public variant. Keep the independent unseen case reserved. Proceed with economic models and clocks while retaining the open Worker, ownership, platform and historical comparison requirements. No market or release gate changed.

**28 December · Universal Trading Engine** · Revision 4 integration has private reader and recovery checks plus a first BTC/USD observation and simulation path. The shared PAPER follow-up covers the first placement after a no-order receipt, both review withdrawals and the stopped-owner regression. Local continuation now covers settled inputs in the private CLI and a separate empty-cluster reconstruction. Join interrupted recovery to new streaming input and a verified Worker handoff. Complete the remaining historical and authority barriers alongside local product integration. Keep the blind extension, calendar and delivery profiles, client parity and single-candidate qualification open. The original 131 verdicts are unchanged.

**28 December · Recovery** · A quarantined replacement Service now reconciles controlled Spot history. Shared PAPER replacements preserve the first sale and stale refusal while stopped. Original Service receipts now cover a lost placement reply. Later contract activations now support confirmed two-book settlement. Next verify independent retention, subsequent funding changes and delivery to a newly authorized Worker. Keep both approval checks.

**2.5.0 scope update · 27 December** · [Execution connection scheduling](docs/adr/0077-execution-connection-scheduling.md) and write-reuse safeguards are included. The current opt-in implementation requires further fault qualification before changing venue defaults. Unfilled cancellation confirmation and first admission after two paused orders extend the backend evidence. Successive postings cover a strategy buy, a personal buy and a strategy sale. External history provenance, partially filled terminals and concurrent authorized callbacks remain open.

**27 December · Execution transport** · Measured latency supports a controlled comparison of demand preparation and combined reuse by cadence. Keep default changes gated on late-reply, stale-socket and restart fault coverage.

**27 December · Spot continuity** · Terminal history and archive rechecks are covered in private fixtures. Next prove independent archive provenance and settlement before any release of a retained hold. Preserve the open shared Worker and authorization gates.

**27 December · Shared PAPER** · [Two acknowledged orders](docs/adr/0074-shared-paper-pair.md) now cover a split between original delivery and replay, a fresh authorized sale and recovery of its receipt. Keep callback-driven recovery, partial executions, fees during handoff and concurrent activation open.

**27 December · Delayed placement** · [Ranged attribution](docs/adr/0072-controlled-spot-attribution.md) now corrects duplicate holds for known local orders in fixtures. Two lost replies now cover a real Journal commit for each strategy. Next handle legitimately absent local evidence without inventing ownership and establish a trustworthy history start. Keep shared event-driven recovery and the product gate open.

**27 December · Priorities after order loss** · [Controlled historical ownership](docs/adr/0073-controlled-spot-origins.md) now covers independently archived receipts and an exact synthetic statement. Next establish trusted retention outside the failed writer, connect discovery to stopped Service recovery, and reconcile prior fills and fees once before considering any balance release.

**27 December · Settlement during pause** · [One held IOC](docs/adr/0071-shared-paper-pending-ioc.md) now connects verified ledger changes to the first approved PAPER sale. Extend the same ownership evidence to multiple orders, partial fills, delayed charges and safe callback handoff. Preserve the independent Spot timing and quantity checks while establishing coverage before the first scan.

**27 December · External bid** · The controlled fee check retains a missing order's peak fee beside three mapped reservations. Continue with original evidence for missing mappings, explicit reassignment and independent history. Require isolated builds for new integrated runs.

**27 December · Shared recovery priorities** · Two unknown GTC histories now settle in separate epochs. [Open inventory replacement](docs/adr/0070-controlled-spot-open-bracket.md) blocks a controlled scan even at an unchanged wallet. Shared IOC recovery now checks both ledgers after two replacements. Continue with unknown attribution, original history coverage, shared resources and a supported pause with economic callbacks. Keep ordinary sending closed during reconciliation.

**Controlled acceptance work** · [Independent principal and time controls](docs/adr/0066-independent-grant-limits.md) and the [operator watcher](docs/adr/0067-controlled-grant-renewal.md) are implemented for the controlled Spot desk. Keep scheduling outside the ordinary Service. The shutdown tests cover a missing final reply and the desktop probe reopens a native result. Manual fills with idle Tasks, concurrent contract reads and private desktop switching now have bounded evidence. Interrupted settlement and two Worker buys now cover a manual order held through two strategy fills. Simultaneous orders and shared PAPER decisions now have process evidence. Next establish independent history coverage beyond the first observation, verify callbacks during pause and shared risk, and qualify protected operator state and deployed controls.

**27 December 2026 · Windows qualification** · Optimized native staging and six build configurations passed with a separate debug desktop. [Whole-build selection](docs/adr/0065-windows-selection.md) and controlled callback comparisons have local evidence. Keep the release blocked until the retained Windows product, dependency and license inventory, actual startup, external database, maintenance boundary, compatible reader and end-to-end execution gates are verified. Continue to defer experimental learning.

**English** · [简体中文](ROADMAP_CN.md)

**27 December 2026 · Current recovery priorities** · [Order continuity and managed Worker recovery](VALIDATION-2.5.0.md#order-continuity-and-managed-worker-recovery) covers remembered open orders and clean PAPER restart through the ordinary Worker entry point. [Same-Service replacement](VALIDATION-2.5.0.md#verified-paper-replacement) now covers two Worker interruptions around a simulated IOC. [Scoped STOP and receipt loss](VALIDATION-2.5.0.md#deterministic-paper-fault-windows) cover a surviving Service and loss of the owner before delivery. Independent expiry blocked recovery before arming. [Repeated clean attachment](VALIDATION-2.5.0.md#repeated-clean-paper-attachment) now covers authenticated inspection after owner loss. [Original strategy identity](VALIDATION-2.5.0.md#paused-contract-identity) is verified in the process fixture. The [single-strategy experiment](docs/adr/0061-paused-paper-authorization.md) now covers two full owner replacements, a fresh empty decision, interrupted receipt delivery and a new simulated sale. Interrupted placement also passed. Qualify coordinated callback recovery. [Expired Task addition](docs/adr/0062-expired-task-addition.md) passed through the native owner and bridge. Verify desktop interaction and active-rights impact. [Controlled Service restarts](VALIDATION-2.5.0.md#controlled-spot-service-restarts) preserve obligations while checking native history. [Counted resource comparisons](VALIDATION-2.5.0.md#counted-resources-after-restart) distinguish C from both bidders after restart. [A synthetic owner](docs/adr/0063-recovered-independent-spot.md) now releases one independent sale under test-only authority. Establish real opening and retention coverage and qualify ranged writers and shared risk. [Revoked cash return](docs/adr/0064-revoked-desk-cash-exit.md) passed with idle books on a connected owner. Qualify sibling reservations through the Service, then extend finite capacity to independent authorization modes. Keep B3, RC3, RC4, E5 and RV5 partial.

**27 December 2026 · Earlier recovery priorities** · [Validation](VALIDATION-2.5.0.md#delayed-fee-evidence-and-first-decisions) covers signed multi-page trade reconciliation, a pending Spot fee in Core and delayed confirmation across Service restarts. Python, Rust and built-in drafts match their controls. Keep B3, RC3, RC4, E5 and RV5 partial. Establish a trusted opening and coverage across writers, ranged order identity and shared risk. Capture a running strategy's image, recover a newly disclosed fee asset through the Service and test authority changes and owner loss at acceptance.

**27 December 2026 · Earlier recovery priorities** · [The controlled sale and external Worker results](VALIDATION-2.5.0.md#independent-sale-and-worker-recovery) move B3 and RC4 to partial. Keep the ordinary account fence while qualifying authenticated history, ranged placements and shared exposure. For RV5, recover a real paused image across whole-Service restarts, then qualify the return to decisions under current authority. The two fixture paths confer no live privilege.

**27 December 2026** · Paused fill selection is a simulated read-only control. Complete the persistent callback and resume protocol before enabling it. Replay checks now cover stale generations, logical row ordinals and ordinary Spot rounding. Depth interval continuity, delay evidence and old dataset comparisons remain open.

**2.5.0 trading priorities** · [Service recovery](VALIDATION-2.5.0.md#service-writer-and-contract-replacement) now covers a controlled interruption of the Service's own writer. Two-contract replay keeps late fills with the original owner. Controlled tests now include a missing first event, a lost strategy cancellation, mixed local and outside orders and four replacement cuts in PostgreSQL. Next test independent resources, incomplete history, renewed cancellation, simultaneous changes during paging and installed clients. [Account quarantine](docs/adr/0046-spot-recovery-quarantine.md) stays in place until independent venue history, resource separation and actual first-write controls are proved.

**2.5.0 in development** · [Windows validation](VALIDATION-2.5.0.md) tracks the frozen control, the missing-order recovery gate and the research and capture work. A controlled writer crash reproduced the missing order. The fixture allocator preserves its ceiling. [Scoped recovery](VALIDATION-2.5.0.md#account-recovery-evidence) covers controlled market replay, a late GTC correction, independent history failures and a multi-order Spot cut. [Terminal dispute handling](docs/adr/0027-terminal-evidence.md) is under controlled validation. Two older readers refused the disputed state. Qualify interrupted delivery across process death, conditional and list obligations, cancellation authority and service recovery before extending it. The [capacity comparison](VALIDATION-2.5.0.md#recovery-capacity) supports further native paging trials. Establish production inventory coverage, attribution through a crash, resource protection, writer-exclusive replay and asynchronous handoff before widening trading scope. Publication, installation and live activation remain separate decisions.

Strategy controls now include adaptive gaps, mixed spread restore and candidate staging. Callback and learning comparisons now cover missing inputs, fresh refits and gap recovery. Keep [online learning Experimental](docs/adr/0044-experimental-learning.md). Prioritize ordinary strategy restart, resource protection and verified order history. Defer mixed learning load measurements until needed for release qualification. Account and instance labels still need installed verification. Exercise STOP evidence and PAPER pages through the installed desktop and multiple real Worker installations before accepting the contract view.

Manual Spot restarts cover a missing reply to placement or cancellation when the order exists in the Journal. Next qualify the absent strategy cancellation record through complete startup and prove independent resource protection with account history. The external bid experiment still refused all three books. Worker file checks are implemented. The economic cursor, lease and paused callback recovery still need integration.

The private source now combines [cancellation evidence](docs/adr/0028-cancellation-evidence.md), [transfer accounting](docs/adr/0029-transfer-accounting.md), [explicit limits](docs/adr/0030-limit-evidence.md) and waiting requests. [Cross-batch claim order](docs/adr/0032-claim-execution-order.md) has controlled replay, transfer and settlement tests. Qualify process interruption and historical compatibility before accepting the accounting phase. The [research revision path](docs/adr/0033-research-revisions.md) has Windows bridge, native library and headless renderer evidence. Verify installed IPC, clipboard, destination selection and cancellation separately. Chart spacing and study timing have component evidence. Resolve packaging exclusions and the incomplete license inventory before product retirement.

**2.5.0 recovery and authority** · Five Spot cancellation cuts and three-book controls are recorded. Keep account protection until external ownership and independent funding are proven. A [private extension](docs/adr/0038-private-grant-extension.md) preserves current contracts through manual renewal and position takeover. The [takeover guard](docs/adr/0037-position-takeover-review.md) now checks the retirement digest inside Core. The process checks now cover the old-term crash, the two active Workers and a transfer lookup after restart. Qualify whole-machine clock recovery, the next activation after a transfer, missing replacement refusals and [scoped STOP](docs/adr/0036-scoped-stop-identity.md) through a whole-Service restart.

**2.4.0** · Position transfers preserve lot costs and fees. The desktop distinguishes contract activity from unconfirmed orders and suppresses console windows for native status queries. Polymarket diagnostics now classify ambiguous replies without retrying the order.

**Worker integration** · Implemented in the candidate. Controlled execution is covered separately from user-operated live acceptance and upgrade.

**Candidate follow-up** · Emergency dispatch, idle probes and shared account status are implemented. Pending work includes combined outage validation, user desktop acceptance, local service registration and post-upgrade verification.

**2026-12-21** · Local database diagnostics and account strategy totals are implemented in candidate source. Real Polymarket read access passed. Local handoff, authenticated service recovery and the full execution lifecycle remain open. [Validation](VALIDATION-2.3.1.md)

## 2026-12-21 · Owner risk controls · Unreleased candidate

[ADR-0011](docs/adr/0011-owner-loss-controls.md) Owner controls have targeted coverage. UI-01 remains open. [ADR-0012](docs/adr/0012-desk-cancellation.md) Simulated writers cover cancellation across Grant renewal. Next checks cover disposal of positions filled after expiry, uncertain commands and interrupted first openings.


The public baseline is 2.3.1. Priorities do not imply delivery dates.

Use [ADR 0009](docs/adr/0009-ledger-forward-recovery.md) for post-write recovery. Repeat the controlled lifecycle with tools/check_desk_funding.py and verify original receipts and balances across cold recovery. New LIVE service recovery and fault injection remain open.

## M1 · P0 · Desktop 2B Funding and Risk (UI-01, in progress)

UI-01 is the highest priority. G01 fixed backend funding and valuation behavior in controlled Spot tests. Desktop acceptance remains incomplete across F01–F12 and U01–U08.

### Acceptance criteria

- Users can make an initial allocation, add funds, split funds and return funds from the desktop. The interface shows the resulting balances, profit and protection status.
- After reconnecting, users can retrieve receipts and verify the outcome of each funding operation.
- Simulation and Live permissions remain separate. Simulation access grants no Live authority.
- Record passing results for all desktop acceptance cases F01–F12 and U01–U08.

### PAPER-01 · Planned · Restart an unchanged Paper strategy from the desktop

After stopping a strategy, the user should be able to choose Start strategy and confirm locally when the version, code, settings and Paper account are unchanged. Require neither Agent resubmission nor a separate manual grant. Resume only the selected strategy, preserve its Paper ledger and leave Live unchanged. See current limitations and acceptance criteria.

### POLY-01 · Principal support in source, service and contract integration open

Verify service restart. Design continuous contract funding with separate approval for trading. See POLY-01.

## M2 · P1 · Per-instrument precision and quantity limits (PREC-01, implemented in candidate, live rule transitions unverified)

PREC-01 retains the current eight-decimal fixed-point representation. At initial connection and whenever rules change, adapters must use exact decimal arithmetic to check each instrument’s tick size, quantity step, price range and maximum order quantity.

### Acceptance criteria

- Distinguish trailing zeros from significant decimal places. If rules are missing or a value exceeds the supported range or precision, block new orders for that instrument. Report the field, original value and supported range. Never silently truncate values or automatically change prices.
- Keep cancellations, execution reports and reconciliation available for existing orders. Increase and then decrease precision requirements for one instrument and verify that restrictions follow the new rules without affecting other compatible instruments.
- Test `1e-8`, `1e-9`, `1e-10`, `1e-12`, the maximum representable quantity and one step beyond it.

## Optional follow-up milestones

These proposals are unscheduled and do not gate the current candidate.

| Milestone | Priority | Completion criteria |
| --- | --- | --- |
| M3 · Automate critical regression tests | P2 | Run both [G01 funding scenarios](tools/check_desk_funding.py) and the late Spot FIFO fill case in one isolated run. Report each result and check recovered and replayed balances and costs against the defect log. |
| M4 · Check dependencies and performance | P2 | List dependency changes against the [third-party manifest](release/third-party-manifest.json). Run the [callback performance check](tools/check_callback_performance.py) on the baseline and candidate with identical inputs and environment. Save both results and their differences. |
| M5 · Rehearse the release process | P3 | Follow the [build guide](release/BUILD.md) to build, package and install the candidate. Verify the installed version against the release notes and record the commit, artifacts and verification results. |

Polymarket transaction hash order may differ from chain order. Cross-order FIFO and loss commitments still need comparison across continuous processing and recovery. Missing replies, interrupted first openings and prior-account handover require fault injection.

## Archive an unused Polymarket service · unreleased

Open work includes the full local wizard and new opening on a disposable profile. [ADR-0013](docs/adr/0013-polymarket-handoff.md)

## Desktop market data library

Deferred desktop work: live viewing, automatic viewer subscriptions, historical provider downloads and a new file picker. Keep recording and catalog review available independently.
