# Defects and open work

**English** · [简体中文](defect_CN.md)

Started with the 2.3.1 candidate. Fixed entries describe verified source behavior. See the [release notes](RELEASE-NOTES.md) for availability and the [development log](DEVLOG.md) for history.

## PAPER-01

**Open · A stopped Paper strategy cannot restart in place at the same version.** Stop a running strategy in Paper and wait for its worker to exit. The desktop offers “How to restart” without an action to resume it. QA 7 demonstrated the stop and clean exit. Restart remains untested.

[The activation entry point](mcp/myrmeon_mcp_product.py) requires a ready worker. In the [native lifecycle](native/myrmeon-runtime/src/service_lifecycle.rs), install rejects same-version replacement, restore_clean requires evidence across service restarts, and activate checks the latest stop. Resubmitting the identical plan cannot resolve this.

Acceptance requires running, stopping and starting the selected strategy with the service still running and no Agent involvement. Reconcile open orders, fills, positions and outstanding settlement while preserving ledger continuity. Repeated clicks or lost receipts must never create a second worker or duplicate orders. An old request cannot release a newer stop. Never replay a completed one-time contract automatically. Explain changes to version, settings, account or permissions and retain existing checks. Leave Live and other strategies unaffected.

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


## UI-01 · Desktop Funding and Risk workflow

**Open · Implemented in the working tree, absent from the installed candidate** · 2026-12-20

The strategy center now exposes Funds & risk for Live and Paper accounts. Controlled Spot supports reviewed postings. Verified private Binance Spot accounts can review principal transfers. Other Live accounts retain a read-only status view. The isolated window showed the three expected totals. In the first window test, an order permission label could be mistaken for a funding restriction. Balance evidence can also lag behind a durable receipt.

Acceptance requires an account overview, first allocation, top-up, split, return, profit policy and settlement, protection, contract review and recovery of receipts after reconnect. Keep simulation-only actions separate. Show unavailable actions and reasons without granting new authority. Verify both success and rejection for F01–F12, then complete U01–U08, including duplicate confirmation, restart and disconnected operation.

**Retest** — The window rejected 1,201, accepted a 200 top-up and found the original receipt. A separate synthetic account returned all 800 in a narrow English window. Reopening showed the same ID, 10,000 free, 0 managed and 2,000 allocatable. The first reopen showed unverified balances with an older runtime script in the fixture. Matching that script to the bridge restored the readout on recheck. Package the desktop, bridge, runtime script and services together. A complete test using one build remains open.

## T17 · Returned books occupying the settlement queue

**Scheduling defect fixed. Overall performance acceptance remains open.** A hundred eligible dormant books placed the only active book 101st. The ledger preserves the policy and its phase and derives the same queue during normal processing and recovery. A book sleeps only after full return or split, closure of its contract generation and clearance of remaining economic obligations. The zero-principal counterexample with retained profit stays scheduled. A new deposit resumes overdue settlement on the original phase.

Only the active book triggered once initially and after each of 11 recoveries. Two active books settled 8 and 4 times across eight time points. Cancellation and settlement tail latency and full T17 coverage remain open. See the [regression tests](native/myrmeon-core/tests/capital_management/desk.rs).

## PREC-01 · Validate precision and quantity limits per instrument

**Open · Adapter compatibility** · Proposed 2026-12-07, recorded 2026-12-20

The original assessment found adequate headroom for the target Binance and Polymarket markets. It made no guarantee about every instrument. Keep the eight-decimal representation and check each instrument against current venue rules.

In `native/myrmeon-core/src/fixed.rs`, price and quantity have eight fractional digits each. Their product has sixteen before rounding to the eight-decimal cash scale. This cannot represent order prices from 1e-9 to 1e-12 or single base quantities beyond the type limit.

The December 7 note described KuCoin markets moving from nine to ten digits and others from ten or eleven to eight or ten. Specific markets and announcements still need verification. Use current instrument metadata for admission.

- Check tick size, quantity step, price range and maximum order size on registration and rule changes. Use exact decimals and distinguish trailing zeros from significant digits.
- Reject new orders for unsupported, missing or overflowing rules. Report the field, input and supported range. Never silently truncate or reprice. Preserve cancellation, reports and reconciliation for existing orders.
- Test 1e-8 through 1e-10, 1e-12, maximum quantity and one step beyond. Test rule changes in both directions and isolation of other instruments.

## G01 · Persistent protection prevented funding and left empty books unvalued

**Fixed in controlled spot tests** · 2026-12-20 · `29c17a1`

Statistics and untriggered loss limits could block a full return or split. Pending credits could also prevent valuation with no refresh after confirmation.

Funding now checks current evidence and refreshes valuation after journal acknowledgement. Recovery from a durable transfer missing its required valuation retains the `INCOMPLETE_RISK_PREFIX` restriction. Breaches, unresolved exposure and incomplete evidence still block funding.

- `revolving_exit_with_loss_replays_protection_and_requires_flat_inventory` starts with 80 and a 0.008 fee. Return 79.992 or split it equally into two lots of 39.996. After reinvesting 19.998, daily loss remains 0.008 and drawdown one basis point. B retains a valid valuation after trading and restart.
- Filter Core tests by `desk_loss_evidence`. Run `tools/check_desk_funding.py` with isolated debug binaries and PostgreSQL tools using `--scenario split --split-risk account` and `--scenario split --split-risk statistics`.

## Spot FIFO · Earlier buy arrives in full after a later buy

**Fixed** · `df450ac`, `101d05c`

Receive one unit at 110 (#100) before the earlier unit at 100 (#99). Selling one unit at 105 used to realize −5 and leave cost 100. Proven execution order gives +5 and remaining cost 110 across continuous processing, recovery, checkpoint and replay. If settled sales prevent safe reconstruction, block new risk pending reconciliation.
