# ADR 0170 · Keep a checkpoint predecessor across publisher wakes

Accepted on 29 December 2026 for the optional private PAPER publisher. Extends [ADR 0004](0004-journal-as-economic-evidence.md).

A pointer can be correctly sealed yet older than the one already accepted by this process. A multi-page replay can also outlive the file used to choose which slot to replace.

Retain the digest of exact pointer bytes, including a distinct initial absence, from successful load across restore and the private publisher thread. Recheck after restore, before writing the alternate slot and before replacing the pointer. Recheck the selected predecessor by length and digest. Read the new slot back before committing the pointer. Only matching pointer readback advances the witness. Reject conflicting or regressed observed anchors. On worker errors abandon staging and clear unclaimed retirement proofs. A detected pointer substitution latches failure for this owner. Keep previous-slot recovery with the existing Journal proof.

Re-reading only the seal misses rollback. A new external generation service would change custody. The existing single-writer lock remains necessary. Private extra reads cost up to the image bound per slot, with no extra trading-thread file work. The witness cannot detect pre-start rollback, changes restored between reads or interference inside a filesystem operation. Revisit for multi-writer storage or independently retained monotonic history. See [the implementation](../../native/myrmeon-runtime/src/economic_checkpoint.rs) and [PostgreSQL cases](../../../plans/2.5.0/evidence/engine/pointer.md).
