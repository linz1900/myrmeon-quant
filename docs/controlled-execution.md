# Native identity, independent Spot orders and PAPER recovery

These are native Service options in 2.5.0 rebuild 5. They do not enable trading, change the approved adapter or grant credentials. The local verification environment uses numeric loopback endpoints, separate synthetic accounts, a private Journal and disposable PostgreSQL. Its peer, operators and sample evidence are excluded from the distribution. No production account or venue was used for acceptance.

## Private strategy grants in the follow-up candidate

A registered synthetic Spot UID or prediction wallet can identify the original private desk on loopback. A private capital STATUS returns the writer's owner proof and service digest. The CLI requires both before a review on an ordinary controlled lane. Use the same registered instrument and private operator throughout. The historical fixture directory is unnecessary for these paths. The development repository documents the ownership checks in ADR 0222.

For a configured private controlled desk with a current grant, choose the account explicitly in Live trading. Open Import Strategy, supply the contract, review the additional strategy and confirm once. Use My orders to check the service's delivery record. The desktop reuses the original registered loopback writer. This route cannot perform an initial cash transfer or switch to LIVE. The development repository documents review continuity in ADR 0224.

## Preserve the original account

Use the existing account, namespace, opening, stream and historical records. Bind the inventory **before** approving a generated Service configuration. A new run with a different namespace cannot replace the original. Changing an approved LIVE configuration requires the existing credential revision workflow with the same ownership and binding. Do not edit the old approval. The desktop does not supply a trusted inventory.

For native Binance Spot or USD-M use the following fields in the Service `recovery` object. The inventory path must be absolute. Use a separately trusted historical record from the original exclusive writer, including any unspent reservations. Pin the SHA-256 of its exact bytes. A self-reported digest, a maximum observed suffix or repeated matching pages cannot establish completeness.

| Field | Meaning |
| --- | --- |
| `native_client_inventory` | Original UTF-8 JSON document, schema `myrmeon-native-client-inventory/1`, up to 32 MiB. |
| `native_client_inventory_sha256` | SHA-256 in hexadecimal. Verify the original configuration and document together. |
| `native_client_range` | JSON Boolean. Opt in with `true` to reserve durable native ranges. Separate from PAPER numbering. |
| `native_client_format` | The default is `TAGGED_V1`. For 32 to 34 byte prefixes explicitly select `DECIMAL` to retain a finite digit suffix without a visible tag. Never shorten the prefix or switch on failure. |

The inventory document binds `account`, `venue`, `product`, `namespace`, `logical_run`, `risk_domain` and `opening_digest` to the original Service opening. Supply `uid` as the Spot account UID string or USD-M balance alias, all configured `symbols`, the earliest covered `first_ms`, and true `complete` and `exclusive` flags. Include the original `upper_exclusive` and `orders` with symbol, orderId, clientOrderId and tradeIds. Only an independently proven empty opening starts at one with an empty list. Optional `page_size` ranges from 2 to 1,000. Account evidence must still agree with signed order, trade, parent, open-order and account reads. Missing pages, expired history, unclaimed orders or a missing upper bound keep sending closed. Only an unpinned synthetic loopback fixture can use the earlier private challenge protocol.

## Funding during disputed placements

This exception applies to an active continuous Binance Spot contract with a verified native opening. It covers one standalone limit order per decision. The order can buy or sell with GTC (remain open) or IOC (immediate execution and cancellation of the remainder). Existing grants, capital, price bands, verified market data and deadlines still apply. No new operator switch or per-order approval is required. Use only the originally approved strategy and its existing permissions.

A single configured pair can qualify when the original account, grant, registered instruments, signed history and balances all cover exactly that scope. Omitting another configured pair invalidates the proof. The earlier counted-history loopback route keeps its narrower rules. Gaps, losses of original evidence, unresolved settlement and unsupported costs block the exception.

### How to interpret a refusal

- **Ownership.** A and B keep their unresolved bid reservations including fees. C can use only verified inventory or cash allocated to C. An unassigned buy adds no inventory to C. A transfer requires its original receipt and source lots. No tag, wallet balance or similar order terms can establish the missing owner.
- **Remaining funds.** The Service compares current native open orders and trades with the Journal. It accounts for each confirmed partial execution and the remaining hold separately. A matched order needs exact local and native identities. Anonymous bids still consume spare unallocated capacity. A sale needs delivered units plus any fee payable in base. A purchase needs the limit cost and fee coverage. Neither expected proceeds nor an unconfirmed cancellation restores buying power.
- **Account limits.** Even when C can fund the order, simultaneous executions must fit the shared position, in-flight exposure, turnover and open-order limits. A shortage leaves the new order blocked. A sibling's allocation cannot cover it.
- **Opposite orders.** A sell limit must be above every potentially executable account bid on that pair. A buy limit must be below every such ask. Equality counts as a conflict. The Service cannot resolve a conflict by repricing the order or cancelling another strategy's order.

