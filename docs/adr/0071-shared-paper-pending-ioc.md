# ADR 0071 · Shared PAPER pause with one acknowledged IOC

Accepted for private development on 27 December 2026. Extends [ADR 0068](0068-shared-paper-restart.md) with an independent version 3 request pair.

[ADR 0074](0074-shared-paper-pair.md) adds a separate version 4 path for a single decision containing two acknowledged orders. Version 3 retains the original one-order boundary.

## Problem

The local simulator can commit a fill while its report is still in transit. A scoped STOP remains safe but carries no intent to resume. The version 2 pause requires a settled account. Its unchanged-ledger check cannot describe a Worker that stopped with a real reservation and acquired a position before its next input.

## Decision

Limit the new protocol to one deterministic managed snapshot Worker on the original loopback Spot PAPER owner, with durable completed sibling STOPs. Keep the version 1 and 2 eligibility rules. No LIVE, private desk, active sibling, external program, callback subscription, second pause or new authority source is admitted.

1. The [pause](../../native/myrmeon-runtime/src/paper_pause.rs) and [shared controls](../../native/myrmeon-runtime/src/paper_shared.rs) require one open acknowledged BUY IOC, a matching original accepted action and receipt after installation, a positive reservation, a handed-off writer and a native order identity. Seal the pending order, pre-fill ledger, Journal event, financial revision, input and accepted cursors, final file and sibling evidence. If the order changes before the seal, leave the revocation in force. Only the identical original prefix may report the pending pause.
2. Keep the Service accounting for fills. At the second replacement, [recovery](../../native/myrmeon-runtime/src/recovery.rs) uses the [settlement proof](../../native/myrmeon-runtime/src/recovery/paper_settlement.rs) only with full history, an external account witness and a local venue tape. Replay a separate in-memory image to the exact pre-fill event and compare the pending order and ledger to the seal. Accept one full target fill and terminal either at the end of epoch 1 or recovered with matching tape evidence at the start of epoch 2. Require a complete, difference-free epoch 2 account observation. Match the settled ledger to the current one. The normal atomic replay, third-owner account reconciliation and complete terminal checks still apply. The shadow image never posts to the Journal.
3. Require version 3 [resume](../../native/myrmeon-runtime/src/paper_resume.rs) and bind both fresh approvals to the same settlement digest in addition to the original installation, account witness, writer, seal and generation. The new Worker receives the reconciled snapshot through the verified checkpoint handshake. Keep deterministic model state and the original cursors. No historical trigger, replay of orders or artificial event callback is required for this strategy type.
4. Pin the first dispatched frame. For all three protocols require the original Reader, the exact new book and the actual account sent with the new generation. Both proposal revisions must match the verified economic revision. A typed frame arriving first cannot be replaced by a later book. A later typed trigger can carry the same book. Compare the whole Service-issued order-validity ticket to the one sent with the first book and require its non-typed schedule and consistent trigger digest, even on a decision with no orders. Recheck the existing Gateway, STOP, lease, approval and sibling fences.

## Alternatives and limits

Matching balances alone can conceal a different owner. An epoch-end digest alone cannot prove a pause followed by same-epoch delivery. The additional shadow replay costs a second replay of the eligible prefix. It is restricted to the two-epoch suffix shape and never substitutes for the normal replay. Revisit for many pending orders, partial executions, delayed charges, typed triggers, archived orders and event-driven workers. External callbacks require an independent consumption cursor, verified batch and safe handoff.

## Verification

The controlled reader now compares the exact tape observation to the replayed trade, including occurrence and observation clocks. It rechecks the historical statement on the settled shadow image, including scope, coverage of sibling fills and zero remaining locks. [SimVenue history](../../native/myrmeon-runtime/src/venue/history.rs) rejects new executions after a known terminal even when the extra trade has no later market anchor.

Use [the process probe](../../tools/check_shared_paper_settled.py), the original [version 2 refusal](../../tools/check_shared_paper_inflight.py) and the [shared restart tests](../../TESTING.md#shared-paper-and-simultaneous-orders). Check original and replacement delivery, missing and changed proof, attempted downgrade and a changed first account. See [the validation record](../../../plans/2.5.0/evidence/phase5/worker-checkpoint.md#shared-pause-before-fill-delivery) for the tested subset.
