# ADR 0104 · Bind the original market history to the paused account refresh

28 December 2026 · Accepted for private managed PAPER development. Extends [ADR 0102](0102-paused-checkpoint-publication.md). [ADR 0103](0103-paused-step-commitment.md) still governs offline step recovery.

## Problem

A clean restore preserves the strategy engine image and can legitimately replace the account snapshot. The engine digest excludes market watermarks, recent occurrence IDs, saved books and quality facts. A producer can seal a different market history with the same engine bytes and cursor counts. Missing history discovered after candidate creation can consume a review pair without a usable replacement.

## Decision

The [file verifier](../../native/myrmeon-runtime/src/worker_checkpoint.rs) derives a private commitment from a clean, verified file. Include the complete occurrence checkpoint, source cuts, quality checkpoint, warmup samples and state schema. The components with potentially large histories enter as separate digests. Verify the old file against the final-stop proof before creating a candidate. Require the same commitment from the independently reread source at Worker installation. Neither an older file without complete coverage nor a new assertion by the candidate supplies the missing proof. Preserve ordinary decoding and sibling inspection.

Bind the commitment to the same asynchronous verification as the account, drained receipt, input and accepted-decision positions and raw strategy digest. Recheck the binding when the background result returns. A later market input may change market state. The initial commitment applies only while the strategy has no new input. The normal checkpoint schema, acknowledgment protocol and authorization model stay unchanged.

## Controlled enrollment

The [test Service](../../native/myrmeon-runtime/src/paper_observer.rs) can enroll a fixed [read-only observer](../../native/myrmeon-runtime/src/worker/managed_observer.rs) on the original installation. Seal the contract in the clean source. The contract identifies the strategy, manifest, program, original session, epoch and stream. The replacement needs the same contract, a verified pause and the digest of a bounded projection. A normal launch cannot adopt an enrolled file for a paused resume.

The owner filters the verified overlap before sending scalar order observations. The receiving Worker binds one ordered interval to the unchanged input and decision cursors and the refreshed account. It persists the result with the engine. The owner checks the committed result against its own expectation and stores the digest with the verified registry entry before acknowledgment. At first admission even a newer pending image must still carry that observation. These checks only veto release. The existing account, settlement, lease, sibling and approval checks remain necessary.

## Limits

Only the test owner initiates enrollment. The experiment has one already supported PAPER order shape and a surviving independent test parent. The observer records evidence without changing the trading strategy. It has no external side effects and accepts no supplied code. A registered external strategy still needs its own replay policy and continuity proof. See [measurements and limits](../../../plans/2.5.0/evidence/engine/managed.md).
