# ADR 0040 · Triggers for mixed spread inputs

Accepted for the private 2.5.0 implementation on 26 December 2026. Release validation remains open.

## Problem

A spread can consume a direct bid from A and a component output for the ask from B. The [compiled graph](../../native/myrmeon-core/src/component.rs) tracks both sources. An update from B alone can reach the spread without an A bid. The former [spread components](../../native/myrmeon-core/src/strategy/builtins.rs) reused their own last value in that case. The private value was absent after restore. Reusing it during continuous execution could also resurrect an invalidated value. Controlled comparisons reproduced both problems.

## Decision

For `spread@1` and `spread_ratio@1` with a direct source port, only a matching direct input triggers calculation. A new upstream observation updates its own component. It cannot replace a direct operand or renew its observation time. The graph retains the last visible result with its original provenance while both operands remain usable. A gap invalidates the result. An upstream update beyond the previous operands' positive freshness windows makes it unavailable. Zero freshness continues to require decision-batch membership.

The outer graph is the sole checkpoint authority for the result. A default trait method preserves ordinary trigger behavior for other components. All-upstream spreads keep using their existing declared dependencies. No checkpoint field is added. A later direct trigger resolves the current upstream value with the ordinary freshness and quality checks.

## Alternatives and consequences

Persisting another copy of the result requires synchronization with the graph's quality mask. Replaying the prior bid could manufacture a decision input. Recomputing on every B update would require a new definition of the direct port as a retained quote. The chosen rule preserves the direct trigger and avoids all three changes. It also means an upstream-only update emits no new spread row. Consumers must use the visible output and its provenance.

## Verification and reconsideration

The [strategy controls](../../../plans/2.5.0/evidence/phase7/strategy-state.md) compare emitted outputs, stored values and component decision state before and after restore. Revisit this decision if the input language gains an explicit retained-price port or a different trigger policy. A change to that policy requires a replay comparison with historical programs.
