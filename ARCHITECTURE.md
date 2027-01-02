# Myrmeon architecture

The development MCP catalog now advertises [strategy-bound Paper stop eligibility](mcp/README.md#tool-audience). Default Parent scope, native request syntax and Quant grants remain unchanged. This is a source change only.

## MCP client roles in development

[ADR-0233](docs/adr/0233-mcp-tool-audience.md) separates role eligibility in tool discovery from capability grants at dispatch. The SDK serializes the audience alongside standard operation hints. Requests carry no new role parameter.

[ADR-0234](docs/adr/0234-synchronous-research-receipts.md) binds the original arguments and returned payload for designated synchronous research commands. Asynchronous jobs keep their existing independent lifecycle.

[ADR-0235](docs/adr/0235-local-position-observations.md) keeps optional historical positions separate from current cash, execution and venue refresh.

[ADR-0236](docs/adr/0236-verified-research-pages.md) binds original Markdown pages to an existing external experiment and the caller's principal. The client cannot select a filesystem path.

## Backtest diagnostics in development

[ADR-0232](docs/adr/0232-backtest-diagnostics.md) records why the task owner stores bounded events with each task and why a separate research read skips recovery. The observer never controls Replay. Only existing outcome and report verification paths establish completion.

## Existing architecture decisions

[ADR 0231](docs/adr/0231-order-reservations-and-recovery.md) binds continuous sends to their originating session and separates previews from authority changes. Service reviews applied cancellation ambiguity and Spot exposure per placement. Durable recovery of an open remainder, operator permissions and rejection provenance each use their own evidence.

[ADR 0230](docs/adr/0230-contract-closure-and-report-review.md) binds historical exits to their original generation. Delivery counts protect the incoming batch while the Service rechecks each installed order against its own reservation, authority and risks before the Gateway writes.

[ADR 0229](docs/adr/0229-mcp-observation-and-control.md) separates MCP connection diagnostics, public capture actions, Paper lifecycle review, live local reads and proposal delivery.

[ADR 0228](docs/adr/0228-exit-and-task-identity.md) extends first-write review to delayed strategy exits. Desktop actions retain the underlying order, request or recording identity across asynchronous updates. The markets directory and library use shared read models, independent of account grants.

[ADR 0227](docs/adr/0227-order-review-and-release.md) applies order-level review to local admissions and known writer facts. The shared order review uses the installed reservation and its current dependencies. The Core validates proof of non-delivery before any release, including during replay.

[ADR 0226](docs/adr/0226-placement-revalidation.md) separates historical proof updates from the validity of a queued manual or Worker order. The writer checks each order against renewed evidence under the existing gate. The read model derives local refusal details from verified transport facts.

[ADR 0225](docs/adr/0225-reservation-overlap.md) separates local holds from changes that invalidate a venue observation. Capacity includes current reservations while inventory evidence keeps its original version checks.

[ADR 0224](docs/adr/0224-desktop-review-continuity.md) carries the active writer's optional idle interval through desktop preview and confirmation. The client retains the reviewed command and original financial facts. The private controlled desktop binds the existing service and grant without granting LIVE authority.

[ADR 0223](docs/adr/0223-idle-contract-review.md) uses the active writer's existing record of consecutive empty decisions to validate a contract preflight. The writer retains the reviewed revision and rechecks the grant and authorization. The durable financial revision continues advancing.

[ADR 0222](docs/adr/0222-controlled-desk-owner.md) separates the service configuration digest from the current private operator's credential binding. Ordinary controlled Spot and prediction desks resolve both through the native writer. A display receipt never authorizes a posting or order.

## Desktop execution

[ADR 0218](docs/adr/0218-order-review.md) separates ticket preparation from approval and limits historical rechecks. Desktop review state is disposable. Durable ledger records and economic checks remain native. [ADR 0219](docs/adr/0219-historical-monitor.md) defines the separate schedule for a recovered order that lacks current evidence.

## Reviewed additions and scoped reads

[ADR 0221](docs/adr/0221-strategy-membership.md) binds a new strategy to the current grant inside its first activation. The current generation preserves the command history needed to validate the expanded list after restore. Existing strategies keep their leases.

The [desktop changes](docs/post-250-review.md) isolate records and observations at their source. Pending activity filters the original account index with a versioned cursor. Market observations belong to individual reader bindings. The About page reads running build evidence inside the native window independently of the Python dispatcher.

## Account cash in development after 2.5.0

[ADR 0220](docs/adr/0220-account-funded-contracts.md) separates strategy attribution from principal allocation. A reviewed activation can create a zero-principal book. Orders draw eligible cash atomically and retain exact source amounts for replay. The balance display uses an expiring owner observation and grants no spending authority.

## Contract closure and cash

[ADR 0217](docs/adr/0217-contract-cash.md) separates durable contract closure from the release of individual order holds. Availability and journaled draws share the same book eligibility checks.

## Idle cash after expiry

[ADR 0216](docs/adr/0216-expired-cash.md) separates the right to submit from eligibility to supply free quote. Preview, worker sizing, admission, account observation and replay use the same ledger pool.

## Request dependencies

[ADR 0215](docs/adr/0215-request-dependencies.md) separates a retained order, the current resource observation and a full audit. Core checks the action and affected inventory. Service adds missing order references, authority and durable journal state. The gateway checks the bound permit and the latest immutable projection of unconfirmed predecessors at the first write. The same crossing and FIFO rules apply to manual and Worker entry. A bounded, unconfirmed increase in matched quantity can remove eligibility for a related action without creating credit. A finalized receipt outside the original binding or remaining liability is preserved through a later incomplete scan. A background history lookup cannot resume an account or release a hold. The public market Reader runs independently of execution.

## Market capabilities and retained obligations

[ADR 0214](docs/adr/0214-market-visibility.md) separates program capability from per-account grants, reader state, local funding and the ability to submit one specific order. The local operator and the research tool share catalog discovery. Only the local owner sees private account rows.

## Offline Windows maintenance

[ADR 0213](docs/adr/0213-offline-maintenance.md) separates an offline version switch from the economic shutdown protocol. The application retains its selector pin until exit. Only the regular installer publishes a replacement.

## Individual continuation, current observations and cash

[ADR 0212](docs/adr/0212-shared-recovery.md) extends the send path. General Service readiness and one resumed strategy's lease are different states. A reader may serve a verified resumed Worker without unlocking other Workers. The Supervisor checks both the ready file and current owner. Service pairs the previous running record with the input cursor, checkpoint and current contract before releasing a new session. The gateway binds this lease through first write. Replaying the Journal cannot itself cause a placement.

Desktop refresh fans out to the exchange read and the current Service account watchdog. Completion is bound to the requested writer and read ticket. Core posts a single reservation against participating free balances. Accepted events include source postings when a book draws from another. Checkpoints preserve each book's signed net contribution and require a zero sum. A late fee is a settlement fact, independent of a future placement decision.

## Order scope and recovery

[ADR 0211](docs/adr/0211-order-isolation.md) separates the scope of an order from the owner of its send authority. Core classifies outstanding reservations. Account observations supply normalized exposure and funding evidence. Service binds one request or one active strategy lease to the current writer, checks journal durability, then Gateway validates the exact placement at first write. The durable ledger remains authoritative after a crash. Status files and labels never authorize a placement.

The personal recovery projection can show `personal_review_ready` with `ORDER_RESERVES_RETAINED` and `economic_restore_complete=false`. A matching resumed writer can start a Reader. This projection grants no strategy restart, full account proof, withdrawal or new trading permission.

## Native evidence and reviewed recovery in 2.5.0 rebuild 4

[ADR 0210](docs/adr/0210-independent-spot-limits.md) extends the native Spot decision. A verified one-pair account may supply a complete cut. The owner binds the approved GTC or IOC limit to account history and both valuation references. Core conserves local holds and additional unmatched exposure, excludes crossing orders and verifies remaining debits after partial fills. A conflicting pending proposal can invalidate the prior permission through the first write. Historical readers retain the earlier rules.

[ADR 0209](docs/adr/0209-native-history-and-reviewed-continuation.md) extends the Service, Core and Gateway contract. A trusted original inventory and bidirectional native reconciliation anchor the account. Core independently checks each book and the full shared exposure. The writer holds a one-use decision through first-byte checks. A separate account record prevents a matching stale Journal and epoch from reopening a used range. Only the exact activated strategy may consume its approval. PAPER restoration projects the original subscribed observations and independently checks the callback transition. The ledger alone posts a first deferred fee. See [configuration and limits](docs/controlled-execution.md).

## Controlled execution and recovery in 2.5.0 rebuild 3

The [independent Spot proof](docs/adr/0206-controlled-spot-isolation.md) belongs to one funded decision and expires at the first-write boundary. The [native range](docs/adr/0207-native-client-session.md) belongs to an exclusive writer and stores contract bindings for historical identification. Neither mechanism permits a tag to resolve a disputed order. The [reviewed PAPER callback](docs/adr/0208-reviewed-paper-events.md) consumes verified economic observations while sending stays closed. The Service owns financial postings. The Worker owns recoverable strategy state.

## Private development · After the 2.5.0 distribution

[ADR 0204](docs/adr/0204-paper-range-renewal.md) separates the confirmed client ID ceiling from a pending extension and protects the writer handoff. [ADR 0205](docs/adr/0205-interrupted-paper-workers.md) distinguishes same-Service Worker replacement, stopped ledger recovery after Service loss and reviewed partial settlement.

## Private development · Closing a writer and reading a portfolio

[ADR 0203](docs/adr/0203-repeated-paper-settlement.md) binds a repeated PAPER pause to the order's original Worker. The Journal proves settlement across adjacent writers. The new Worker verifies the earlier sealed decision before the first fresh decision, and the shared Gateway checks the original deployment and both approval pairs at the first placement.

[ADR 0202](docs/adr/0202-paper-ownership-and-program-selection.md) adds PAPER namespace ownership, custody checks on transferred fills, subsequent verified pauses and installed writer selection. [ADR 0200](docs/adr/0200-program-boundary.md) defines a compatible change between two stopped inventories. [ADR 0201](docs/adr/0201-local-volume-and-returns.md) fixes a listing's tier at admission and computes research returns from paired movements and historical marks. A report cannot change buying power or permit execution.

## 29 December 2026 UTC · Local writer and recovery evidence

[ADR 0199](docs/adr/0199-local-writer-and-resume-evidence.md) binds opt-in simulator registration, shutdown handoff, independent payment evidence and the review of one PAPER installation. The review prepares a request. Only the existing execution state machine can activate a Worker. The covered local wallet, finite cash simulation and offline repair have distinct persistence boundaries. None can switch an active database writer.

## 29 December 2026 · Safety fixes after Build 06

[ADR 0197](docs/adr/0197-paused-replacement-publication.md) lets a controlled registered PAPER owner finish a reserved Journal replacement while paused. A separate wallet history must already name the exact successor. Core checks restored perpetual totals against installed executions by strategy, market and position side. It retains separate Spot order and trade times. Redemption replay checks each CTF burn against its debit.

[ADR 0198](docs/adr/0198-selection-and-owned-files.md) binds the Windows rollback target to the actual prior selection and limits removal to verified installed content. The [notice checker](tools/collect_third_party_licenses.py) compares each component and its files separately for each distribution. Evidence and limits apply to development sources after Build 06.

## 29 December 2026 · Returning revoked Spot inventory

The [funding bridge](desktop/bridge/funding_actions.py) rebuilds the reviewed quantities before submission and routes only the controlled operator request. The ledger remains the authority on free lots and receipt durability.

[ADR 0194](docs/adr/0194-revoked-spot-inventory-exit.md) adds a controlled Spot return alongside the flat cash exit. The operator binds one source and quantity to a current financial revision. Core moves FIFO lots to the original desk and reserves them until the Journal acknowledges the posting. Revocation persists. Ordinary order routing and grant entry are unchanged.

## LIVE Trading Records · 29 December 2026

[ADR 0193](docs/adr/0193-live-records-snapshot.md) binds the visible page and three summaries to one read-only Journal snapshot and one replay. The native projection is request-scoped. The bridge verifies the complete group before returning it to the screen. Individual contract queries retain their own ownership checks.

## Shared PAPER with completed and untransmitted orders · 29 December 2026

[ADR 0192](docs/adr/0192-mixed-paper-history.md) adds a pre-apply partition of a full ordinary replay into proven risk refusals and orders with distinct venue terminals. Only the existing version 2 shared pause can use the mixed result. No new approval, ledger or event type is required.

## PAPER record ownership and desktop history identity · 29 December 2026

[ADR 0191](docs/adr/0191-paper-stream-writers.md) scopes ordinary simulated writer exclusion to the connected Journal stream and open simulator files. A second lane with independent records may reuse the same account label. Existing capital checks, lane leases and recovery rules still apply. Trading Records verifies the local lane and full historical identity before returning a page to the caller.

## Shared PAPER recovery after risk refusal · 29 December 2026

[ADR 0190](docs/adr/0190-unsent-shared-pause.md) separates complete proof of pre-transport risk refusals from simulated venue terminal coverage. Only version 2 shared pause recovery can use the new proof to qualify a fresh launch. The existing Worker and Gateway approvals remain scoped to one target and generation.

## Shared reservations during a recovery · 29 December 2026

[ADR 0189](docs/adr/0189-shared-reservation-recovery.md) keeps pre-installation reservations visible in recovery and separate PAPER quote fees in the wallet projection. Original order, fill and account observation identities determine which debits still count. A recovered balance never reactivates a Worker.

## Earlier local approvals and simulator responses · 29 December 2026

[ADR 0188](docs/adr/0188-prior-cash-receipts.md) extends the offline missing-acceptance review. The reader checks prior responses against their own admission states and rejects inconsistent final scope before returning an unresolved handoff.

## PAPER status after an interrupted resume · 29 December 2026

[ADR 0187](docs/adr/0187-paper-interrupted-stop.md) separates persisted evidence of a past pause from current Worker completion. The status view suppresses stale clean and restore flags while a resume is pending. The private fee replay fixture also recognizes a fully proven refusal by a closed send gate. Both rules leave send authority unchanged.

## Static perpetual receipt ownership · 29 December 2026

[ADR 0185](docs/adr/0185-static-perpetual-receipts.md) binds an additional fixed USD-M book to its reviewed activation and current registered lane. The link comes from contract history. The Service and Journal still determine the selected order and settlement. A historical read cannot authorize an order or resume the account. [ADR 0186](docs/adr/0186-contract-history-refresh.md) permits a new first page after explicit refresh, a verified forward move and fresh Service coverage. The prior history is discarded as a unit.

## Registered inputs in the desktop · 29 December 2026

[ADR 0184](docs/adr/0184-registered-spot-inputs.md) carries a local checksum, source alias and exact Spot strategy reference into the existing receipt protocol. Discovery performs no data transfer. The existing backend enforces the source and simulation checks.

## Binary outcome identity · 29 December 2026

[ADR 0183](docs/adr/0183-outcome-identity-before-payout.md) shares the CTF token comparison between resolution and receipt verification. The PositionManager reader checks both positions against the same condition before reporting wallet balances.

## Isolated prediction settlement · 29 December 2026

[ADR 0182](docs/adr/0182-scoped-paper-resolution.md) preserves the Backtest observation format. Isolated PAPER Replay binds a supplied outcome to its instrument, run and timeline and restores strategy state between decisions.

## Stopped PAPER fee comparison · 29 December 2026

[ADR 0181](docs/adr/0181-paper-risk-veto-replay.md) extends only the test adapter's stopped comparison to the Gateway risk veto. It preserves the reason recorded at the original attempt and requires the other orders' venue terminals.

## Spot PAPER continuity · 29 December 2026

[ADR 0180](docs/adr/0180-paper-spot-book-gap.md) reuses the Service book-gap map across Reader replacement. The shared Gateway advances the resumed strategy's risk epoch before its first write so that restoring a snapshot cannot revive a queued placement.

## Session lifetime during PAPER release

[ADR 0179](docs/adr/0179-shared-paper-first-sessions.md) keeps the verified Worker and execution Reader close indicators with the shared PAPER release until the first positive placement write. Ingress can block a queued write before the Service handles the disconnect. A replacement connection cannot validate the prior session.

## Stopped inputs and conditional cancellation · 29 December 2026

[ADR 0175](docs/adr/0175-stopped-paper-input-gap.md) compares private and durable progress on a stopped shared PAPER installation. [ADR 0176](docs/adr/0176-conditional-cancel-readback.md) carries existing execution facts into USD-M cancellation lookups without changing the recorded intent. [ADR 0177](docs/adr/0177-unsent-account-review.md) keeps a cold inventory conflict binding during personal account review.

## Missing simulated receipt · 29 December 2026

[ADR 0174](docs/adr/0174-lost-simulator-receipt.md) preserves strict auditing while permitting a separately checked Journal acknowledgment in a read-only comparison.

## Contract products · 29 December 2026

[ADR 0173](docs/adr/0173-contract-products.md) distinguishes claim lots from perpetual collateral while preserving the original order binding.

## Position fragments · 29 December 2026

[ADR 0172](docs/adr/0172-transfer-recovery.md) derives remaining transfer bounds by original fill and strategy. The offline reader cannot open a trading session.

## Offline continuity · 29 December 2026

[ADR 0171](docs/adr/0171-interrupted-archive.md) connects the comparison reader to a separate post-interruption observation of actual history bytes. It cannot select a writer.

## Economic checkpoint publication · 29 December 2026

[ADR 0170](docs/adr/0170-checkpoint-pointer.md) retains the verified predecessor across recovery and publication under the existing writer lock. The Journal remains authoritative.

## Historical input verification · 29 December 2026

[ADR 0169](docs/adr/0169-controlled-archive.md) binds local historical files to a pinned controlled stream. Verification is offline and independent of the running writer.

## Offline checkpoint reconstruction · 29 December 2026

[ADR 0168](docs/adr/0168-offline-rebuild.md) rebuilds an absent checkpoint only on a retained controlled copy. The result contains a read-only comparison at the later sealed event. No running writer consumes it.

## Closed-copy verification · 29 December 2026

[ADR 0167](docs/adr/0167-closed-copy.md) preserves the verified shutdown seal after confirmed exit and compares the original STOP against the replayed close offline. The result is read-only.

## Worker input recovery · 29 December 2026

[ADR 0166](docs/adr/0166-worker-suffix-integrity.md) requires a matching published input cursor and intact retained frames across Worker replacement. It preserves the existing file format.

## Competing native child orders · 29 December 2026

[ADR 0165](docs/adr/0165-recovery-child-identity.md) includes verified matching-engine child orders in the existing batch conflict check. A numeric execution ID and a list or algorithm number use separate namespaces.

## Spot ownership and interrupted control · 29 December 2026

[ADR 0164](docs/adr/0164-spot-origin.md) extends Spot contract reads across books using original fills. Shared settlement stays at book scope. The read grants no order or transfer authority.

## Cancellation across native writer changes

[ADR-0161](docs/adr/0161-native-cancel-tails.md) extends the existing order-level restriction to newly covered native parents across Spot, USD-M and prediction books. Multi-epoch images containing those orders require explicit cancellation history. The original plain Spot format remains for plain Spot accounts. Verified shutdown preserves prior uncertainty. A strategy order without a durable cancellation record can still have reached the venue. The ordinary personal dispatch barrier remains separate. [ADR-0162](docs/adr/0162-capital-cancel-history.md) uses that same order history when deciding whether capital may move around a resting reservation.

## Registered PAPER wallet ownership

[ADR-0160](docs/adr/0160-registered-paper-pools.md) extends the controlled Windows Service with a parent-provisioned registry. One economic wallet owns a set of route keys, one installation and one lane. A separately retained wallet record advances before the lane boundary, Journal and publication. On cold reopen [ADR-0195](docs/adr/0195-registered-wallet-reopen.md) also checks all retained wallet digests against the published lane boundaries once before restoring the cursor. Read-only inspection of an interrupted event checks every reserved digest and the observed SQL history. Independent groups do not coordinate after exit. This fixture adds no product license or order confirmation.

## Capital risk at first write

[ADR 0159](docs/adr/0159-queued-capital-risk.md) binds each leased placement to the gateway's account risk revision when queued. An intervening restriction or observation of an ambiguous write retires the older placement. A fresh order must pass the current checks. Personal deadlines and cancellation rules retain their original scope.

## Selected historical order status

[ADR 0158](docs/adr/0158-terminal-contract-status.md) verifies the unique retained admission of a terminal native order when reading a replaced subscription. Only selected STATUS can use this proof. The cancellation index continues to track open orders.

## Prediction redemption recovery

[ADR 0157](docs/adr/0157-redemption-recovery.md) keeps native finality checks in the adapter. The Core and Service share the conversion from a finalized receipt to burns, cash and gas. Recovery checks the retained receipt and the completion marker for a reserved plan. STOP still permits a final observation of earlier activity.

## PAPER perpetual maintenance recovery

[ADR 0156](docs/adr/0156-paper-breach-recovery.md) shares the position calculation between execution and Journal replay. Snapshot recovery checks the retained requirement and effective STOP separately so a later fill can change the current position without moving the first breach.

## Stopped PAPER receipt delivery

[ADR 0155](docs/adr/0155-detached-paper-refusal.md) separates an ordinary stopped observation from an isolated test owner with independent original evidence. Only after the previous Service and Worker have exited can that fixture advance one managed receipt. It cannot start the strategy, renew authority or change the accepted decision.

## Original Spot contract settlements

[ADR 0154](docs/adr/0154-spot-contract-settlements.md) ties settled movements, recorded fill fees, order holds and surviving lots in the book to the placing contract. The account and strategy retain shared obligations. Before showing the Spot summary, the desktop checks that the selected Service order matches and the Journal page covers the Service durable prefix and any reported economic sequence. This read-only comparison adds no order-path checks.

## Covered PAPER ownership on Windows

[ADR 0152](docs/adr/0152-windows-paper-pool.md) adds a machine-wide claim to the existing lane and wallet locks. Process exit releases the claim. Restart eligibility still depends on the original paused evidence and reviews.

## One wallet across registered books

[ADR 0150](docs/adr/0150-registered-portfolios.md) compiles validated security and currency books into one existing local program. The SDK checks joint visibility. Replay orders books and clocks. Core checks schedule coverage and applies reservations and deliveries once. The controlled Service accepts a separately pinned snapshot through its existing owner protocol.

## Delivery after the market cutoff

[ADR 0149](docs/adr/0149-delivery-clocks.md) separates settlement time from quote visibility. The native catalog still checks the original operation, profile and scope. A reconstructed report must match the retained digest before another delivery clock can post obligations. A queued arrival blocks this path. A stale mark can leave valuation incomplete even after both ledger legs post.

## Registered market data in local simulations

[ADR 0148](docs/adr/0148-registered-snapshots.md) binds an active book receipt to one operator-selected market without a second persisted tape. The dataset SDK reprojects the original and compares the complete Replay report. Both paths use the same [native readiness and strategy checks](native/myrmeon-runtime/src/local_depth/simulation/catalog.rs). The receipt and operator scope remain outside the strategy input. A change in an unseen quote invalidates the outer selection without changing the visible history.

## Controlled prediction history

[ADR 0153](docs/adr/0153-controlled-claim-receipts.md) adds pre-loss transaction identities to the closed loopback recovery scan. The parent commits to the original receipt. Only the verified receipt can supply a fill. Simultaneous omission from the two indexes remains a blocking disagreement.

## Controlled USD-M history comparison

[ADR 0163](docs/adr/0163-controlled-usdm-child-history.md) adds a separate version 2 synthetic history for triggered whole-side stops. The independent commitment includes both the terminal market child and its parent link. The journaled activation and already booked fills must agree with that link. A startup with a pending order correction defers the history decision until the corrected prefix is available. Version 1 continues to check LIMIT IOC. [ADR 0178](docs/adr/0178-partial-stop-history.md) covers a partially filled, canceled MARKET child in version 2 when the latest recorded operator attempt and independently observed execution agree. The surviving position and its margin must still reconcile. Both profiles remain controlled only.

[ADR 0151](docs/adr/0151-controlled-usdm-execution-custody.md) binds the finite synthetic scan to a separate parent capture made before response delivery. Even matching pages and catalog cannot clear a missing execution or a changed commission. The commitment is scoped to one account and run.

[ADR 0147](docs/adr/0147-controlled-usdm-history.md) adds a bounded read-only comparison to the synthetic perpetual adapter. It can discover completed orders even when every local order number is gone. Unowned executions remain external and block recovery. A failed historical check cannot be overridden by a matching balance or a recent funding statement. Historical terminal rows remain separate from the count of working orders.

## Economic reconstruction without a local owner

[ADR 0146](docs/adr/0146-frozen-custody.md) defines an independent PAPER evidence path. It verifies historical reviews against their original requests and reconstructs each Worker receipt and ledger transition in process. Only a FROZEN report and an optional isolated Journal can result. The ordinary Service still validates live reviews and the original local head. A historical approval cannot re-enable trading.

## Rebuild a paused PAPER Journal

[ADR 0145](docs/adr/0145-paused-journal-replacement.md) separates reconstruction of a dated event stream from permission to run the strategy. The controlled Service checks an independent archive against the original owner and regenerates the economic events using the same program, receipt and pause rules across instruments. A different database gets a paused head with no current approvals. The next Worker needs three fresh references. An uncertain boundary or missing evidence keeps the owner blocked.

Backtest prediction settlement also validates the observed result against the claim, inventory, owner, time and payout before posting or replay. A retained checkpoint can verify the recorded fields but cannot independently reconstruct a pre-burn book.

## Independent discovery of prediction executions

[ADR-0144](docs/adr/0144-prediction-log-comparison.md) adds a bounded second index for the local controlled native adapter. The Service compares the registered trade listing with two reads of finalized wallet events, then uses the same receipt checks and economic identities as direct recovery. Index disagreement can block recovery even for a fully attributed execution. The history observation does not create financial facts.

## Historical prediction fills

[ADR-0143](docs/adr/0143-prediction-fill-history.md) adds a separate controlled comparison of registered-condition trade pages, finalized wallet logs and local executions. The comparison can block recovery. It supplies no trade to the settlement engine. A fresh personal recheck must also pass this comparison.

## Working prediction orders

[ADR-0142](docs/adr/0142-prediction-wallet-inventory.md) separates direct proof of local orders, the controlled wallet view and historical account coverage. The native adapter compares all pages against validated orders and fills. The core can reject attribution. The Service publishes the remaining evidence and preserves the original failure when an eligible personal recheck succeeds. A wallet scan cannot supply reverse history or a send grant.

## Stopped PAPER observation

The [startup observer](docs/adr/0141-stopped-refusal-observation.md) links a pending private input to an observed rejection only for diagnostics. It reads bounded local evidence once for a stopped, verified installation. It cannot consume the proposal or infer receipt delivery. Command history and authorization stay unchanged.

## Ordered refusals and contract history in private development

The [Service and Worker](docs/adr/0139-pending-receipt-identity.md) bind an ordered local PAPER refusal to its proposal and assigned bytes. Retention ends at the verified input checkpoint or Service loss. An isolated test copy has no production authority.

The [contract history reader](docs/adr/0140-contract-history.md) holds one Journal revision while the user moves between orders, fills and decisions. Order attribution comes from admission. Contract replacement and a late fill do not move the order to another strategy.

## Account evidence in 2.5.0 development

[ADR 0137](docs/adr/0137-wallet-funding-history.md) checks continuity from wallet to native income and back. New wallet funding is validated across the affected books before posting. Funding rates remain observations.

[ADR 0138](docs/adr/0138-order-attribution.md) keeps the account order index and original capital owner together. The desktop uses a unique admission binding for a read-only receipt lookup. A strategy label never grants personal order controls.

## Pending release refusals

[ADR 0136](docs/adr/0136-pending-refusal-durability.md) requires the session writer to sync a pending release refusal and its ordered prefix before a socket write. Checkpoint verification also requires durable input coverage and successful eviction. Input persistence, receipt consumption, accepted decisions and gateway authority remain distinct.

## Linear perpetual margin

[ADR 0135](docs/adr/0135-perpetual-configuration.md) binds Replay and Service to one margin reader. Fixed books share that policy. The normalized base quantity implies a multiplier of one. Durable snapshots keep their original decoder.

## Reverted redemption fees

[ADR 0134](docs/adr/0134-reverted-redemption-fees.md) separates finalized wallet costs from share disposal. An observed revert paid by this wallet leaves the fee in account reconciliation, denominated in exact wei. A single transaction identity covers all outcomes. A pending fee blocks further reservations and withholds net performance across the domain. Share holds survive until independently resolved.

## Perpetual wallet history and strategy results

[ADR 0133](docs/adr/0133-perpetual-funding-coverage.md) requires every known funding key within a new native window, including payments previously booked from a wallet statement. The account owner checks the full staged wallet and updates its cutoff only on acceptance. An unresolved perpetual observation makes net realized performance unavailable while preserving posted amounts.

## Local selection and stopped PAPER recovery

[ADR 0129](docs/adr/0129-local-market-capabilities.md) puts catalog validation and the capability digest in Replay. Desktop and MCP display the same filtered projection. The operator and SDK can submit an ID and operation against an exact digest. Cash and dated delivery retain distinct execution models.

[ADR 0130](docs/adr/0130-stopped-unsent-order.md) limits zero-byte evidence to stopped recovery in the shared PAPER fee test owner. A local release cannot stand in for a venue terminal or a fresh pause.

The [source archive and adapter boundary](docs/adr/0131-source-retention.md) separate exact originals, searchable fields and validated observations. In catalog version 2 a venue and listing identify terms. A feed alias identifies the provider's data. Multiple aliases can describe one listing and a single alias can cover many venues. A desktop study accepts only an explicit observation or backtest and returns a bounded summary. Import visibility and the catalog of preconfigured strategies are independent.

[ADR 0132](docs/adr/0132-large-bar-datasets.md) binds the exact original, mapping and normalized pages into a single research registration. Replay validates adjacent Bar groups before publication. Time-limited reads preserve the nanosecond visibility boundary on the MCP wire.

## Shared PAPER before a first write

[ADR 0128](docs/adr/0128-shared-zero-prefix.md) retains the shared release across a zero-byte opening attempt. The Service tracks both the decision identity and the later terminal Core sequence. A fresh order requires confirmation of that sequence, current Worker evidence and the original approvals. The Gateway independently checks the first actual write. A rejected proposal leaves the accepted receipt cursor intact.

## Interleaved signals

[ADR 0127](docs/adr/0127-signal-stream.md) binds two ordered, independently validated books. The [observer](native/myrmeon-runtime/src/local_depth/simulation/signal.rs) retains native EMA state and can publish without a trading quote. Only a new target book can consume a pending sample. The [stream](native/myrmeon-runtime/src/local_depth/simulation/stream/cross.rs) passes eligible actions to existing spot admission, matching and accounting. Recovery reuses historical receipt and Journal verification. The stream has no provider transport.

## First shared write after a hold

The [managed PAPER review](docs/adr/0126-shared-write-review.md) uses the Service's verified checkpoint and retained Worker inputs to check the candidate when a placement follows an empty decision. The Gateway keeps the stopped installations separate from the advancing candidate. It rechecks the original proof and checkpoint for every owner outside the STOP mutex until the first positive byte.

## Charges after strategy execution

The [strategy fee protocol](docs/adr/0125-program-fees.md) separates BOOK decisions from signed charge changes on a known fill. Core owns the reservation, debt and cost basis. An active child and host compare the same admitted order history and fee projection. A stopped or paused owner may post eligible facts without a new Worker receipt. A verified resume restores that projection before the next visible book.

## Inspecting a frozen publication

[ADR 0124](docs/adr/0124-publication-inspection.md) separates the observed economic report from the published Worker receipt. The controlled read-only process reconstructs the expected reservation from a separately witnessed input and returns only the matching state. It cannot publish, recover a lease or submit orders.

## Dated PAPER persistence

The [private Service and Journal protocol](docs/adr/0123-covered-service-journal.md) records the same session that processes a strategy observation or a settlement clock. The durable SQL prefix, management version and last acknowledged Worker receipt advance separately. A new clock can move the first two while the Worker stays paused. A torn publication freezes the lane.

## Controlled PAPER owner

[ADR 0122](docs/adr/0122-covered-paper-pause.md) adds a feature-gated [Service lifecycle](native/myrmeon-runtime/src/service/covered_paper.rs) around the local program stream. It separates the last confirmed Worker receipt from delivery progress. [Review checks](native/myrmeon-runtime/src/service/covered_paper/authority.rs) reuse the ordinary Service approval-row validator with a separate fixture schema. Each lane owns its original head. A process crash cannot create a pause.

## Dated program process boundary

[ADR 0121](docs/adr/0121-isolated-program-worker.md) defines an opt-in Windows stdio path. The [Worker](native/myrmeon-runtime/src/worker/covered.rs) observes the current book and binding views. Core checks unrounded proposals before normal funded admission and verifies the returned state before releasing a prefix. Reconstruction stays with the owner. A local acknowledgement grants no access to Service or native gateways.

## Incremental dated programs

[ADR 0120](docs/adr/0120-incremental-covered-programs.md) separates the account clock from each listing's execution and delivery schedule. All listings still draw on one funded ledger. The [stream owner](native/myrmeon-core/src/delivery/matching/stream.rs) consumes one visible book or clock. An opt-in [Journal reconstruction](native/myrmeon-core/src/delivery/matching/journal/incremental.rs) verifies original rows against a retained length and digest before a new synthetic step. Bounded history replay has no callback or trading authority.

## Binding native cash programs

[ADR 0119](docs/adr/0119-native-covered-program.md) separates native intent sizing from product-specific order construction. A dated binding admits its own orders against shared cash, liquidity and a delivery calendar. [ADR 0118](docs/adr/0118-controlled-spot-revocation.md) separates historical admission from a later grant closure.

## Incremental local input and historical desk receipts

[ADR 0116](docs/adr/0116-local-cash-stream.md) shares a single book application and order path between the batch and incremental cash inputs. A stream resumes at a verified, fully settled row. The [cursor protocol](LOCAL-CASH.md#stream-a-private-ordinary-cash-run) never starts a Service or restores trading authority. [ADR 0117](docs/adr/0117-offline-cash-audit.md) exposes the same committed replay checks through an offline diagnostic. A pending receipt list cannot be used as a settled cursor.

[ADR 0115](docs/adr/0115-controlled-spot-later-bid.md) preserves the historical desk reservation at a later draw, then accounts for a separately admitted bid against the remaining cash. The archived set determines the funding proof. Each visible native ACK independently determines when an observer can assign a particular order.

## Controlled managed PAPER settlement

[ADR 0114](docs/adr/0114-managed-paper-first-fee.md) separates the Journal debit, wallet acknowledgement and permission to trade. The local adapter retains native trade evidence and uses an explicit pending quote fee on t3. The normal shared binding keeps the Worker stopped while the amount is outstanding. A test collector can finish a read-only overlap. Full recovery checks every original execution and terminal, and compares three distinct ledger digests before a new approval review. A one-row debit prefix has a separate wallet-only path with no resumption proof. This is a test owner over one established Spot model. It adds no production adapter or general account synchronization protocol.

## First late PAPER quote fee

[ADR 0113](docs/adr/0113-paper-first-fee.md) separates an execution's original fee field from a later first charge. In the controlled Core the terminal order can release its remaining principal while a native fill still owns a quote hold. Recovery keeps that order in its obligations. A verified first report consumes the debit, releases any excess and updates FIFO attribution and order fees. The normal report path retains its old semantics. The Core evidence precedes any managed integration.

## Shared PAPER account refresh

[ADR 0112](docs/adr/0112-paper-snapshot.md) separates the controlled settlement layout from the strategy's event subscription. The owner proves all seven economic rows. Subscribed Workers consume the five target rows during recovery. A built-in EMA receives one verified account image without another market input, an observation list or any change to its indicator. A fresh decision and a later actual send each retain their own authority checks. This exercise uses a test Service and existing programs.

## Managed Rust process in the interleaved experiment

[ADR 0111](docs/adr/0111-rust-paper-callback.md) binds a second reviewed implementation to a distinct program and callback policy. The running Worker uses the existing external state protocol. The shared Service independently predicts the same ordered fill and terminal state from the verified interval. A file or language mismatch prevents the controlled handoff. The [comparison](tools/compare_paper_callbacks.py) checks common economic outcomes after each installation has passed its own recovery checks.

## Shared funding and filtered Worker events

[ADR 0110](docs/adr/0110-interleaved-paper.md) defines a private PAPER case with a genuinely paused target and an acknowledged order of a stopped sibling. The Service accounts for all seven postings. The target observes three fills and two terminals in their original positions. Two headers identify excluded positions without forwarding sibling quantities, balances or order references. The stopped private file retains its original projected position while the shared ledger settles the order. Neither proof grants execution rights.

## Fee evidence across a paused Worker

In [the controlled comparison](docs/adr/0109-paused-fee-confirmation.md), the original fill charges a quote fee. Account reconciliation records one confirmation for the trade even when successive statements each contain two copies. The managed callback consumes the owned fills and terminals. Its position can trail the account head without missing any subscribed event. Both cursors remain separate from the decision receipt and from permission to trade. A change to a same-price trade ID fails the controlled proof even when cash agrees.

## One order can have several native trades

[ADR 0108](docs/adr/0108-paused-native-partials.md) extends the private shared PAPER comparison. Native trade identity, order closure and Worker progress have different counts. The simulator assigns an ID and consumes depth per trade. The Service retains one cumulative terminal per order. The test owner compares the entire Journal suffix against an independent frozen read, buffered events and replay, then verifies all five Worker observations and the refreshed account. Earlier profiles keep their own lengths. Product recovery and trading permissions are unchanged.

## Fee reports across principal delivery

[ADR 0107](docs/adr/0107-reported-covered-fees.md) adds an explicit delayed-report policy to the same private IOC owner. It retains the original gross exchange and releases only the matching estimate when a fee becomes visible. DomainLedger applies each signed delta once. The session stores closed FIFO intervals so later entry fee corrections can be allocated across disposed and remaining quantities without changing any historical fill. Debt, unreported holds and receivables have different effects on order admission. A trace in the controlled Journal binds the delta, hold release and latest order evidence to one input.

## One funded IOC across several execution prices

[ADR 0106](docs/adr/0106-covered-multi-level-ioc.md) keeps one admission, depth pool per listing and ledger across `top-ioc/1` and `levels-ioc/1`. The new model carries the fee policy from admission across a bounded sequence of fills. Each creates a separate obligation, with quote charges allocated once. The existing order queue, value dates, FIFO and reporting apply without ticker-specific branches. This private simulation supports immediate fee confirmation. The controlled results do not authorize production matching or arbitrary external order reports.

[ADR 0196](docs/adr/0196-adverse-tick-slippage.md) adds the opt-in `levels-ioc/2` object. A filled order consumes only the displayed quantity at its original level. The adjusted price must cross the same limit and drives the fee and settlement. Existing models, streams from registered catalogs and order permissions retain their prior semantics.

## Strategy events across a shared PAPER pause

[ADR 0105](docs/adr/0105-paused-python-event-delivery.md) extends the controlled observer with a separately enrolled Python event consumer. The Service derives a full expected engine image from the original clean file and verified economic history. The Worker applies both fills and both terminals using its Python process before publishing the account refresh. No market evaluation or proposal occurs in that interval. The ordinary Service retains the existing deterministic component restriction. Only a disposable test owner can select the additional policy. Verification and boundaries cover the two original orders and one synthetic Spot account.

## Continuity during a paused account refresh

[ADR 0104](docs/adr/0104-paused-input-continuity.md) defines a separate check for market data in the managed PAPER path. The source file must match its original final-stop proof before a candidate directory is created. The clean reader and background verifier derive a commitment from occurrence history, books, quality facts, warmup samples and the state schema. A successful account refresh preserves all five. No new commitment is taken from a Worker claim. A controlled test also binds the ordered economic observations to the same saved file. The strategy remains a deterministic snapshot consumer.

## Economic observations across Worker replacement

The Journal sequence increases across Service epochs. A strategy can skip rows that do not concern it. A change of epoch cannot justify delivering the same position again. [ADR 0103](docs/adr/0103-paused-step-commitment.md) governs an additional private test path. With an independently supplied commitment, a replacement can read the exact saved step after a lost reply. A new market decision stays separate from history consumption. The full history anchor may advance while the last callback, input and accepted decision all remain fixed. The public pause and lease rules are unchanged.

## Paused PAPER publication

The [paused checkpoint protocol](docs/adr/0102-paused-checkpoint-publication.md) separates file verification, durable registration, Worker acknowledgement and trading permission. A candidate starts behind a ready gate. The returned verification must cover the same request, account and replay report. Until registration and a final image check succeed, the Service withholds the positive reply from immediate delivery, duplicate handling and retries. The economic prefix, Worker input and accepted decision remain distinct. The controlled overlap reader has no authority and requires no production schema change.

## Worker refusal after interrupted PAPER delivery

[ADR 0101](docs/adr/0101-witnessed-paper-refusal.md) defines a separate receiver for one directly witnessed test interruption. It shares the pending map transition with normal receipt processing and the identity checks with stopped Service inspection. Its lock and durable response belong only to the fixture. The Service checkpoint, ledger, Journal, authority registry and [ordinary diagnosis](docs/adr/0086-stopped-paper-receipt-evidence.md) retain their original roles.

## Covered delivery and historical selection

[ADR 0093](docs/adr/0093-local-covered-delivery.md) defines the local owner of paired movements. It reserves only settled resources and projects economic quantities as posted totals less payables plus receivables. [ADR 0094](docs/adr/0094-historical-product-selection.md) isolates 2.1 market bindings and rederives the profile on restore. The historical and local paths share DomainLedger. Dated movements currently use a private experiment history. No product format or permission changes.

The session observer shares resolved market rules with the funded owner and uses only the native observation transition. The explicit reference scope has no account or execution endpoint. Full request identity and chained visible observations are distinct.

[ADR 0095](docs/adr/0095-covered-arrival-and-depth.md) assigns arrival order, per-listing liquidity and covered holds to one finite session. Every reported hold must reconcile to queued orders or dated obligations.

[ADR 0096](docs/adr/0096-local-signal-and-account-revision.md) separates the visible observation from the executable target. Only a funded simulated target supplies the bid, ask, order quantity and matching depth. Version 3 and the signal path bind proposals to the correct financial revision while keeping receipt progress separate.

[ADR 0097](docs/adr/0097-local-committed-reconstruction.md) adds read-only reconstruction from the original local cash experiment and one committed Journal epoch. Only a complete match can yield a settled projection. A proposed receipt tail cannot admit orders, commit itself or advance the input cursor.

[ADR 0098](docs/adr/0098-dated-delivery-journal.md) separates experimental covered histories from the ordinary economic and identity readers. A single input can hold funds, create paired delivery claims and discharge older claims. The test-only importer verifies the original archive first. Read-only reconstruction returns a report with no order or activation authority.

[ADR 0099](docs/adr/0099-covered-epoch-reconciliation.md) extends this private experiment across successive producers. The verified simulation retains one absolute sequence and causal chain across writer changes. A complete account statement and observed database prefixes must agree before a new simulation suffix is staged.

[ADR 0100](docs/adr/0100-restore-covered-generations.md) requires a complete, verified archive before returning any recovery batch. The destination must be an exact prefix. The simulated owner stays unavailable until the full original frontier and independent readback agree.

## Private local cash and funding boundaries

[Later allocation](docs/adr/0090-controlled-spot-later-allocation.md) preserves placement-time evidence while projecting the current funded books. [Schedule identity](docs/adr/0091-local-schedule-and-continuation.md) distinguishes decision inputs from experiment restoration. The [extension contract](docs/adr/0092-bounded-local-cash-extension.md) covers one absolute cash book and a quote fee. The PostgreSQL probe has independent synthetic evidence and no Worker authority.

## Local cash continuation

[ADR 0089](docs/adr/0089-local-cash-continuation.md) adds an isolated execution path for a pinned single-revision tape in the private Replay binary. BACKTEST and PAPER consume the same historical and snapshot contracts with one simulated cash book and ordered strategy allocations. The CLI exposes a portfolio, Worker state, native responses, Journal and compact economic checkpoint. A continuation audits the historical native rules and risk in a private projection, compares each decision envelope, rebuilds the simulator from the responses and checks full replay against the checkpoint. Only unseen rows reach the placement call. This closed program set has no Worker extension callbacks or external transport.

The separate database experiment retains the original admission history and simulator replies outside both database roots. An empty replacement can reconstruct that specific prefix after the original cluster has been removed. This experiment does not change the production Journal, writer lease or recovery Service.

## Revision 4 read-only boundaries

[ADR 0084](docs/adr/0084-read-only-listing-and-recovery.md) keeps legacy identifiers on the original readers. Local research definitions resolve a symbol within a venue, product and effective interval using only known revisions. A separate custody map binds account aliases to a wallet and an economic owner. Its audit of configured lanes does not control process leases. The [copy comparison](native/myrmeon-core/src/migration.rs) returns a diagnostic report and a read-only selection. It does not publish an economic checkpoint. The original ledger continues to use `settlement_due` for uncovered debt.

[ADR 0085](docs/adr/0085-controlled-spot-custody.md) adds pre-loss custody to both private Spot archive fixtures. [ADR 0086](docs/adr/0086-stopped-paper-receipt-evidence.md) projects pending Worker evidence on the matching stopped strategy. The existing approval and submission paths retain their gates. Neither proof grants trading permission.

[ADR 0087](docs/adr/0087-local-depth-observations.md) defines account-free discovery for one bounded local cash source. A matched observation is independent of a simulation request. The T4 test parent owns counterparty liquidity and the shared book. Its retained response links the native order to one approved admission. A replacement compares the earlier unclaimed history before submitting any recovered facts to the same Core. No component of the observation reader can send orders.

[ADR 0088](docs/adr/0088-shared-paper-first-placement.md) keeps the shared PAPER first placement review pending across an empty decision. The Service uses the new proposal and current economic state. The Gateway samples the original approvals outside the STOP lock and checks in-memory authority under that lock. A failed review closes the scope. A positive write retires the pending placement check.

## Earlier controlled recovery

[ADR 0081](docs/adr/0081-quarantined-spot-archive-replay.md) binds a controlled recovery archive to the Service configuration and writer epoch. The read-only Service verifies the PostgreSQL prefix and a leased native statement before handing a single new observation to the Journal. Cash allocations do not authorize any strategy or manual operator.

[ADR 0082](docs/adr/0082-controlled-spot-placement-receipts.md) adds a separate controlled writer. A successful first admission freezes the opening cash snapshot before handoff. Only an installed native placement acknowledgement can identify its order in the receipt store. A stopped replacement with its own synthetic observer account reads the same venue UID. The original operator lease stays bound to its owner.

[ADR 0083](docs/adr/0083-controlled-spot-capital-history.md) binds the cash opening to a chain of original capital acknowledgements. A controlled observer checks each proposal and admission revision against the relevant activated contract. Replay reconstructs the settlement books without installing a grant. A missing ACK leaves the exposure external even when the strategy was already active.

[ADR 0080](docs/adr/0080-controlled-spot-partial-terminals.md) retains unverified cumulative quantities across controlled Spot refreshes until a statement covers them. An independent repeat can then settle a partially executed cancellation or expiry against the original book. Recovery preserves quarantine and cannot grant permission to trade.

[ADR 0077](docs/adr/0077-execution-connection-scheduling.md) keeps one speculative TLS connection per enabled execution client. The background worker accepts monotonic deadlines. Only the foreground placement path can sign or send. Cancellation sockets remain separate.

[ADR 0076](docs/adr/0076-controlled-spot-unfilled-cancellation.md) permits one controlled correction for an unfilled cancellation with a second consistent statement. The retirement and remaining principal and fee projection share a single inventory event.

[ADR 0078](docs/adr/0078-controlled-spot-buy-settlement.md) restores confirmed strategy buys from a cash-only opening through one inventory event. Full replay rebuilds FIFO lots in the original book. The stored statement and selected native keys also prevent duplicate charges in suspense. Shared PAPER checks both the paused source file and the sibling checkpoint at first admission.

[ADR 0079](docs/adr/0079-controlled-spot-settlement-batches.md) extends the same transition to successive complete batches. Each payment pins the previous ledger, selects only new keys and reconstructs chronological FIFO from the same funding archive. A manual execution needs its original request and personal book. A new shared PAPER checkpoint at first admission must retain the recovered receipt identity and contain the exact first proposal.

[ADR 0075](docs/adr/0075-controlled-spot-history-continuity.md) keeps a controlled archive requirement across owner replacement and separates terminal order history from quarantined principal and fees.

[Two pending orders in shared PAPER](docs/adr/0074-shared-paper-pair.md) extend the deterministic snapshot path. A version 4 pause binds both approved IOCs from one decision. The recovery image verifies direct and tape deliveries against the entire pending set. New Worker and Gateway approvals bind the ordered settlement proof before any new decision.

[Historical Spot ownership](docs/adr/0073-controlled-spot-origins.md) attaches independently pinned origin and statement evidence to a controlled empty-prefix observation. A derived view labels the same held rows. The account fence and executable order index remain unchanged. An ordinary refresh preserves continuity evidence and withdraws stale labels.

[Controlled Spot attribution](docs/adr/0072-controlled-spot-attribution.md) adds a recovery event for an exact delayed placement on an existing reserved order. The corrected projection retains other external orders, rejects a missing carry rule and cannot grant usability. Ordinary startup and unranged quarantine do not invoke it. The [shared PAPER verifier](native/myrmeon-runtime/src/recovery/paper_settlement.rs) checks the recovered execution and recomputes the historical statement against the settled shadow ledger before considering the two approvals.

[Shared PAPER version 3](docs/adr/0071-shared-paper-pending-ioc.md) adds one authenticated transition from a sealed IOC reservation to a settled snapshot. The pre-fill and post-fill books are reconstructed from durable events. Two action-specific approvals bind the exact transition and new account witness. The first input must carry the verified account under the released generation. A typed event arriving first cannot be replaced with a later book. Version 2 continues to reject outstanding obligations.

[Shared PAPER restart](docs/adr/0068-shared-paper-restart.md) permits one candidate under separate Worker and Gateway consent while preserving every sibling STOP and all restart restrictions. Check terminal coverage against the original receipts and pre-correction Core before release. [Controlled Spot continuity](docs/adr/0069-controlled-spot-terminal-facts.md) compares recent and paged indexes, then compares terminal order and trade digests across owners. The counted reader must match each previously pinned terminal trade list before replacing an acquisition. These history checks cannot authorize a write. The [closing open-order inventory](docs/adr/0070-controlled-spot-open-bracket.md) must match the initial inventory by native key and exact row on both controlled paths.

[ADR-0066](docs/adr/0066-independent-grant-limits.md) separates Grant principal and deadline controls for the private controlled Spot desk. Every Task and account remains bounded. Switched snapshots retain the original authorization. The desktop review, contract and Grant have independent lifetimes. [ADR-0067](docs/adr/0067-controlled-grant-renewal.md) keeps the opt-in controlled renewal watcher outside the trading loop.

[ADR 0065](docs/adr/0065-windows-selection.md) separates Windows program selection from financial recovery. The installer publishes history and a physical selector under a recovery marker. Installed desktop and MCP callers pin the selector while they depend on it. An old or uncertain session must reconnect before an ordinary mutation. The desktop keeps the independent, target-checked account STOP path available during a pending upgrade.

[ADR 0063](docs/adr/0063-recovered-independent-spot.md) limits synthetic recovered placement to a single order in a controlled test executable. It binds approval to the old head, new writer, current Worker and Reader, and a resource projection checked through the first write. Binance execution books treat direct and mapped sources as subject to book gaps. [ADR 0064](docs/adr/0064-revoked-desk-cash-exit.md) permits a separately reviewed return of flat cash beside confirmed sibling reservations on a revoked controlled Spot desk. Neither decision permits general reopening.

**English** · [简体中文](ARCHITECTURE_CN.md)

[ADR 0063](docs/adr/0063-recovered-independent-spot.md) proposes a scoped recovery proof. Replayed authority remains unusable for a fresh sale.

[ADR 0062](docs/adr/0062-expired-task-addition.md) permits review of one new Task on a durably expired PAPER or LIVE_CONTROLLED desk. Core checks a review of the old impact and the exact proposed grant. Drawing funds remains a separate posting.

[ADR 0061](docs/adr/0061-paused-paper-authorization.md) separates explicit pause from STOP. After two full owner replacements, an exclusive continuous PAPER lane can resume the original installation with fresh consent, a verified candidate checkpoint and a new authorization generation. The owner checks the account and Journal before handing off and rechecks authority at the first decision.

[ADR 0060](docs/adr/0060-repeatable-clean-paper-restore.md) allows a later PAPER Service to authenticate a new read-only Worker against the original sealed STOP. The owner requires a fresh approval and repeats file and receipt verification. The execution fence stays in place.

[ADR 0059](docs/adr/0059-controlled-spot-history-at-restart.md) applies the saved Spot identities after Journal replay in the controlled Service. The native collector withholds the closed-account wallet assertion for this peer. Consistent signed orders and trades can refresh the record. Any failed comparison prevents liability recovery. The [controlled resource comparison](VALIDATION-2.5.0.md#counted-resources-after-restart) can check a counted read against the restored head and inventory without creating an acquisition, reservation or right to send.

[ADR 0058](docs/adr/0058-controlled-spot-order-continuity.md) extends the controlled Spot reader across capital owner replacement. The Runtime pins a digest and checks a bounded snapshot against a separate commitment before publishing either reader's observations. Open identities and terminal IDs can veto a refresh. They cannot authorize an order. Only the controlled acquisition path touches these files.

[ADR 0057](docs/adr/0057-managed-paper-catch-up.md) keeps deterministic managed PAPER replacements in the draining phase until the Service verifies the replay checkpoint, rechecks authority and queues the matching reply. The existing bounded Service outbox retains subsequent inputs.

[ADR 0056](docs/adr/0056-observed-orders-and-managed-capture.md) separates remembered order identities from revocable authority in the controlled Spot reader. A failed refresh leaves the owner with no authorization and its previous open identities intact. The managed PAPER check verifies actual Worker files before and after catch-up across Trading Service restarts. The test peer cannot authorize or forward its first proposal.

[ADR 0055](docs/adr/0055-late-fee-evidence.md) separates a missing fee asset from a confirmation of a fee already applied. Core checks settlement identity, fee ownership, currency and execution coverage before it can use the statement to install a pending fill. A confirmation cannot add a second debit. The controlled pause reader advances across account evidence without inventing an order callback.

[ADR 0054](docs/adr/0054-history-consistency-and-pause-origin.md) keeps ordinary order and trade arrays diagnostic. Every new read revokes any previous controlled sale permission. The Service restart harness prepares a nonempty Worker checkpoint before interrupting the owner. It combines accepted order receipts, economic callbacks and one ordinary market evaluation while keeping their cursors separate.

[ADR 0053](docs/adr/0053-controlled-history-and-resume.md) adds two controlled checks. The capital owner invalidates the previous sale permission before fetching new history. The authenticated Journal supplies the account-wide time boundary for a resumed Worker. A later fill on another book can move that boundary even when it produces no callback. The first offline draft carries no send authority.

[ADR 0051](docs/adr/0051-independent-spot-sale.md) confines the controlled Spot exception to one durable sale. Replay restores financial reservations. Only the running owner can consume the short-lived dispatch binding. [ADR 0052](docs/adr/0052-paused-worker-commit.md) keeps the consumed economic prefix in the same verified Worker image as callback state. Its external owner checks the file against evidence retained separately.

[ADR 0050](docs/adr/0050-simulated-spot-rounding.md) gives Paper and Backtest a shared cumulative rounding rule for ordinary Spot execution. The simulator allocates principal and fee differences per fill. Economic replay verifies explicit amounts against the order's earlier fills. [ADR 0049](docs/adr/0049-missing-spot-fees.md) keeps an unresolved fee estimate separate from the immutable order observation.

[ADR 0048](docs/adr/0048-empty-spot-writer.md) binds a controlled first observation to the previous writer, approved configuration, empty Journal and exact opening. This records an account hold and keeps trading stopped.

[ADR 0047](docs/adr/0047-mixed-spot-quarantine.md) extends controlled quarantine to a mix of pre-existing indexed local orders and unassigned orders. A matching local set can coexist with unresolved account-wide evidence. Neither permits an independent write.

[ADR 0046](docs/adr/0046-spot-recovery-quarantine.md) compares controlled Spot open orders with signed point reads before applying corrections. A scoped observation can retain an unassigned order through a later empty scan. Its existence keeps the account restricted. Contract history separately verifies the [original activation and order bindings](native/myrmeon-runtime/src/history/contract_orders.rs) before pagination and follows their fills across replacement.

[ADR 0045](docs/adr/0045-spot-order-reserves.md) binds the reserve for each matched order in controlled Spot inventory. A book retains its price improvement until settlement authorizes release. Another order must cover its own fee increase. The read side reports transport progress, economic status and residual reservations separately. Journal history projects the original selected IDs before pagination. Operator STATUS covers active and selected orders only. Neither read grants cancellation authority.

[ADR 0034](docs/adr/0034-spot-cancel-tail.md) keeps uncertain Spot cancellation history across ownership epochs. [ADR 0035](docs/adr/0035-grant-deadline-and-revision.md) defines the original deadline and revision checks. [ADR 0036](docs/adr/0036-scoped-stop-identity.md) binds a reviewed capital STOP to the current contract and reconstructs original revocations on restart.

[ADR 0037](docs/adr/0037-position-takeover-review.md) binds the displayed takeover impact to the command digest. Core verifies the exact grant, financial revision and remaining contracts inside staging. An existing receipt remains readable after the transition.

[ADR 0042](docs/adr/0042-callback-baselines.md) advances helper snapshots only on a successful callback decision. [ADR 0043](docs/adr/0043-window-fit-and-recovery.md) separates the prior adoption identity from window initialization and invalidates jobs at the gap itself. [ADR 0044](docs/adr/0044-experimental-learning.md) isolates Experimental online learning. Plan installation determines model ownership independently of background saving. Ordinary components need no model protocol.

[ADR 0041](docs/adr/0041-paper-trace-installation.md) scopes new managed PAPER diagnostics to an installation. A strategy label, validation digest or logical run alone can recur. Readers distinguish observed rows, incomplete evidence and unavailable history. A durable strategy STOP acknowledgement is a separate fact from a later contract status, a Worker exit and any remaining obligations.

[ADR 0040](docs/adr/0040-mixed-spread-triggers.md) makes the compiled graph the single source of stored mixed spread values. Direct quotes trigger calculation. A dependency update alone cannot renew prior operands. The Worker and strategy engine use a common source identity check. Consumer freshness and depth still apply separately.

[ADR 0038](docs/adr/0038-private-grant-extension.md) adds a private operator route for a later deadline on an active grant. [ADR 0039](docs/adr/0039-grant-confirmation-replay.md) separates a version 3 extension intent from the owner's timely acknowledgement. The longer term requires the durable confirmation. The original receipt retains both financial revisions for a separately authorized position transfer. The review, transfer and activation remain independent.

[ADR 0028 · Cancellation evidence](docs/adr/0028-cancellation-evidence.md) separates cancellation authority, transport uncertainty and verified post-refusal OPEN evidence. The original order retains its reservation. A later authorized request needs a fresh identity. The private source includes the combined changes.

[ADR 0029](docs/adr/0029-transfer-accounting.md) governs ownership, marked flow and recovered basis after a transfer. [ADR 0030](docs/adr/0030-limit-evidence.md) separates wallet authority, numeric limits and valuation validity. Claim reservations use the registered fee. Perpetual limits use exact entry cost and the current order valuation on each axis. The strategy and performance projection share owner-scoped gross close P&L, including flat positions. Trade fees and booked funding have separate fields.

[ADR 0031](docs/adr/0031-native-report-identity.md) binds report pages and rebuilt indexes to the original task finalization.

[ADR 0032](docs/adr/0032-claim-execution-order.md) defines verified claim ordering in the private source. Receipt height and log index establish order across observer batches. Unprovable reordering, collision with a settled sale and incompatible receipts keep a reconciliation obligation.

[ADR 0027 · Terminal evidence](docs/adr/0027-terminal-evidence.md) binds a verified contradiction to its order before a late fill can complete an earlier cumulative quantity. Independent fills still post. The order remains a recovery obligation. Disputed states require an upgraded reader for both full and compact images. Startup transfers incomplete native observations to the matching monitor once. A lower cumulative, changed child or missing finalized receipt cannot authorize release through that handoff. Only the Journal survives process loss.

[ADR 0026 · Recovery capacity](docs/adr/0026-recovery-capacity.md) separates Journal capacity from market registration and current observation. A derived residual-hold index supplements open orders and pending fills. A watch cut retains the full token identity map while omitting unused details for expired flat markets. The private paged replay comparison is compiled only into tests.

[ADR 0025 · Native identity](docs/adr/0025-order-identity.md) separates prepared hashes, accepted orders and account-level obligations. Startup checks competing identities across each batch. A disputed client cannot enter a point monitor in that recovery epoch. A verified OPEN with booked fills preserves its partial state. The controlled reverse reader retains a previously bound local reserve through UNKNOWN.

[ADR 0024 · Scope of recovery evidence](docs/adr/0024-recovery-proof.md) keeps local order coverage, venue inventory, history and current resources separate. The Service publishes the selected scope through the durable correction boundary.

[ADR 0023 · Backtest command recovery](docs/adr/0023-backtest-command-recovery.md)

[ADR 0022 · Session identity and shutdown evidence](docs/adr/0022-session-evidence.md)

**2.5 development boundary** · D certifies the local contiguous prefix. It cannot prove venue inventory or producer completion. The range reader, controlled allocator and shutdown checks have separate acceptance gates. Keep the account opening unchanged and new session writers out of production. See [validation](VALIDATION-2.5.0.md).

[ADR 0021 · Recovering a candidate switch](docs/adr/0021-candidate-maintenance.md)

[ADR 0020 · Cash contracts and external workers](docs/adr/0020-cash-worker.md)

[ADR 0019 · Account order history](docs/adr/0019-account-activity.md)

[ADR-0018 · Market fee ownership](docs/adr/0018-market-fees.md)

[ADR-0017](docs/adr/0017-order-inputs.md) defines the market inputs for fixed limits, continuous contracts and restart reconciliation. Receipt queries read the original request without issuing an order.

[ADR-0016](docs/adr/0016-contract-funding.md) describes initial funding and activation under a single review. The native account owner retains all writes.

[ADR-0015](docs/adr/0015-risk-journal.md) covers local emergency evidence and recovery. The desktop shares a read-only service query. Funding validates its own authority, freshness and binding. Account selection cannot activate a writer.

**Journal liveness** · The transport thread sends `JOURNAL_PING` after 20 s idle. The server checks its dedicated connection with `SELECT 1`. `JOURNAL_PONG` never advances a receipt or durable cursor. Unresponsive connections follow the existing reconnect and replay path.

Routine control status omits historical performance. The desktop combines the selected account’s strategy readings locally. On a failed service check or legacy registration, the bridge may check the bound local database endpoint with a 200 ms connection budget. This read cannot launch a writer, change approvals or authorize a transfer. [ADR-0014](docs/adr/0014-status-history.md)

[ADR 0033](docs/adr/0033-research-revisions.md) separates native task state from the coverage verdict and uses recorded registration evidence for strategy versions. The selected report identity follows the preview, actions and experiment links. The desktop passes the displayed identity to the bridge for verification before export.

## 2026-12-21 · Owner risk controls · Unreleased candidate

The existing operator, ownership, revision, journal and receipt checks remain in force. LIVE strategy commands bind the funding grant ID, current generation and financial revision. Policy edits need no unexpired funding grant and cannot restore revoked authority, move funds or send orders. Delegated selections keep their existing scope and tightening constraints. [ADR-0011](docs/adr/0011-owner-loss-controls.md)


To trace an order, distinguish three kinds of evidence. An MCP receipt records how the system handled a management command. The Journal records durable economic events for a risk domain. Venue reports provide evidence of order status and fills. A successful management command alone does not establish that an order filled.

## Runtime overview

Arrows show the main calls and data flows. The diagram expands the Trading Service process and omits most acknowledgments, monitoring, and process supervision. Each mode uses a subset of these paths.

```mermaid
flowchart TB
    A["AI client"] -->|stdio| M["Python MCP server"]
    M --> L["Command ledger"]
    M --> R["myrmeon-replay research entry point"]
    M --> C["myrmeon-control"]
    U["Desktop workbench"] --> T["Tauri and Python bridge"]
    T -->|Status and reviewed operations| C
    C -->|Control commands| S
    D["Market Reader"] -->|Market snapshots| W["Strategy Worker"]
    W -->|Proposals| S
    subgraph TS["Trading Service process"]
        S["Risk domain owner and EconomicCore"] -->|One-time send claim| G["Gateway"]
        G -->|Transport facts| S
        G --> V["Venue adapter"]
    end
    V --> X["Simulated or external venue"]
    X -->|Venue reports| S
    S -->|Economic events over IPC| J["Independent Journal"]
    J --> P[("PostgreSQL")]
    P -->|Read on restart| H["Recovery and reconciliation"]
    H -->|Restored state| S
```

The [Supervisor](native/myrmeon-runtime/src/supervisor.rs) starts and stops components and coordinates control commands. It cannot grant trading authority. The [MCP entry point](src/myrmeon/runtime/mcp_server.py) loads the [Python server](mcp/myrmeon_mcp_server.py). Its stdio session has a separate lifecycle from the Trading Service. Disconnecting the client does not establish that trading has stopped.

## Three paths through the system

1. **Research and backtesting.** [Product tools](mcp/myrmeon_mcp_product.py) can invoke native research operations through `myrmeon-replay --research`. The [in-process backtest driver](native/myrmeon-runtime/src/backtest.rs) advances a virtual clock to feed historical data, run strategies, and simulate matching. It reuses the economic core without requiring network services or PostgreSQL.
2. **Management and operations.** MCP uses [policy checks](mcp/myrmeon_mcp_policy.py), a [durable command ledger](mcp/myrmeon_mcp_ledger.py), and a [Rust bridge](mcp/myrmeon_mcp_rustbridge.py) to handle controlled requests. On the desktop, [Tauri](desktop/src-tauri/src/lib.rs) calls the [workbench bridge](desktop/bridge/workbench_bridge.py). For operations such as status queries, [operator_live](desktop/bridge/operator_live.py) invokes the same native control client. Check both entry points when changing a shared command.
3. **Market data and execution.** The [Reader](native/myrmeon-runtime/src/reader.rs) publishes snapshots from pinned book versions and archives raw data separately. In component-plan mode, the [Worker](native/myrmeon-runtime/src/worker.rs) updates declared components first. Only events on a declared decision channel can trigger a proposal. The [Service](native/myrmeon-runtime/src/service.rs) owns the risk domain's economic state and decides whether to authorize a send. The [Gateway](native/myrmeon-runtime/src/gateway.rs) rechecks authorization at the write boundary, uses the [adapter](native/myrmeon-runtime/src/adapter.rs) to reach the venue, and returns transport facts to the Service. MCP stays out of the per-order path.

### Desktop funds and risk

The [funding bridge](desktop/bridge/funding_bridge.py) resolves the selected account and the existing service. A personal Binance Spot or Polymarket account verified under [ADR 0010](docs/adr/0010-prediction-principal.md) can authorize and move principal between its own books. This grants no trading, contract, profit management, risk management or delegation rights. Personal Polymarket accounts reuse the same service status read. The [account snapshot](desktop/bridge/funding_view.py) projects verified quote assets, other assets and order exposure. Observations confer no authority and do not establish strategy balances. Other personal Live accounts retain the read-only health view. Controlled Binance spot loopback and Paper each have their own permitted actions. The desktop keeps the exact reviewed plan, records the attempt before dispatch and reconciles an uncertain result by the original command ID. Only the Service can post economic changes. [ADR 0007](docs/adr/0007-desktop-funding-reviews.md) describes permissions, side effects and receipt handling.

## Module responsibilities and dependencies

The table lists direct crate dependencies within the [Cargo workspace](native/Cargo.toml). The runtime diagram above shows how processes communicate.

| Crate | Responsibilities | Direct workspace dependencies |
| --- | --- | --- |
| [myrmeon-core](native/myrmeon-core/Cargo.toml) | [Economic state transitions](native/myrmeon-core/src/core.rs), risk, strategies, and simulated matching | None |
| [myrmeon-market-state](native/myrmeon-market-state/Cargo.toml) | [Market state and order book structures](native/myrmeon-market-state/src/lib.rs) | None |
| [myrmeon-platform](native/myrmeon-platform/Cargo.toml) | Clocks, processes, IPC, persistence, and PostgreSQL access | core |
| [myrmeon-runtime](native/myrmeon-runtime/Cargo.toml) | [Executable entry points](native/myrmeon-runtime/src/bin), orchestration, backtesting, venue integration, and recovery | core, platform, market-state |

For economic rule changes, start with events and state transitions in core, then check both backtesting and replay. Implement venue protocols in runtime adapters to keep network and database access outside the economic core.

## Invariants and failure recovery

- **Command deduplication.** For writes covered by DurableLedger, the server records intent before performing a side effect and saves the receipt afterward. A retry of the same command reuses the recorded receipt. If the ledger reports `UNCERTAIN_EFFECT`, it refuses to dispatch again. Reconcile the original command with external records.
- **One owner per risk domain.** The Service owns one EconomicCore per domain. The Gateway reports transport facts and the [Journal](native/myrmeon-runtime/src/journal.rs) persists events. Neither makes independent capital decisions. STOP applies within its scope. Other strategies may remain active, and STOP cannot undo requests already sent.
- **Continuous sequencing across epochs.** A `stream_id` keeps its economic sequence across runtime generations (`epoch`). If D is the last durable sequence number, the next event starts at D + 1. Gaps, digest mismatches, or sequence regressions block recovery.

### Trading Service restart

1. Keep sending disabled. Construct the core from the original static configuration or a compatible persisted baseline. The [recovery module](native/myrmeon-runtime/src/recovery.rs) verifies the durable Journal prefix without modifying it, then replays outstanding events in absolute sequence order.
2. Reconcile against independent venue evidence. For the simulated venue, unattributed trades, unresolved fills, and open local orders without matching venue evidence block completion. The Journal must confirm that reconciliation corrections are durable.
3. Check economic restore completion, persistent STOP state, and trusted recovery approval separately. Replay alone cannot authorize sending. The Worker restores private strategy state through its own [checkpoint logic](native/myrmeon-runtime/src/worker_checkpoint.rs). The economic sequence alone cannot establish that the strategy has recovered.

See the [Gateway restart and duplicate replay tests](native/myrmeon-runtime/src/recovery_gateway_tests.rs) and [Journal archive restart tests](native/myrmeon-runtime/src/journal_archive_restart_pg_tests.rs) for failure cases. The [architecture decision records](docs/adr/README.md) document design choices and their rationale.

[ADR 0009 · Forward recovery after LIVE principal writes](docs/adr/0009-ledger-forward-recovery.md)

## 2026-12-21 · Dynamic cancellations and profit evidence · Unreleased

[ADR-0012](docs/adr/0012-desk-cancellation.md) The owner can cancel an identified cash strategy order under its current contract, including after expiry, revocation or renewal of the same Grant. Cancellation reuses the service deadline, contract, allocation, grant generation, order revision and journal receipt. Automatic wind-down still requires a lease and approved exit terms. Group exit readiness checks the lease too.

The bridge previously used a revolving counter that could omit POL costs. Core now checks the existing settlement indexes. For revolving books the bridge takes only book_realized_profit as net profit. quote_realized_net preserves the quote result. Older replies missing the evidence yield no net value.

## 2026-12-21 · Fill ordering and Windows regression

Polymarket retains native fill IDs for deduplication. Recovery sorts verified fills collected together by block height and numeric log index. Polling orders only the receipts for one order in the current pass, still bounded to two transactions. Existing journal entries are unchanged. Live arrival across polls and orders, and correction after FIFO lots have already been consumed, remain unresolved. Identical principal commitments under every arrival order have not been demonstrated.

## Archive an unused Polymarket service · unreleased

A new configuration folder alone cannot release the wallet binding. Reuse the existing account, funds and catalogue locks. Keep network reads outside the catalogue lock. Commit the retired registration and fresh slot in one protected catalogue replacement. The old revision cannot load or authorize the new opening. Other accounts keep their rows. A legacy v1 review file stays untouched. After explicit archival, new reviews use a separate v2 file if v1 exists. Existing v2 records remain authoritative. No ledger, cash or approvals move. [ADR-0013](docs/adr/0013-polymarket-handoff.md)
