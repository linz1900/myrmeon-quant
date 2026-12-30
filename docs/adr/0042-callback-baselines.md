# ADR 0042 · Economic snapshots belong to committed callbacks

Accepted for private 2.5.0 development on 26 December 2026. Release validation remains open.

## Decision

The [SDK helper](../../tools/research/myrmeon_strategy.py) binds current facts, previous values and an adjacent block of unconditional assignments. A missing operand previously skipped invocation while those assignments still ran. The callback could lose both the initial snapshot and a later change.

[Core](../../native/myrmeon-core/src/strategy/custom.rs) distinguishes an unavailable input from a returned map, including a map of nulls. A driver error propagates. The [plan engine](../../native/myrmeon-core/src/strategy/plan_engine.rs) commits the helper's assignments with a successful decision after the action count check. An idle callback acknowledges the same facts as a callback whose output leads to an action. A missing trigger cannot erase a delivered snapshot. A skipped invocation leaves ordinary assignments subject to their existing rules. The separate event subscription has its own recovery requirements.

## Compatibility and limits

Recognize the Python and external Rust helper by its existing ordered rule IDs, targets, operands and paired inputs, including the optional funding pair. The engine computes the boundary once when constructing the program. This preserves the serialized program and state formats. A name prefix alone cannot identify these assignments. A hand-written exact copy has the same semantics. A changed helper layout needs a fresh compatibility decision and new controls.

The untouched block contains all zeroes. A delivered block has a unit initialization flag and every field present. Restore rejects partial, null or inconsistent helper state with `CALLBACK_BASELINE_INCOMPLETE`. Replay from a verified snapshot or source history. Nulls in unrelated registers retain their original semantics.

Old snapshots may have consumed missed changes already. The engine has no evidence to reconstruct those calls. The decision concerns committed strategy state. It makes no guarantee about effects in an external process. [S03 evidence](../../../plans/2.5.0/evidence/phase7/callbacks-and-refits.md) records the recovery boundary.
