# ADR 0109 · Fee confirmation after a managed PAPER pause

28 December 2026 · Accepted for a private controlled test · Extends [ADR 0108](0108-paused-native-partials.md).

[ADR 0110](0110-interleaved-paper.md) extends this experiment to a sibling order awaiting first delivery. The original five-event profile remains available.

## Problem

Two partial purchases on one order can share their timestamp, price, quantity and commission. Balances alone cannot establish which execution a subsequent account row confirms. Counting that row as another charge would also change cash, risk and realized performance on restart.

## Decision

Keep the existing [Core accounting rule](../../native/myrmeon-core/src/account_observations.rs). A native fill already charged the fee in this case. The later `TRADE_FEE` row supplies evidence for that execution. It cannot debit the account again. [ADR 0107](0107-reported-covered-fees.md) treats the separate case of a new fee or rebate after execution.

- Explicitly enroll the two-IOC, three-fill Python case with quote fees of ten basis points. Require both controlled features and the test owner for the new recovery proof. Keep the old enrollment and its zero-fee economics available.
- The [observer of the tape](../../tools/paper_pause_witness.py) issues two identical rows for t3 in each freshly pinned statement. Both rows identify the original order, owner and native trade. Requiring exactly two copies is a property of this experiment. The account API does not prescribe this count.
- In [the proof builder](../../native/myrmeon-runtime/src/recovery/paper_settlement_partial.rs), `myrmeon-paper-settlement/4` binds the unique confirmation event and the first account observation. The five economic events, the first replacement's two observations and the next account head have distinct positions. Keep the [Worker subscription](../../native/myrmeon-runtime/src/paper_observer.rs) on fills and terminals. No additional callback or decision follows from a confirmation.
- [Validate the statements](../../native/myrmeon-runtime/src/recovery/paper_settlement_fee.rs) against replayed orders, fees and both books. Compare the complete ordered output of reconciliation with a second execution from the prior state. Independently check the postings and balances from tape and PostgreSQL. The second Core execution alone shares the implementation and cannot establish independent accounting correctness.
- Refuse a conflicting duplicate, missing disclosure or switched native trade before exposing a resumable proof. Keep the existing STOP, approval, gateway and fresh-depth requirements. Do not infer a pause from a receipt or allow a wider production profile.

## Limits

The fee detail and the trades come from the same synthetic venue. This establishes local consistency. Independent external history needs separate evidence. The sibling's repeated report was already posted before PAUSE. Unseen executions after the pause, an initial late charge on this Worker, other fee assets, arbitrary schedules, built-in and Rust managed equivalence and product qualification remain outside this result. See [measurements](../../../plans/2.5.0/evidence/engine/confirmation.md) and [reproduction](../../TESTING.md#confirm-an-existing-fee-after-a-managed-pause).
