# ADR 0166 · Preserve conflicting Worker input records

Accepted for private development on 29 December 2026. Extends [ADR 0136](0136-pending-refusal-durability.md) and [ADR 0141](0141-stopped-refusal-observation.md).

## Decision

[The Service](../../native/myrmeon-runtime/src/service.rs) must distinguish an interrupted append from an invalid complete record before repairing an input segment. A newline commits the line framing. It cannot prove that the batch was published. Require the writer's existing version 1 metadata for a nonempty series. Both stored cursors must agree with the last complete frame. Check each segment's initial cursor against its name and every frame's cursor against the outer record. Check sequence, digest, canonical encoding, frame count and bounded bytes. Repeat the integrity checks over retained frames even before the requested replay boundary.

A missing terminator is repairable only at the physical end after the last published input. A newly rotated empty or torn segment must begin exactly at the next cursor. A corrupt complete row, missing published frame or complete row beyond the metadata stops recovery and preserves the original for investigation. A fully evicted series can still use metadata alone at the exact checkpoint. A fresh empty directory starts at zero.

## Compatibility

The writer format and authority checks do not change. The new reader can refuse files previously accepted by inferring progress from raw segment bytes. Interrupted metadata publication requires investigation. Do not promote a cursor or regenerate a receipt from those bytes. This check does not establish independent custody or detect a coordinated rollback of every original. See [targeted validation](../../../plans/2.5.0/evidence/engine/worker-suffix-integrity.md).
