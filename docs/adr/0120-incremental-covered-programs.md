# ADR 0120 · Visible program inputs and listing calendars

28 December 2026 · Private synthetic BACKTEST and PAPER. Extends [ADR 0119](0119-native-covered-program.md). The original finite experiment and account reader remain available.

## Decision

Keep the native rule evaluator and the shared delivery book. An execution calendar belongs to the listing. Its hours, halts, dates and depth validity can differ from those of a sibling drawing on the same cash. In [delivery version 2](../../native/myrmeon-core/src/delivery/contract.rs) every listing supplies its own calendar. Reject a simultaneous account calendar, an absent listing calendar or different contents under the same calendar ID and revision. Version 1 continues to require a single account calendar. Check clock and due times against the common coverage window. Only the affected listing must be open. A halt cannot lend its pre-halt book to a reopened market.

Use a separate [program version](../../native/myrmeon-core/src/delivery/matching/program.rs) for a declared warmup and up to two named rules. One rule per trading side. Evaluate on the updated state. Warmup observes books without accepting decisions. Clocks only advance the simulation. Simultaneous positive buy and sell intents decline both sides before step rounding and admission. Picking the first would make rule order choose the trade. Protect pending quantities through the existing distinction between exposure and free inventory.

A [stream](../../native/myrmeon-core/src/delivery/matching/stream.rs) commits to terms, programs, source generation and a bounded count. Each listing starts at sequence one. The count controls termination. Future books stay outside the owner. Bind each input to the previous cursor, rebuild the verified visible history on restart and flush a report for that prefix only. Pinning the complete future request at opening would prevent this use.

The [opt-in Journal](../../native/myrmeon-core/src/delivery/matching/journal/incremental.rs) keeps the header digest in `input` and adds `visible_input` to the local transition. Its report uses the visible request digest. Recompute every original envelope and economic effect under a retained header, archive digest and exact length before proposing one new synthetic step. The original finite projection keeps its previous fields and full-request pin. Inspection cannot renew a grant.

[ADR 0121](0121-isolated-program-worker.md) adds an optional separate process to the same local protocol and preserves its cursors.

## Consequences

Recovery replays a bounded history in memory. Cursors grow with visible inputs. Independent custody of the latest pin remains necessary to detect rollback. These controls have no external transport, real-time source, managed Worker lease or product migration. Use the old configurations and stored images with their readers for rollback. Revisit the limits and ownership protocol before authorizing any Service or longer stream.

[Measured scope](../../../plans/2.5.0/evidence/engine/program-stream.md) · [Procedure](../../TESTING.md#incremental-programs-and-listing-calendars)
