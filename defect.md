# Defects and open work

**English** · [简体中文](defect_CN.md)

Started with the 2.3.1 candidate. Fixed entries describe verified source behavior. See the [release notes](RELEASE-NOTES.md) for availability and the [development log](DEVLOG.md) for history.

## UI-01 · Desktop Funding and Risk workflow

**Open · Missing in the 2.3.1 candidate** · 2026-12-20

The strategy center lacks the planned Funding and Risk page for a live account. Existing manual order, cancellation, account observation and backtest cancellation changes cover only part of the desktop plan. The G01 service tests exercised no desktop funding controls.

Acceptance requires an account overview, first allocation, top-up, split, return, profit policy and settlement, protection, contract review and recovery of receipts after reconnect. Keep simulation-only actions separate. Show unavailable actions and reasons without granting new authority. Verify both success and rejection for F01–F12, then complete U01–U08, including duplicate confirmation, restart and disconnected operation.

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
