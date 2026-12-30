# Execution protection for a single account lane

## One decision per request

Core compares the proposed instrument, owner, side, native terms and limit with outstanding obligations. Service adds missing orders from the accepted observation, checks current cash, inventory and risk, and rechecks installed orders after Journal acknowledgement. At the first write Gateway evaluates the latest predecessor list using the same crossing and FIFO rules. A change in this list alone does not invalidate every queued order.

| Evidence | Scope |
| --- | --- |
| Missing status, matching identity and full hold | Preserve that order. Other requests can spend the remaining independently verified balance. |
| Higher cumulative quantity without complete receipts | Retain the higher observation as a dependency. Give no balance credit. Recheck sales in the affected book. |
| Conflicting terms, another order's identity, or a verified debit beyond its hold | Preserve the receipt evidence. Restrict shared funds if no adequate liability can be identified. |
| Invalid Journal, expired authority, explicit account STOP | The affected writer, grant or account cannot issue ordinary placements. |

A completed economic restore, a responsive process and a current order authorization answer separate questions. [Manual confirmations](manual-live.md) and strategy proposals share the final write checks.

These are native Service settings for an isolated candidate. Preserve the approved credential, venue, account and recovery owner. A risk change grants no send permission. Never point an older executable at a Journal containing new risk events.

## Position limits

Merge the following fields into the reviewed Service configuration, keeping its other limits. Values below illustrate the schema for synthetic Spot tests. There are no suggested trading amounts.

```json
{
  "risk_contract_version": "myrmeon-risk/2",
  "limits": {
    "confirmed_position_basis": "SPOT_REFERENCE",
    "max_position_notional": "150",
    "max_account_position_notional": "250"
  }
}
```

Both amounts are decimal strings. The first caps a strategy per instrument. The second caps the account per instrument and product. Omission or zero disables that layer. Negative caps are invalid. The boundary is inclusive. The Service rejects unconfirmed positive Spot or prediction limits and new account limits. Review and reauthorize the actual configuration and its digest. In older lanes a Spot cap could have no effect and a positive prediction cap prevented buys entirely.

- `SPOT_REFERENCE` values settled inventory including frozen inventory at the latest trusted execution reference and adds remaining bounded buys. Pending sales grant no credit. A missing price or insufficient bound blocks additions.
- `OUTCOME_FIFO_PUSD` counts recorded remaining lot cost and outstanding purchase commitments per outcome. Unspent budget includes applicable fees once. A missing cost basis requires reconciliation. Opposite outcomes have separate limits.
- `GROSS_PERP` retains existing margin, leverage, reduce-only and single-sender rules. Both position directions count. A limit cannot isolate part of a cross-margin wallet.

Existing committed obligations survive rejection. Investigate unknown or incomplete fills through the original order identities. Do not resubmit an uncertain order.

## Account observation and loss protection

For USD-M, set the quote age longer than the account refresh interval. When a flat wallet has no position row the background observer also requests the configured symbol’s public mark once per observation. Its original timestamp limits how long it can value a newly opened position. A missing or expired mark prevents protected additions while exposure cannot be valued. The mark supplies no account or trading authority. No order waits for a price query.

A lane can opt in through the following top-level Service block. The example enables the observer, account statistics and two synthetic thresholds. Omit the block for no new monitoring on an unconfigured lane. Omitting a committed threshold does not remove it.

```json
{
  "execution_risk": {
    "account_watch": true,
    "refresh_ms": 30000,
    "valid_ms": 120000,
    "max_quote_age_ms": 5000,
    "statistics": true,
    "policies": [
      {"scope": "account", "daily_loss": "300"},
      {"scope": "strategy:ema", "drawdown_bps": 1000}
    ]
  }
}
```

The observer requires a native venue. Refresh accepts 5000–300000 ms, validity accepts twice the period through 1800000 ms and defaults to four periods. Quotes expire after 1–300000 ms, normally 5000 ms or the observer validity interval for USD-M. For USD-M protection enable observation and use a mark lifetime longer than the refresh period. A price can expire sooner under the original execution deadline.

