# ADR 0052 · Commit paused observations with Worker state

Accepted on 27 December 2026 for offline qualification. The [callback isolation policy](../python-worker-isolation.md) still applies.

## Problem

A missing callback can leave private strategy state behind the ledger. Advancing an economic cursor from a socket reply can lose a callback. Saving the two separately can repeat it after a crash. A strategy label alone cannot distinguish an earlier contract from its replacement.

## Decision

The [Service reader](../../native/myrmeon-runtime/src/service/rv5_paused_fills.rs) verifies a pinned Journal chain from genesis, including skipped rows, before selecting observations by original order and full contract identity. The test owner receives a digest for each concurrent batch through the process pipe and checks it before constructing the corresponding request. A combined digest over all five in-memory batches also binds the later reference and interruption runs.

The [offline Worker](../../native/myrmeon-runtime/src/worker/paused.rs) accepts only controlled Paper component plans in an isolated directory. It checks the owner-pinned header, previous verified file, configuration, source stream and generation, and [observation projection](../../native/myrmeon-runtime/src/worker/paused_batch.rs). The observer receives scalar economic events in ascending absolute sequence. Neither market inputs nor placement proposals are processed.

Write the state and the full consumed boundary in one managed checkpoint. Keep accepted decisions and numbered inputs separate. Verify the committed file before returning success. Retain the verified digest outside the Worker file. Exact retries return the stored result without repeating callbacks. Empty suffixes can move the verified boundary while leaving strategy state unchanged.

## Limits

A crash after an invocation and before commit may repeat that invocation. Only deterministic, replay-safe fixture callbacks qualify. Arbitrary outside effects cannot be rolled back. The offline owner cannot defend against rollback of both its own evidence and the file. No grant or lease is issued by a checkpoint. Recovery remains blocked for ordinary users until the live owner can prove the pause image, catch up concurrent arrivals, check current authority and compare the next decision through full Service restarts.

See [controlled Worker evidence](../../../plans/2.5.0/evidence/phase5/worker-checkpoint.md#external-worker-interruptions) and the [process harness](../../../plans/2.5.0/harness/rv5_worker.py).
