# Architecture decision records

**English** · [简体中文](README_CN.md)

Records 0001–0006 were reconstructed on 2026-12-20 from code, commits and tests. Numbers identify decisions without implying chronological order. Scope and exclusions form part of each decision.

| ID | Decision | Question |
|---|---|---|
| ADR-0001 | [Fixed-point precision](0001-fixed-point-precision.md) | Why eight decimals, and which instrument checks remain open? |
| ADR-0002 | [Account ledger](0002-unified-account-ledger.md) | How can manual and strategy trading share funds while retaining ownership? |
| ADR-0003 | [Retiring the pool switch](0003-retire-capital-management.md) | What should new configurations omit and what must survive migration? |
| ADR-0004 | [Journal and recovery](0004-journal-as-economic-evidence.md) | Which facts are durable and what does a checkpoint restore? |
| ADR-0005 | [Spot FIFO](0005-fifo-execution-order.md) | When can a late fill change lot order safely? |
| ADR-0006 | [Zero equity](0006-zero-equity-valuation.md) | How do loss, drawdown and obligations survive an exit? |
| ADR-0007 | [Desktop funding reviews](0007-desktop-funding-reviews.md) | Which service may act and how does the desktop reconcile a lost reply? |
| ADR-0008 | [Paper capital approvals](0008-paper-capital-approvals.md) | How can a funded simulation use the existing operator and Journal without inheriting Live or prepared execution authority? |
| ADR-0009 | [Forward recovery after LIVE principal writes](0009-ledger-forward-recovery.md) | How do we recover when an older release cannot replay new economic events? |
| ADR-0010 | [Prediction principal and active contract budgets](0010-prediction-principal.md) | How do prediction books share the ledger and when may principal increase? |
| ADR-0011 | [Owner control of loss limits](0011-owner-loss-controls.md) | How can an owner edit limits and resume separately without expanding delegation? |
| ADR-0012 | [Dynamic strategy cancellation and order ownership](0012-desk-cancellation.md) | How can an existing order be cancelled without restoring trading authority? |
| ADR-0013 | [Archive an unused Polymarket service](0013-polymarket-handoff.md) | How can one wallet start fresh without reusing old authority? |
| ADR-0014 | [On-demand historical performance](0014-status-history.md) | How can routine status reads avoid walking order history? |
| ADR-0015 | [Emergency dispatch](0015-risk-journal.md) | How can cancellation and reduction survive a database outage? |
| ADR-0016 | [Initial strategy funding](0016-contract-funding.md) | How does one confirmation cover separate durable operations? |
| ADR-0017 | [Order inputs and recovery](0017-order-inputs.md) | When does an order need a quote and what survives a disconnect? |
| ADR-0018 | [Market fee ownership](0018-market-fees.md) | Who supplies the fee basis? |
| ADR-0019 | [Account order history](0019-account-activity.md) | How do orders share a stable chronological view? |
| ADR-0020 | [Cash contracts and external workers](0020-cash-worker.md) | How do a selected worker, market and reservation reach the gateway? |
| ADR-0021 | [Recovering a candidate switch](0021-candidate-maintenance.md) | How can a reviewed switch resume without rewriting the STOP? |
| ADR-0022 | [Session identity and shutdown evidence](0022-session-evidence.md) | What must survive a missing order and an asynchronous handoff? |
| ADR-0023 | [Backtest command recovery](0023-backtest-command-recovery.md) | How can the desktop recover a lost reply without dispatching another task? |
| ADR-0024 | [Scope of recovery evidence](0024-recovery-proof.md) | Which facts survive a Journal ACK and which bytes bind an account witness? |
| ADR-0025 | [Order identity and obligations](0025-order-identity.md) | How does a native binding survive uncertainty without duplicate debits or guessed ownership? |
| ADR-0026 | [Recovery capacity](0026-recovery-capacity.md) | Which limits apply to verified events, registered markets and active observations? |
| ADR-0027 | [Terminal evidence](0027-terminal-evidence.md) | When can a late fill settle a difference and when must the original terminal remain disputed? |
| ADR-0028 | [Cancellation evidence](0028-cancellation-evidence.md) | What permits another authorized request after a denied cancellation? |
| ADR-0029 | [Transfer accounting](0029-transfer-accounting.md) | How do inventory, recovered basis and loss flows move without creating principal? |
| ADR-0030 | [Limit evidence](0030-limit-evidence.md) | Which facts establish a limit, wallet scope and mark expiry? |
| ADR-0031 | [Native report identity](0031-native-report-identity.md) | What proves that later pages belong to the report finalized for a task? |
| ADR-0032 | [Claim execution order](0032-claim-execution-order.md) | When can a verified receipt precede an already recorded purchase? |
| ADR-0033 | [Research results, registration and report revisions](0033-research-revisions.md) | Which evidence supports the displayed result, latest version and exported bytes? |
| ADR-0034 | [Spot cancellation across a missing writer tail](0034-spot-cancel-tail.md) | How does a recovered open order retain a possible cancellation? |
| ADR-0035 | [Grant deadlines and revision evidence](0035-grant-deadline-and-revision.md) | When can a term change and which revision permits a transfer? |
| ADR-0036 | [Contract identity on scoped STOP](0036-scoped-stop-identity.md) | How can a retry and a namesake replacement be distinguished? |
| ADR-0037 | [Position takeover review](0037-position-takeover-review.md) | Which previous grant and unclosed contracts may a replacement retire? |
| ADR-0038 | [Private grant extension](0038-private-grant-extension.md) | How can a later deadline preserve existing contracts and still guard a separate transfer? New writes and replay are updated by ADR 0039. |
| ADR-0039 | [Proof of a timely grant confirmation](0039-grant-confirmation-replay.md) | How does recovery distinguish timely owner confirmation from an intent whose old deadline elapsed? |
| ADR-0040 | [Mixed spread triggers](0040-mixed-spread-triggers.md) | How does a fresh upstream quote affect a spread that needs a direct quote after restore? |
| ADR-0041 | [PAPER trace ownership](0041-paper-trace-installation.md) | How can repeated installations of a strategy version retain separate decision evidence? |
| ADR-0042 | [Economic callback baselines](0042-callback-baselines.md) | Which callback decisions acknowledge the previous economic snapshot? |
| ADR-0043 | [Window refits and recovery](0043-window-fit-and-recovery.md) | What can a frozen training job inherit and when can it resume? |
| ADR-0044 | [Experimental online learning](0044-experimental-learning.md) | How do ordinary components stay independent of model adoption? |
| ADR-0045 | [Per-order Spot reserves](0045-spot-order-reserves.md) | Can a partial fill on one order cover another order’s fee shortfall? |
| ADR-0046 | [Spot recovery quarantine](0046-spot-recovery-quarantine.md) | What survives a restart when a Service order is absent from the Journal? |
| ADR-0047 | [Mixed Spot quarantine](0047-mixed-spot-quarantine.md) | How are verified strategy holds separated from identical outside orders? |
| ADR-0048 | [First-event Spot quarantine](0048-empty-spot-writer.md) | How can an interrupted writer be distinguished from a fresh opening before any event is durable? |
| ADR-0049 | [Missing Spot fee bounds](0049-missing-spot-fees.md) | Which fee estimate survives a missing venue order and a later rate change? |
| ADR-0050 | [Simulated Spot rounding](0050-simulated-spot-rounding.md) | How are exact order totals allocated across price levels and replayed? |
| ADR-0051 | [Independent Spot sale](0051-independent-spot-sale.md) | How can one controlled sale proceed while two bids remain ambiguous? |
| ADR-0052 | [Paused Worker commit](0052-paused-worker-commit.md) | What proves that recovered Worker state and its economic cursor agree? |
| ADR-0053 | [Controlled history and resume](0053-controlled-history-and-resume.md) | Which exchange read and economic boundary can a controlled sale or first decision use? |
| ADR-0054 | [History consistency and pause origin](0054-history-consistency-and-pause-origin.md) | What can an ordinary array scan establish, and which state must survive a pause? |
| ADR-0055 | [Delayed fee evidence](0055-late-fee-evidence.md) | When may a late statement resolve a trade, and what happens on redelivery? |
| ADR-0056 | [Observed orders and managed capture](0056-observed-orders-and-managed-capture.md) | What survives a failed history refresh, and how can a clean managed Worker image be checked across restarts? |
| ADR-0057 | [Verified PAPER replacement](0057-managed-paper-catch-up.md) | What must be verified before the replacement Worker can make its next decision? |
| ADR-0058 | [Controlled Spot order continuity](0058-controlled-spot-order-continuity.md) | How can a replacement owner reject conflicting order evidence without inheriting permission? |
| ADR-0059 | [Controlled Spot history at restart](0059-controlled-spot-history-at-restart.md) | How does a replacement Service verify past order identities without treating a wallet as full history? |
| ADR-0060 | [Repeatable clean PAPER restore](0060-repeatable-clean-paper-restore.md) | How can a later owner reopen a sealed Worker without inheriting execution rights? |
| ADR-0061 | [Paused PAPER authorization](0061-paused-paper-authorization.md) | Which checks allow a first fresh decision on the original continuous contract? |
| ADR-0062 | [Review one additional Task](0062-expired-task-addition.md) | How can a new recipient be approved without moving cash or resetting existing obligations? |
| ADR-0063 | [Independent Spot recovery](0063-recovered-independent-spot.md) | What must a synthetic owner verify through first write? |
| ADR-0064 | [Revoked desk cash return](0064-revoked-desk-cash-exit.md) | Which sibling reservations can remain in a controlled Spot desk during a cash exit? |
| ADR-0065 | [Windows build selection](0065-windows-selection.md) | How do installation changes preserve a prior copy and fence obsolete callers? |
| ADR-0066 | [Independent Grant limits](0066-independent-grant-limits.md) | Which cash and time constraints remain when a Grant limit is switched off? |
| ADR-0067 | [Controlled Grant renewal](0067-controlled-grant-renewal.md) | How does a separate operator process schedule a cancellable occurrence? |
| ADR-0068 | [Shared PAPER restart](0068-shared-paper-restart.md) | How can one paused Worker resume while sibling STOPs survive the next restart? |
| ADR-0069 | [Controlled Spot terminal facts](0069-controlled-spot-terminal-facts.md) | How can an owner reject changed history under a previously observed terminal ID? |
| ADR-0070 | [Open Spot inventory bracket](0070-controlled-spot-open-bracket.md) | How can a controlled reader detect replacement of an equal-value bid during history collection? |
| ADR-0071 | [Shared PAPER pause with one acknowledged IOC](0071-shared-paper-pending-ioc.md) | How can a snapshot Worker resume after settlement changed a sealed ledger? |
| ADR-0072 | [Controlled Spot attribution](0072-controlled-spot-attribution.md) | When can a delayed placement receipt remove a duplicate external hold? |
| ADR-0073 | [Controlled Spot origins](0073-controlled-spot-origins.md) | Which historical responsibilities can be identified after the local order prefix is lost? |
| ADR-0074 | [Two pending orders in shared PAPER](0074-shared-paper-pair.md) | How can one accepted pair settle across different Service owners before a fresh decision? |
| ADR-0075 | [Controlled Spot history continuity](0075-controlled-spot-history-continuity.md) | What evidence survives a failed first check or a terminal order after local loss? |
| ADR-0076 | [Confirm an unfilled cancellation](0076-controlled-spot-unfilled-cancellation.md) | Which quarantined hold may leave the projection after order loss? |
| ADR-0077 | [Schedule a single execution standby](0077-execution-connection-scheduling.md) | How should a placement prepare the next connection without sharing cancellation responses? |
| ADR-0078 | [Post controlled Spot buys after prefix loss](0078-controlled-spot-buy-settlement.md) | Which opening and trade evidence can support a debit without an OMS order? |
| ADR-0079 | [Settle successive controlled Spot batches](0079-controlled-spot-settlement-batches.md) | How can a lost manual buy and a later strategy sale preserve independent inventory? |
| ADR-0080 | [Preserve open quantities and settle partial terminals](0080-controlled-spot-partial-terminals.md) | Which observations must a later statement preserve before partial executions can be paid? |
| ADR-0081 | [Read a sealed Spot archive in quarantine](0081-quarantined-spot-archive-replay.md) | How can a replacement Service account for several books while keeping all order authority disabled? |
| ADR-0082 | [Capture original Spot placement receipts before recovery](0082-controlled-spot-placement-receipts.md) | What survives if the venue accepts a bid and the original Service exits before receiving its reply? |
| ADR-0083 | [Reconstruct controlled Spot capital history](0083-controlled-spot-capital-history.md) | Which opening and later activations fund a recovered placement? |
| ADR-0084 | [Read-only listing and recovery](0084-read-only-listing-and-recovery.md) | Which listing, wallet and historical boundaries must agree before migration? |
| ADR-0085 | [Retain controlled Spot origins](0085-controlled-spot-custody.md) | What evidence survives loss of the writer and its database? |
| ADR-0086 | [Stopped PAPER receipt evidence](0086-stopped-paper-receipt-evidence.md) | What can a stopped replacement show without assuming delivery? |
| ADR-0087 | [Inspect local cash sources and retain simulated responses](0087-local-depth-observations.md) | How does discovery stay account-free and which evidence can link a withheld response? |
| ADR-0088 | [Shared PAPER first placement](0088-shared-paper-first-placement.md) | When may the writer retire a review after a decision with no order? |
| ADR-0089 | [Local cash continuation](0089-local-cash-continuation.md) | How can a new process verify a cash prefix and continue a depleted book without repeating placements? |
| ADR-0090 | [Later controlled Spot allocation](0090-controlled-spot-later-allocation.md) | Which balance applies when the original bids predate another allocation? |
| ADR-0091 | [Local schedule and continuation](0091-local-schedule-and-continuation.md) | How can identical visible prefixes keep their original decisions when later data changes? |
| ADR-0092 | [Bounded local cash extension](0092-bounded-local-cash-extension.md) | Which ordinary spot inputs can change without editing the shared host? |
| ADR-0093 | [Covered local delivery](0093-local-covered-delivery.md) | Which covered assets remain unavailable until the value date? |
| ADR-0094 | [Historical product selection](0094-historical-product-selection.md) | How do old routes retain their native rules across the extraction? |
| ADR-0095 | [Covered arrival and depth](0095-covered-arrival-and-depth.md) | When do competing orders reserve funds and consume displayed liquidity? |
| ADR-0096 | [Reference signals and financial revisions](0096-local-signal-and-account-revision.md) | What can a reference observation contribute to an independently funded decision? |
| ADR-0097 | [Local committed reconstruction](0097-local-committed-reconstruction.md) | Which original witnesses and receipt boundaries permit a read-only reconstruction? |
| ADR-0098 | [Dated delivery Journal](0098-dated-delivery-journal.md) | What evidence permits reconstruction of a covered pair after losing the original database? |
| ADR-0099 | [Covered epoch reconciliation](0099-covered-epoch-reconciliation.md) | How do successive writers verify a covered account when a committed delivery has no acknowledgement? |
| ADR-0100 | [Restore covered generations](0100-restore-covered-generations.md) | What permits an interrupted archive import to resume in a new database? |
| ADR-0101 | [Witnessed PAPER refusal](0101-witnessed-paper-refusal.md) | When can a private Worker receive a lost rejection without a new trading lease? |
| ADR-0102 | [Paused checkpoint publication](0102-paused-checkpoint-publication.md) | When may the Service acknowledge the snapshot consumed by a paused Worker? |
| ADR-0103 | [Paused step commitment](0103-paused-step-commitment.md) | How can a surviving owner verify a saved callback after losing the Worker reply? |
| ADR-0104 | [Paused input continuity](0104-paused-input-continuity.md) | Which market and observer state must survive a paused account refresh? |
| ADR-0105 | [Verified paused Python event delivery](0105-paused-python-event-delivery.md) | How can a controlled PAPER owner verify a strategy that depends on individual fills? |
| ADR-0106 | [Multi-level covered IOC execution](0106-covered-multi-level-ioc.md) | How do several executions share a reservation and a single fee policy? |
| ADR-0107 | [Delayed quote fees on funded executions](0107-reported-covered-fees.md) | How can a late fee or rebate change cash and FIFO attribution after delivery? |
| ADR-0108 | [Native partial fills across a managed PAPER pause](0108-paused-native-partials.md) | How can a Worker distinguish two same-price trades on one order while keeping a real pause and separate trading authority? |
| ADR-0109 | [Fee confirmation after a managed PAPER pause](0109-paused-fee-confirmation.md) | How can a replacement distinguish the specific native trade and keep a confirmed fee from being charged twice? |
| ADR-0110 | [Shared PAPER coverage across a stopped sibling](0110-interleaved-paper.md) | How can a paused strategy prove an entire interval without consuming a different strategy’s reports? |
| ADR-0111 | [Reviewed Rust process for shared PAPER](0111-rust-paper-callback.md) | How can two implementations prove the same behavior while retaining separate launch and recovery contracts? |
| ADR-0112 | [One built-in account refresh across a shared pause](0112-paper-snapshot.md) | How does a Worker preserve its market state while the owner processes concurrent trades? |
| ADR-0113 | [First quote fee on a settled PAPER buy](0113-paper-first-fee.md) | How does the shared Core distinguish an outstanding fee from zero and retain its hold across terminal release and replay? |
| ADR-0114 | [First debit across managed PAPER restarts](0114-managed-paper-first-fee.md) | What evidence permits a first debit, a wallet observation and a separate Worker review? |
| ADR-0115 | [Second desk bid across an allocation](0115-controlled-spot-later-bid.md) | Which reservation was present at the draw and which origins can the stopped observer claim? |
| ADR-0116 | [Bounded incremental cash input](0116-local-cash-stream.md) | How can a local strategy consume one book at a time and resume without replenishing depth? |
| ADR-0117 | [Offline local cash audit](0117-offline-cash-audit.md) | Which receipt effects are still missing at an independently witnessed historical cut? |
| ADR-0118 | [Controlled revocation](0118-controlled-spot-revocation.md) | How can an old order settle after the grant closes? |
| ADR-0119 | [Native rules for dated delivery](0119-native-covered-program.md) | Which sizing decisions can a Spot, equity, ETF or FX simulation share? |
| ADR-0120 | [Visible program inputs and listing calendars](0120-incremental-covered-programs.md) | How can one funded strategy enter and exit on different sessions without future inputs? |
| ADR-0121 | [Isolated program Worker](0121-isolated-program-worker.md) | How can a separate process propose a dated order while the owner retains funds and recovery evidence? |
| ADR-0122 | [Local PAPER pause and delivery](0122-covered-paper-pause.md) | Which states survive a stopped Worker, and which checks allow a fresh decision? |
| ADR-0123 | [Dated Service and Journal](0123-covered-service-journal.md) | How does a paused simulation distinguish a verified posting from an uncertain commit? |
| ADR-0124 | [Inspect a reserved input](0124-publication-inspection.md) | Which economic facts can a frozen owner report after a lost acknowledgment? |
| ADR-0125 | [Fee observations for strategy fills](0125-program-fees.md) | How does a strategy account for a reported charge without taking another trading decision? |
| ADR-0126 | [Review the first shared write](0126-shared-write-review.md) | Which receipts and stopped installations must still match after an empty decision? |
| ADR-0127 | [Interleaved reference and trading books](0127-signal-stream.md) | When may a funded strategy consume a separate observation after a restart? |
| ADR-0128 | [Keep the first shared write under review](0128-shared-zero-prefix.md) | What allows a fresh placement after the opening order wrote zero bytes? |
| ADR-0129 | [Local market capabilities](0129-local-market-capabilities.md) | Which facts bind a market selection to the data and permissions reviewed? |
| ADR-0130 | [Stopped recovery for an unsent order](0130-stopped-unsent-order.md) | How can recovery account for a zero-byte sale without inventing a venue report? |
| ADR-0131 | [Retain sources and map fields](0131-source-retention.md) | How can agents discover unused fields without making every source conform to one file format? |
| ADR-0132 | [Publish large Bar datasets atomically](0132-large-bar-datasets.md) | How can an Agent read a large validated dataset without seeing an incomplete result or losing time precision? |
| ADR-0133 | [Perpetual funding coverage](0133-perpetual-funding-coverage.md) | Why must an overlapping funding query repeat known payments even when the wallet balances? |
| ADR-0134 | [Reverted redemption fees](0134-reverted-redemption-fees.md) | How do we retain an exact wallet cost when the redemption failed and ownership remains uncertain? |
| ADR-0135 | [Linear perpetual configuration](0135-perpetual-configuration.md) | How do Replay and Service use the same margin and quantity conventions? |
| ADR-0136 | [Pending refusal durability](0136-pending-refusal-durability.md) | What must be durable before a Worker can receive a pending release refusal? |
| ADR-0137 | [Wallet funding history](0137-wallet-funding-history.md) | How does a complete statement confirm payments already recorded by the native income reader? |
| ADR-0138 | [Order attribution](0138-order-attribution.md) | How does an account order retain its original strategy and contract after replacement? |
| ADR-0139 | [Pending receipt identity](0139-pending-receipt-identity.md) | Which proposal may an ordered local refusal consume? |
| ADR-0140 | [Contract history](0140-contract-history.md) | How can paged orders, fills and decisions stay on one contract and Journal revision? |
| ADR-0141 | [Stopped refusal observation](0141-stopped-refusal-observation.md) | What can a new Service report without the original in-memory proposal? |
| ADR-0142 | [Prediction wallet inventory](0142-prediction-wallet-inventory.md) | How can recovery detect a working order after loss of the local order record? |
| ADR-0143 | [Prediction fill history](0143-prediction-fill-history.md) | How can recovery detect a completed execution when the local order ID is gone? |
| ADR-0144 | [Wallet event comparison](0144-prediction-log-comparison.md) | How can recovery detect a successful trade page that silently omitted a fill? |
| ADR-0145 | [Replace a lost Journal while paused](0145-paused-journal-replacement.md) | Which economic records can move to a new database without carrying over trading authority? |
| ADR-0146 | [Frozen custody recovery](0146-frozen-custody.md) | What can be reconstructed when neither the management directory nor its Journal is available? |
| ADR-0147 | [Controlled USD-M history](0147-controlled-usdm-history.md) | How can a stopped owner find unrecorded perpetual executions when no local order ID survives? |
| ADR-0148 | [Registered snapshot simulation](0148-registered-snapshots.md) | How can an operator run a strategy on a retained book without copying the tape or granting execution at import? |
| ADR-0149 | [Delivery after a frozen market cut](0149-delivery-clocks.md) | How can a new Replay process post pending deliveries after the last visible book without admitting another order? |
| ADR-0150 | [Registered portfolios](0150-registered-portfolios.md) | How do independent book registrations share one funded simulation and a single delivery timeline? |
| ADR-0151 | [Controlled USD-M execution custody](0151-controlled-usdm-execution-custody.md) | How can a stopped replacement detect a consistent omission after losing the local orders? |
| ADR-0152 | [Windows PAPER pool ownership](0152-windows-paper-pool.md) | How do separate controlled Service directories exclude one simultaneous writer? |
| ADR-0153 | [Controlled prediction receipt custody](0153-controlled-claim-receipts.md) | How can a stopped replacement find a fill missing from both discovery indexes? |
| ADR-0154 | [Spot contract settlements](0154-spot-contract-settlements.md) | How do movements and surviving lots stay with the original contract across replacement? |
| ADR-0155 | [Detached PAPER refusal](0155-detached-paper-refusal.md) | How can a controlled owner receive a witnessed refusal after Service loss without restarting the strategy? |
| ADR-0156 | [PAPER perpetual breach recovery](0156-paper-breach-recovery.md) | How can replay verify the first maintenance STOP when later fills change the position? |
| ADR-0157 | [Redemption recovery](0157-redemption-recovery.md) | How do recorded receipts, share holds and completion markers agree after STOP? |
| ADR-0158 | [Terminal contract status](0158-terminal-contract-status.md) | How can an operator read a completed order after its subscription was replaced? |
| ADR-0159 | [Queued capital risk](0159-queued-capital-risk.md) | Can a queued strategy placement survive a temporary account block or an intervening ambiguous send? |
| ADR-0160 | [Registered PAPER owners](0160-registered-paper-pools.md) | How can declared aliases and an independent wallet record prevent a second local deployment after owner exit? |
| ADR-0161 | [Interrupted native cancellations](0161-native-cancel-tails.md) | How do resting, list and conditional orders retain cancellation uncertainty after a writer interruption? |
| ADR-0162 | [Capital and missing cancellation history](0162-capital-cancel-history.md) | When may a resting order qualify for a handoff or a revoked desk return? |
| ADR-0163 | [Controlled USD-M child history](0163-controlled-usdm-child-history.md) | How does a terminal child reconcile to its original stop without transferring ownership? |
| ADR-0164 | [Spot inventory after a book transfer](0164-spot-origin.md) | Which costs and charges follow original fills across books? |
| ADR-0165 | [Competing child orders](0165-recovery-child-identity.md) | When does a second claim to a list leg or triggered execution block recovery? |
| ADR-0166 | [Worker suffix integrity](0166-worker-suffix-integrity.md) | When may an interrupted input append be repaired? |
| ADR-0167 | [Closed copy comparison](0167-closed-copy.md) | Which shutdown observations must agree with the terminal Journal event? |
| ADR-0168 | [Offline checkpoint reconstruction](0168-offline-rebuild.md) | When can a lost checkpoint be regenerated without choosing an earlier writer? |
| ADR-0169 | [Controlled archive](0169-controlled-archive.md) | How are historical files bound to the original controlled copy and decisions? |
| ADR-0170 | [Checkpoint predecessor](0170-checkpoint-pointer.md) | How does the private publisher detect a valid older pointer across wakes? |
| ADR-0171 | [Interrupted archive](0171-interrupted-archive.md) | What can be read after interruption when an outside history may have changed? |
| ADR-0172 | [Transferred lots at restore](0172-transfer-recovery.md) | How much of a fill can a previous holder still claim? |
| ADR-0173 | [Contract history by product](0173-contract-products.md) | Which claim and perpetual movements can be attributed to an original order? |
| ADR-0174 | [Missing simulator acceptance](0174-lost-simulator-receipt.md) | When can the Journal supply a lost simulator reply? |
| ADR-0175 | [Stopped PAPER input gaps](0175-stopped-paper-input-gap.md) | Can a checkpoint with no pending proposals conceal subsequent durable input? |
| ADR-0176 | [USD-M conditional cancellation evidence](0176-conditional-cancel-readback.md) | Which facts must survive preparation of a conditional cancellation? |
| ADR-0177 | [Account evidence during unsent recovery](0177-unsent-account-review.md) | Can a current resource match override an earlier inventory conflict? |
| ADR-0178 | [Reconcile a partially filled stop after cancellation](0178-partial-stop-history.md) | When can a canceled MARKET child enter a controlled account comparison? |
| ADR-0179 | [Bind the first shared PAPER write to the resumed sessions](0179-shared-paper-first-sessions.md) | What closes the gap between disconnect detection and processing a queued first order? |
| ADR-0180 | [Invalidate queued shared PAPER placements on a Spot book gap](0180-paper-spot-book-gap.md) | Can a replacement snapshot validate an earlier queued placement? |
| ADR-0181 | [Verify a risk veto during stopped PAPER fee replay](0181-paper-risk-veto-replay.md) | How can an intact risk refusal prove non-delivery in the local fee fixture? |
| ADR-0182 | [Scope simulated PAPER claim settlement to one outcome and run](0182-scoped-paper-resolution.md) | When may isolated PAPER Replay post a supplied outcome? |
| ADR-0183 | [Verify both outcome identities during resolution](0183-outcome-identity-before-payout.md) | Can a complete payout partition establish the identity of the winning token? |
| ADR-0184 | [Reuse registered Spot inputs in Custom backtests](0184-registered-spot-inputs.md) | How can the desktop reuse a precise registered version without another upload or approval? |
| ADR-0185 | [Verify the original fixed USD-M book before linking order history](0185-static-perpetual-receipts.md) | Which record identifies the perpetual allocation behind an order? |
| ADR-0186 | [Reopen a changed history section after an explicit refresh](0186-contract-history-refresh.md) | How can fills and decisions remain readable when the Journal advances? |
| ADR-0187 | [Separate an earlier PAPER pause from a stopped replacement](0187-paper-interrupted-stop.md) | What can a stopped replacement report after first-write session loss? |
| ADR-0188 | [Check earlier local receipts before reporting a missing final ACK](0188-prior-cash-receipts.md) | Which retained evidence must agree before reporting an unresolved handoff? |
| ADR-0189 | [Keep accepted obligations visible across wallet checks and recovery](0189-shared-reservation-recovery.md) | What can a shared wallet release after a partial write? |
| ADR-0190 | [Resume one explicitly paused PAPER strategy after risk refusals](0190-unsent-shared-pause.md) | What proves an empty simulated trade history after a shared risk refusal? |
| ADR-0191 | [Exclude simultaneous writers to the same simulated records](0191-paper-stream-writers.md) | Can independent PAPER lanes use the same display account without sharing mutable records? |
| ADR-0192 | [Verify each refusal and terminal in a shared PAPER pause](0192-mixed-paper-history.md) | Can a sealed pause cover both completed orders and pre-transport risk refusals? |
| ADR-0193 | [Read one LIVE Trading Records screen at a single durable head](0193-live-records-snapshot.md) | How can a visible page and its summaries share the same replay? |
| ADR-0194 | [Return free Spot inventory to the original desk after revocation](0194-revoked-spot-inventory-exit.md) | How can the operator recover settled lots without reopening a grant? |
| ADR-0195 | [Check registered PAPER wallet history on reopen](0195-registered-wallet-reopen.md) | Can an earlier wallet contradiction hide behind a matching published head? |
| ADR-0196 | [Price a covered IOC with adverse ticks](0196-adverse-tick-slippage.md) | How can execution cost change while the strategy sees the same book? |
| ADR-0197 | [Complete a reserved PAPER replacement while paused](0197-paused-replacement-publication.md) | Which evidence allows an interrupted publication to finish without repeating settlement? |
| ADR-0198 | [Preserve the selected predecessor and user files](0198-selection-and-owned-files.md) | Which installation should a rollback select and which files may an uninstall remove? |
| ADR-0199 | [Local writer evidence and single-installation review](0199-local-writer-and-resume-evidence.md) | How can a closed local writer reserve identifiers and a paused installation request recovery without releasing unknown liabilities? |
| ADR-0200 | [Verify the predecessor of a stopped program change](0200-program-boundary.md) | Which historical inputs may differ after a program upgrade? |
| ADR-0201 | [Price local volume and project historical portfolio returns](0201-local-volume-and-returns.md) | What history determines a fee tier and which flows contribute to a portfolio return? |
| ADR-0202 | [Separate PAPER identity, program selection and custody](0202-paper-ownership-and-program-selection.md) | How can a replacement claim the right stream without acquiring permission to trade? |
| ADR-0203 | [Preserve the original order across repeated PAPER pauses](0203-repeated-paper-settlement.md) | Which writer owns an acknowledged order after its replacement becomes active? |
| ADR-0204 | [Extend a PAPER order range without changing its owner](0204-paper-range-renewal.md) | Which ordinals can be used while renewal or writer handoff is in progress? |
| ADR-0205 | [Reconcile interrupted PAPER strategies separately](0205-interrupted-paper-workers.md) | What survives a Worker exit, a lost Service or a partially filled pause? |
| ADR-0206 | [Verify independent Spot inventory](0206-controlled-spot-isolation.md) | When can a third contract sell despite disputed bids? |
| ADR-0207 | [Register native strategy slots](0207-native-client-session.md) | Which writer and contract own an ordinal range? |
| ADR-0208 | [Restore reviewed PAPER subscribers](0208-reviewed-paper-events.md) | Which missed observations may update a paused Worker? |
| ADR-0209 | [Preserve independent native and callback evidence](0209-native-history-and-reviewed-continuation.md) | What survives a database restore, ambiguous placement or approved PAPER handoff? |
| ADR-0210 | [Account for concurrent Spot limits](0210-independent-spot-limits.md) | When can a funded strategy place a bounded order during another placement dispute? |
| ADR-0211 | [Separate order observations from trading authority](0211-order-isolation.md) | Which evidence may restrict an independent placement after another order loses its receipt? |
| ADR-0212 | [Resume individual strategies and reserve shared cash](0212-shared-recovery.md) | When may a previously running contract continue and use another book's idle cash? |
| ADR-0213 | [Offline maintenance](0213-offline-maintenance.md) | How can a stopped legacy installation be upgraded without asserting a clean writer exit? |
| ADR-0214 | [Market visibility and retained order review](0214-market-visibility.md) | Which current observations may inform discovery and independent review? |
| ADR-0215 | [Request dependencies and independent observations](0215-request-dependencies.md) | Which resources can an unresolved request affect? |
| ADR-0216 | [Expired cash](0216-expired-cash.md) | How does free cash outlive a placement lease? |
| ADR-0217 | [Contract cash](0217-contract-cash.md) | When can the desk reuse released cash after termination or revocation? |
| ADR-0218 | [Order review](0218-order-review.md) | How do subscription, confirmation and historical review stay independent? |
| ADR-0219 | [Historical order monitoring](0219-historical-monitor.md) | When may a recovered order wait without a polling deadline? |
| ADR-0220 | [Account cash at order admission](0220-account-funded-contracts.md) | How can a strategy keep accounting ownership without an initial transfer? |
| ADR-0221 | [Reviewed strategy membership](0221-strategy-membership.md) | How can another strategy join a task while existing contracts keep running? |
| ADR-0222 | [Controlled desk ownership](0222-controlled-desk-owner.md) | How does a normal loopback writer verify a strategy grant and its principal review? |
| ADR-0223 | [Contract review across idle decisions](0223-idle-contract-review.md) | When can a contract be confirmed while another strategy evaluates market data? |
| ADR-0224 | [One desktop review through confirmation](0224-desktop-review-continuity.md) | How does a private desktop preserve the reviewed command across empty decisions? |
| ADR-0225 | [Capacity across a local reservation](0225-reservation-overlap.md) | Which changes invalidate a wallet read before the first write? |
| ADR-0226 | [Queued placement revalidation](0226-placement-revalidation.md) | When can a queued order survive a wallet refresh during historical review? |
| ADR-0227 | [Order review and release](0227-order-review-and-release.md) | Which changes retire another placement and what proves non-delivery? |
| ADR-0232 | [Backtest diagnostics](0232-backtest-diagnostics.md) | How can a client inspect a task without reconciliation? |
| ADR-0233 | [MCP tool audience](0233-mcp-tool-audience.md) | How can clients distinguish research tools from Parent and human actions? |
| ADR-0234 | [Synchronous research receipts](0234-synchronous-research-receipts.md) | When can a client verify a new research command through an existing adapter? |
| ADR-0235 | [Optional local position observations](0235-local-position-observations.md) | How can a Parent inspect historical holdings without a venue refresh? |
| ADR-0236 | [Verified report pages](0236-verified-research-pages.md) | How can a research client read original Markdown without acquiring file access? |
| ADR-0231 | [Order reservations and recovery](0231-order-reservations-and-recovery.md) | Which evidence can retire a queued order or restore one operator action? |
| ADR-0230 | [Contract closure and order review after venue reports](0230-contract-closure-and-report-review.md) | When can an earlier exit or a separate execution affect a pending order? |
| ADR-0229 | [Separate local observations, public captures and Paper control](0229-mcp-observation-and-control.md) | Which rights does a connected Agent have? |
| ADR-0228 | [Exit review and desktop task identity](0228-exit-and-task-identity.md) | What binds a delayed action to the original request? |

## Maintaining the record

Use the next available number for changes to ownership, durable formats, recovery, authority or other costly decisions. Explain the problem, decision, scope, alternatives, trade-offs, verification and conditions for reconsideration. Cite source files, test names or commits.

Mark proposals as proposed. On adoption, record the evidence and actual scope. When replacing a decision, link the old and new records in both directions and preserve the original context. Record routine fixes in the development log and defect register.

[Architecture](../../ARCHITECTURE.md) · [Roadmap](../../ROADMAP.md) · [Testing](../../TESTING.md) · [2.3.1 validation](../../VALIDATION-2.3.1.md)
