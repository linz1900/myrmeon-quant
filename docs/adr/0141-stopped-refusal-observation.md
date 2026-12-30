# ADR 0141 · Identify an outstanding local refusal after Service loss

[ADR 0155](0155-detached-paper-refusal.md) extends the controlled test after all lane processes exit. Ordinary Service behavior remains unchanged.

28 December 2026 · Accepted for private development. Extends [ADR 0139](0139-pending-receipt-identity.md).

## Context

A PAPER Service can persist a local rejection before its socket writer exits. The replacement can recover the Journal without finding a Core decision for this rejection. The original proposal digest and assigned frame digest were held together only by the old Service. A Worker checkpoint and a frame in the same local directory cannot independently prove that association or receipt delivery.

## Decision

On stopped startup retain the existing approval, pause, owner, manifest, epoch and accepted decision checks. If the pending key has no Core record, use a bounded [read-only observer](../../native/myrmeon-runtime/src/paper_resume/stopped_suffix.rs). Check the original verified input boundary, segment names, sequence, stored bytes and digest, flush metadata, exact next frame, local rejection type, decision key, economic revision and durable end. Allow the writer's optional checkpoint pressure marker only when true. Never open a mutable suffix store during observation.

Keep the two sources distinct. Label the proposal digest as a checkpoint claim and the frame digest as an observation. Report unknown delivery and withhold the delivered receipt cursor. Leave the request blocked even when the local records agree. If the suffix is incomplete, withhold the observed identity as well. Keep the existing Core-backed rejection path separate.

## Consequences

No new store, wire change, approval, repair, owner transfer or write command. Reads are bounded per qualifying strategy to 4 KiB of metadata, 16 segment files, 4 MiB of segment data and 512 frames per segment. Oversize or unsupported sources remain unverified. A verified distinct owner and independently retained evidence would be required to consume this receipt after Service loss. [Controlled results](../../../plans/2.5.0/evidence/engine/stopped-observation.md) cover intact, torn and already consumed cases.