The observer compares the covered balances, open order identities and relevant margin or finalized claims to a stable local cut. A changed cut, missing page or incomplete evidence cannot certify the account. Polymarket supports up to 32 configured claims and requires a complete orders page. Native order lists with ambiguous leg identity cannot certify the cut. An observation is not a full historical reconciliation. Temporary failures never extend the previous deadline. Expiry blocks additions until a new match. Repeated identical mismatches on the same economic cut lock the lane. Resolve the facts, wait for durability and request explicit operator clearance.

Statistics alone set no loss threshold. Daily loss uses a UTC+8 day, starting at the first trusted valuation, adjusted for external net flows. Drawdown uses units adjusted for flows and a retained high-water mark. Daily loss is a positive settlement amount. Drawdown is an integer in 1–10000 basis points. Either threshold trips at equality. Missing bids or an unavailable USD-M mark invalidate exposed valuations. Existing latches survive rebound, day changes, policy changes and restarts. A replayed exposure without continuous mark coverage or an interrupted valuation requires manual risk review even when the latest balance matches.

## Operator control

Use the protected lane control file. Run `myrmeon-control --config CONTROL.json --action risk --request REQUEST.json`. Start with `{"action":"RISK_STATUS","scope":"account"}` or a `strategy:ID` scope. Read the current revision every time. A successful change initially returns `AWAITING_JOURNAL` or `DURABLE`. Retry an unchanged command with its original ID until durable. Never reuse the ID for a different request.

```json
{"action":"RISK_SET","scope":"strategy:ema","expected_revision":0,"command_id":"set-1","reason":"synthetic verification","metric":"daily_loss","value":"300"}
```

- `RISK_DISABLE` takes the metric. `RISK_RESUME` is a separate request after review, fresh valuation and reconciliation. Both require the policy revision, unique command ID and reason. Neither overrides STOP, authorization or account checks.
- `RISK_CLEAR_CONFLICT` uses account scope and the sequence in `observer.conflict_record`. It requires a current matching observation on a durable economic cut.
- `RISK_VERIFY_BASIS` is for operator reconciliation of missing day boundaries or delayed external transfers. Use the exact status `evidence_sequence`, a nonzero `evidence_sha256` of the reviewed external evidence, and the policy revision. For a missing boundary supply the returned day number and the verified opening equity adjusted for today's net flows in `day_open`. For an account transfer copy `asset`, cumulative `quantity`, `count` and `at_ns` from the current transfer cut into `transfers`, adding `value_delta` for the previously unvalued movements only. For a transfer also supply the externally verified total adjusted_units after issuing or retiring units at each transfer's actual NAV and the highest unit NAV as high_water. A current quote cannot supply that evidence. A settlement-asset value delta must match the ledger movement exactly. Retain source evidence separately. The operator attests the valuation. The program checks the cut and records the assertion, it cannot independently validate a document by digest. A separate resume is still required.
- Delegate only a strategy with `RISK_DELEGATE`. Use `delegation_revision` as `expected_revision`, plus command ID, reason, principal, task_id, grant_id, grant_generation, expires_at_ms, metric and decimal-string min/max. These must match the live operator grant and allocation. `RISK_REVOKE` ends selection rights under that delegation. It leaves existing protection intact.

## Agent and desktop

Issue a separately scoped native capability with `risk_select: true` and grant the independent MCP scope `risk_select` on that same capital grant. Neither capital management nor order permission implies threshold selection. A host with unrestricted operator credentials cannot provide principal isolation.

Call `risk_status` with grant_id, grant_generation and strategy_id. After checking the result, a permitted Agent can call `risk_select` with those fields plus the selected metric, value, command_id, reason, expected_revision and delegation_revision. Example payload for an explicitly authorized synthetic book follows.

```json
{"grant_id":"pool","grant_generation":3,"strategy_id":"ema","command_id":"choose-1","reason":"synthetic trial","expected_revision":0,"delegation_revision":9,"metric":"daily_loss","value":"250"}
```

The Agent may select within bounds and then only tighten. Account rules, clearance, disabling and resuming remain operator operations. Only the scoped book is returned to the Agent. Use authenticated status or STOP acknowledgments and the desktop's read-only trading records to distinguish the send gate, durable STOP, open or unknown orders, unpriced fills, assets still held and outstanding settlement. A stale or unreachable status is unknown. STOP does not cancel orders or liquidate inventory.
