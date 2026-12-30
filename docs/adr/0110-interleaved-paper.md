# ADR 0110 · Shared PAPER coverage across a stopped sibling

28 December 2026 · Accepted for private controlled tests · Extends [ADR 0109](0109-paused-fee-confirmation.md)

## Problem

A stopped strategy can still have a matched, acknowledged order whose first report has yet to reach the Service. Dropping its records from the domain proof would make missing events indistinguishable from legitimate filtering. Sending that strategy's payload to another Worker would violate ownership. The stopped file also predates the posting and cannot represent the current pooled balance.

## Decision

1. Enroll a distinct fixture before launch. Keep the two target orders in the existing batch and bind the third order under `sibling_order`. Require its own installation, original approval, responsible allocation, ACK and scoped STOP. The target still needs an actual pause and two current reviews. [Origin checks](../../native/myrmeon-runtime/src/paper_shared.rs) must refuse an unsupported extra order or a missing proof.
2. [Reconstruct the economic interval](../../native/myrmeon-runtime/src/recovery/paper_settlement_partial.rs) from the frozen state. In `myrmeon-paper-settlement/5` include the sibling order, fill and terminal as `sibling_execution`. Verify all seven postings in order, including the sibling pair between the first two owned partials. Retain the earlier fee and account checks. Duplicated reports need separate receipt evidence because the Journal records each posting only once.
3. [Close the overlap](../../native/myrmeon-runtime/src/paper_overlap.rs) against a frozen selection through the fifth posting, the buffered records and the complete durable interval. Preserve original sequence numbers. Verify all seven identities before projecting five owned observations. Under `myrmeon-paper-sibling/1` the [Worker](../../native/myrmeon-runtime/src/worker/managed_observer.rs) checks exactly two excluded headers. Each contains only sequence, event ID and type. Reject a gap, a repeated header, a different order or an extra field. Ordinary profiles still require their existing coverage.
4. Persist callback memory and the consumed boundary before admission. The stopped allocation keeps its historical file. Reconstruct its later economic position from the Journal. Use a [continuous control run](../../tools/check_paper_interleaved_reference.py) to compare decisions and postings with the restarted lane. A comparison file carries no authority.

[ADR 0111](0111-rust-paper-callback.md) applies the same interval to a separately pinned Rust process. It retains a distinct contract and continuous control for each language.

## Scope and alternatives

The fixed interval makes a reordered pair detectable and limits this proof to a controlled shape. It cannot establish completeness for arbitrary mixed histories. A general subscription index would need an authenticated coverage rule over every eligible event and owner. Reconsider the fixed shape when extending the contract to other Workers or fee events. Preserve earlier proofs, delivery and loss baselines, and default trading restrictions. See the [test steps](../../TESTING.md#compare-interleaved-paper-delivery) and [evidence](../../../plans/2.5.0/evidence/engine/interleaved.md).
