# ADR 0001 — Keep eight decimal places and check compatibility per instrument

**English** · [简体中文](0001-fixed-point-precision_CN.md)

**Status** — Retrospective. The core uses eight decimal places. Per-instrument validation remains open under [PREC-01](../../defect.md).

## Context and decision

The 2026-12-07 review found eight decimal places sufficient for the Binance and Polymarket instruments evaluated. The finding applies only to those instruments.

The [fixed-point implementation](../../native/myrmeon-core/src/fixed.rs) stores prices, quantities and cash as `i64`, `u64` and `i128` respectively, each scaled by 10⁸. Multiplying price by quantity gives an exact intermediate product with 16 decimal places. Ledger rules determine whether to round up or down to eight places. The smallest positive order price remains 0.00000001. The maximum quantity per order is 184467440737.09551615.

## Trade-offs and limits

Increasing the scale would narrow the range at each integer width. Silent truncation would change order terms. Keeping the current representation leaves some instruments unsupported.

Under PREC-01, adapters must check tick size, quantity step, price range and maximum order quantity at onboarding and whenever rules change. Use exact decimal arithmetic to distinguish trailing zeros from significant digits. The core parser rejects any input with more than eight fractional digits.

If rules are missing or a value exceeds the range or precision, block new orders for that instrument and report the field, original value and supported range. Keep cancellations, execution reports and reconciliation available.

## Verification and review

In the [core tests](../../native/myrmeon-core/src/fixed.rs), `notional_rounding_is_exact` checks both rounding directions for the smallest positive price and quantity. `qty_text_is_non_negative_and_bounded` checks the maximum quantity and one increment above it. Pending adapter tests must cover 10⁻⁸, 10⁻⁹, 10⁻¹⁰, 10⁻¹², quantity limits, precision changes in both directions and isolation between instruments.

Revisit integer widths, scale and historical ledger replay if a required instrument exceeds either limit.
