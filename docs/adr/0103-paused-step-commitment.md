# ADR 0103 · Retain a paused Worker candidate before authorizing its write

28 December 2026 · Accepted for controlled offline qualification. Extends [ADR 0052](0052-paused-worker-commit.md). [ADR 0102](0102-paused-checkpoint-publication.md) governs the separate managed PAPER snapshot.

## Problem

A stopped Worker can publish a checkpoint and lose its reply. The next reader may see an internally consistent file for the same request. Comparing the request alone cannot tell whether someone replaced the state and recomputed its internal seal. Another problem is an economic event outside the strategy's subscription. It must move the verified history boundary without inventing a callback or moving the input or accepted-decision counters.

## Decision

After the full risk-domain history has passed replay, the [controlled reader](../../native/myrmeon-runtime/src/service/rv5_paused_fills/steps.rs) revisits each row in a repeatable-read transaction. Preserve the complete before and after anchors even when there is no observation. Require the original final Journal pin, stage partitions, owner and observation projections. Repeat the read after the comparisons and before retiring the stopped owner.

Opt in with `publication = myrmeon-paused-step/1` on the [isolated Worker request](../../native/myrmeon-runtime/src/worker/paused.rs). Start with the verified pause. An application advances exactly one position. Freeze the new state and boundary in one image. [Announce its digest](../../native/myrmeon-runtime/src/worker/paused_publication.rs), the header digest, generation and complete end anchor over the private reply pipe while holding the transaction lock. Wait for the owner's confirmation of that announcement. Confirming permits the candidate write only.

The [test owner](../../../plans/2.5.0/harness/rv5_steps.py) creates and syncs an exclusive preparation record outside the Worker directory. It pins that record in its own process, checks the original predecessor and echoes the announcement digest. The Worker checks the request, configuration, batch and prior image again before using the existing atomic commit and readback. The owner compares the receipt to the stored commitment, checks the actual engine state and retains the acknowledgement. It issues no new step while an earlier one is unresolved.

When the reply is lost, use `--read-step` with the file digest recovered from the original preparation. A missing or different state fails closed. A successful read returns the same checkpoint with zero callbacks. An ordinary replay of the stepped header cannot stand in for this check. The terminal comparison requires the last acknowledged file, header, exact batch and independently verified account at the full end anchor. Its decision cannot be used for another transition.

## Scope

One trusted owner remains alive. The private directory and the in-memory pins share a test host. Whole-host loss, power failure, owner replacement and rollback of both sources remain unproved. An interruption before publication can repeat computation. Only deterministic fixture callbacks with replay-safe effects are eligible. The ordinary shared PAPER authorization still excludes external callback strategies. No new privilege, installed format, public command or market route follows from [this experiment](../../../plans/2.5.0/evidence/engine/callback.md).
