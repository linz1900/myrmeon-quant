# ADR 0082 · Capture original Spot placement receipts before recovery

Accepted on 28 December 2026 for controlled development. Extends [ADR 0081](0081-quarantined-spot-archive-replay.md). [ADR 0083](0083-controlled-spot-capital-history.md) adds evidence for settlement after activation.

## Decision

Enable `recovery.controlled_spot_receipts` only for a fresh, explicitly configured LIVE_CONTROLLED private desk with both capital and client range fixture features. Require a verified synthetic Spot writer lease, UID 7819, the native Binance loopback transport and automatic recovery disabled. Keep this entry separate from the archive reader. Builds missing either feature reject the field.

Before first order admission, the [Service](../../native/myrmeon-runtime/src/service/spot_receipts.rs) captures the opening cash allocation in memory. A successful manual or strategy admission publishes it before Gateway handoff. The original Service retains the digest and checks the opening again on later handoffs and receipt capture. A failed publication or opening verification stops the Gateway. Already installed reports continue to the Journal.

The [native adapter](../../native/myrmeon-runtime/src/binance/mod.rs) requires a validated, fresh, standalone LIMIT GTC placement response. A query, a reused connection or a matching client ID cannot create this origin. The Service accepts evidence only after the Core binds the report to an installed order, its send attempt and the original personal request or strategy decision. Each record is written to a flushed staging file. Linking it into the fresh placement directory publishes a complete file without replacing a conflicting record. Require a local filesystem with hard link support. The controlled path adds synchronous I/O to the Service. Production latency and physical power-loss durability remain unqualified.

## Recovery boundary

The private operator credential belongs to its original recovery owner. The grant-free archive reader receives no privilege through that identity. The [replay probe](../../tools/check_desk_receipt_replay.py) checks this refusal, then uses a different synthetic profile and a separate GET-only test peer for the same native account. The observer starts with an empty Journal, a cash opening and the available original records. Book identity and holds remain separate. Missing evidence retains the exposure even if a second order has identical economics and a copied client ID.

The evidence files and their digests are local. A trusted parent retains a separate copy before the final placement. An adjacent digest alone cannot establish custody. The fixture does not authorize trading, establish real venue retention, cover arbitrary order types or prove settlement for contracts activated after the opening snapshot.
