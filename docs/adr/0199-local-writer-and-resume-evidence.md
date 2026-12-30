# ADR 0199 · Local writer evidence and single-installation review

Accepted for private development on 29 December 2026 UTC. Applies alongside [session evidence](0022-session-evidence.md) and [offline forward recovery](0009-ledger-forward-recovery.md). No production activation.

## Problem

A stopped service can still owe a fill or correction. A crash can lose the last locally allocated identifier. A visible account total or a new emergency STOP cannot prove the origin or extinction of those obligations. A paused strategy may also refer to an older installation with the same name.

## Decision

- Preserve immediate STOP. In PAPER and LIVE_CONTROLLED wait for the producers, admitted inputs and durable prefix, then require the sealed Journal boundary. An emergency escalation preserves the original maintenance obligations. Reconcile those orders individually. Require the handoff to bind the original writer and opening even when balances appear unchanged.
- In an explicitly configured closed local PAPER Spot simulator, reserve one decimal range per verified writer through the existing Journal. Check an empty matching simulator history at initial admission. Confirm the exact durable record and persist the new upper bound before use. Reuse the existing writer lease. Allocate in memory, retire the unused tail and refuse at exhaustion. Do not infer an unused range from a bare cursor or grant a new writer after a missing close. Keep the separate witness-based PAPER restart path compatible.
- Maintain the hold on both books until a pending transfer has its exact acknowledgement. A dispute between two recorded payments needs independent proof of the original payment. An amount without ownership cannot assign a claim.
- Review a paused installation without opening the writable suffix store. Bind its manifest, generation, command, epoch and original proof. Submit through the existing state machine. Require the original deadline and separate Worker and Gateway consent where the shared path already requires it. Display accepted commands as pending until native state advances.
- Keep an interrupted archive immutable. A new offline copy may repair a strictly longer verified history. Bind both captures and the exact original events. Keep program selection and state migration separate.

## Alternatives and limits

Per-order durable allocation would put a write on the critical path. Treating a final balance as a receipt could release an unresolved liability. Applying the closed simulator rule to every historical account would reject the independent witness workflow. None of those alternatives is adopted.

Allocation is conditional on one claimed stream. No global allocator, automatic renewal, cross-stream takeover or native venue tag migration is claimed. Unverified, interrupted or incompatible histories can require offline review. Keep both archives and preserve the stop. Real signing, venue access and installation remain outside this decision.

## Verification and reconsideration

See [Service registration](../../native/myrmeon-runtime/src/service/client_session.rs), [Core shutdown](../../native/myrmeon-core/src/shutdown.rs), [PAPER review](../../native/myrmeon-runtime/src/paper_review.rs), [closed copies](../../native/myrmeon-core/src/migration/closed.rs) and [validation](../../VALIDATION-2.5.0.md). Revisit automatic renewal or a shared namespace only with independent ownership and recovery evidence for those paths.
