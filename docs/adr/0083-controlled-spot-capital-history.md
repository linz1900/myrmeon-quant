# ADR 0083 · Reconstruct the funding behind controlled Spot receipts

Accepted on 28 December 2026 for private controlled development. Extends [ADR 0082](0082-controlled-spot-placement-receipts.md).

## Why activation matters

The first manual bid fixes opening cash before either strategy starts. A later strategy ACK proves acceptance of a placement. It cannot prove which grant funded the order, or its book's original principal. Assigning the opening snapshot an owner learned from a later ACK would make the check circular.

## Decision

The opt-in [writer](../../native/myrmeon-runtime/src/service/spot_receipts.rs) retains each original capital event and its corresponding Journal receipt after acknowledgement. Each link commits to the preceding link. The opening records the last allocation head. For each placement the writer records the current head and approved economic revision at admission, before sending. The ACK can arrive later. A failed link publication stops the Gateway and invalidates further captures on that writer.

The caller must independently retain and authenticate the complete inputs and the expected archive digest. The [reader](../../native/myrmeon-runtime/src/recovery/spot_archive.rs) checks that every earlier set of origins is an unchanged prefix of the final one. The [Core](../../native/myrmeon-core/src/spot_capital_proof.rs) validates the linked commands, event identity, receipts, account and writer context. It reconstructs the effects of one initial grant, allocations and first continuous contract activations. It compares principal with the opening and binds the strategy proposal, decision key, single native GTC action and logical order to each retained strategy placement. An allocation without activation still has cash. An activation without an ACK cannot identify a native order.

The funding/2 bundle keeps the original opening intact. Its derived book bindings are used only to verify settlement. The durable observation contains the original bundle so replay repeats the checks. Preserve legacy funding/1 replay for records without the new admission or chain fields. No authorization, Worker, local order or send capability is reinstated.

## Limits

Only the controlled synthetic Spot profile and the initial cash-only allocation pattern are covered. Later transfers, replacements and revocations require separate treatment. The retained files and pins do not establish independent custody, physical power-loss durability or completeness of an external venue's history. Keep production recovery and automatic trading gated.

[Controlled procedure](../../TESTING.md#historical-spot-ownership-after-order-loss) · [Evidence](../../../plans/2.5.0/evidence/phase3/resource-fence.md#settlement-after-contract-activation)