For example, suppose two unknown bids are at 100 and C holds 0.10 units of the same asset from a separate proven purchase. Selling 0.04 at 105 can pass if every other check succeeds. Selling at 100 would cross the bids and is blocked. An acknowledged order still holds its unfilled quantity. Check actual fills and terminal records to establish settlement.

When several Workers share a market update, the Service can wait for the other Workers' verified no-order decisions to reach the Journal. If such a decision arrives during a scan, the Service may discard the scan and read the complete history once more within the original deadline. A financial change requires a fresh decision. Two potentially crossing proposals cannot use this waiting period to gain permission.

The proof expires within one second. The owner checks the original Worker, authority, account, history and funds before admission and again against the durable reservation. The Gateway checks the order-specific permit before transmitting. STOP, a changed risk or control state, a continuity gap or a stale proof prevents transmission. A confirmed no-send releases only that attempt. Uncertain attempts remain held. Recovery never replays the network request. An earlier no-send must match its original order and writer record. A digest-only checkpoint without the corresponding facts cannot restore that proof. If original client identities are missing at restart, the writer remains blocked even when an independent sale settled.

## Range handoff

Use the original namespace and original program and manifest. Static lanes require explicit execution authorizations. Managed contracts use confirmed capital activations. A Journal receipt and matching independent account and epoch records precede use of a range. For example, `lane-0123456789abcdefabcd-S070000016` indicates slot 07 and ordinal 42. Look up the containing range, contract instance, generation and book. A copied tag can identify a candidate only. The original order and native evidence determine ownership. Keep legacy decimal IDs, list parents, legs, aliases and USD-M trigger children distinct.

To inspect a supplied ID through an authenticated local Control connection, pass all four fields. Replace the account and the full client ID with values from the same lane.

```powershell
myrmeon-control.exe --config control.json --action status --account ACCOUNT --venue binance --product SPOT --client-order-id PREFIX-S020000001
```

The response field `client_tag_observation` describes the supplied string. Its attribution stays `EXTERNAL` even on an exact copy. A candidate can also point to an unused active ordinal. The lookup cannot establish submission. A consumed ordinal must match the original in-memory order. An archived order can return no hint. Use historical order evidence separately. During recovery, matching independent scans may report `unmatched_client_candidates` alongside a blocked result. These diagnostics cannot unlock the writer or authorize a cancellation.

Protect the independent credential catalogue when restoring a database. Do not roll it back together with the Journal and its epoch. A synthetic account uses a separate local record. Retirement skips the unused tail. A legacy writer needs a verified clean close at the original boundary. Restarting a writer does not restart trading. For an eligible static maintenance handoff the existing controller requires the matching STOP document digest, current approval, bound Worker and exact durable recovery cut. A pending response gives no authority. Emergency STOP remains closed. Expired, managed and single-use permissions cannot be renewed by this route. Use the matching recovered-mode action only under the original operating policy.

| Service result | Handling |
| --- | --- |
| NATIVE_CLIENT_ID_BOUND_UNVERIFIED or NATIVE_CLIENT_FRONTIER_UNVERIFIED | Preserve the original account. Check the independently known ceiling, range history, current account record and prior epoch. |
| NATIVE_CLIENT_ID_RANGE_UNCONFIRMED | Wait for the verified Journal acknowledgement and writer records. |
| NATIVE_CLIENT_ID_RANGE_EXHAUSTED | Stop affected new placements. Do not retry an earlier order with another ID. |
| NATIVE_CLIENT_ACTIVATION_MISMATCH | Verify the original contract, manifest, program and generation. |
| AWAITING_SEND_GRANT or PARENT_STOP | Keep sending closed until the applicable existing review succeeds. |

## Shared PAPER pause

Follow [reviewed custom strategies](custom-strategies.md#recovering-a-user-defined-paper-strategy). Only the approved shared PAPER pause permits this catch-up. An unexpected loss does not confer permission. Processing original observations is read-only for orders and balances. The Service applies each financial fact once. Current reviews still guard the first fresh decision and first placement.

Simulated fees normally post immediately. For a managed Spot lane with a local venue tape, ordinary restart and quote fees, select `paper_fee_policy` equal to `SPLIT_BUY_TERMINAL_V1` in the service specification before preparation to exercise delayed terminal fees on split buys. Keep the policy unchanged across epochs. This mode requires full history without an economic checkpoint, local PostgreSQL and no automatic recovery. Retain the exact Journal hold, trade and terminal. The pinned statement must contain every earlier `paper_first_fees` fact with schema `myrmeon-paper-first-quote-fee/1`, original hold, stable fact ID, amount and time. Missing or inconsistent evidence prevents continuation. Repeated confirmations do not charge twice. A fee that first posts after the fill changes the authoritative account and lot. It does not add a new event to the callback subscription.
