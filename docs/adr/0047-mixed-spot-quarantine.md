# ADR 0047 · Keep verified Spot orders separate from unassigned obligations

Accepted for controlled 2.5.0 development on 26 December 2026. Extends [ADR 0046](0046-spot-recovery-quarantine.md) for a nonempty set of already bound local orders. [ADR 0045](0045-spot-order-reserves.md) still defines the per-order reserve floor.

## Problem

The first controlled quarantine could persist a venue-only order when there were no local recovery targets. With an additional known order, an otherwise identical outside bid only blocked that boot. Charging the extra row to the nearest book by client ID, strategy, price or quantity would create false ownership. Treating a venue lock as another obligation would charge principal twice.

## Decision

Use the separate account observation `myrmeon-spot-unranged-inventory/2` only when a new controlled quarantine starts with both verified local and unassigned obligations. Keep the first schema for a first cut without local obligations. Pin the selected schema across later observations even when the last local order settles. Preserve the original meanings of prior observations and client ranges.

The [controlled collector](../../native/myrmeon-runtime/src/binance/watch/reverse.rs) must independently observe the account and its open orders. Each local point observation must already match the installed native key and cumulative execution. The [recovery driver](../../native/myrmeon-runtime/src/recovery.rs) checks the pre-recovery local ID set and validates the entire native batch before observation. A new acknowledgment, disputed sibling or changed sequence prevents recording against the earlier prefix.

[Core](../../native/myrmeon-core/src/spot_inventory.rs) additionally checks account, instrument, ledger basis, indexed native identity, original terms, current or original client ID, order state and booked fills. Support only standalone limit GTC rows with a verified debit basis for local matches. An outside row with a distinct key stays external even if it shares the alias. An earlier external key cannot become local from this scan. Reject an unbound, uncertain, missing or conflicting local row. Keep prior unresolved external obligations when a later scan omits them.

The local-coverage diagnostic can be true while account-wide evidence is incomplete. All issues still participate in the strict and narrow admission verdicts. Neither schema returns usable amounts or gives permission to write. The observation creates no strategy claim, cancel, fill, ledger transfer or automatic discharge.

## Trade-offs and evidence

A separate format preserves historical digests and costs another replay branch. A one-sided account scan cannot prove execution completeness. Restrict the writer to the controlled client-range fixture build. Unsupported local shapes remain blocked. See [the mixed observations](../../../plans/2.5.0/evidence/phase3/resource-fence.md#mixed-spot-quarantine) and [the tests](../../native/myrmeon-core/src/spot_inventory_tests.rs). Revisit after exact historical attribution, unbound and in-flight correction evidence, independent capital and fee checks and a controlled first-write receipt.
