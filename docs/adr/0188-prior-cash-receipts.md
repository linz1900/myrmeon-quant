# ADR 0188 · Check earlier local receipts before reporting a missing final ACK

Accepted 29 December 2026. Extends [ADR 0174](0174-lost-simulator-receipt.md) for offline local cash inspection.

A final handoff can lack the original simulator acceptance and the corresponding Journal ACK. In that case the original binding covers the ordered commitment values. It does not prove that the supplied reports still match those commitments. The earlier reader checked the final approved order and retained the freeze but could overlook a changed earlier response or a different scope in both copies of the last observation.

[The reader](../../native/myrmeon-runtime/src/local_depth/simulation/committed/inspect.rs) now replays the bound prefix in order up to each earlier ACK. Match its order and recorded acceptance, then check the whole response and independent observation against the original placement commitment using the pre-ACK economic state. Reject missing, extra or contradictory earlier placements. Check venue, listing, account, timeline and client on every unresolved observation. Do not recreate a missing acceptance or assign an owner from these fields.

This change applies to the existing read-only review. An unresolved handoff still requires a freeze. An intact capture still goes through strict audit. There is no new approval, storage format, submission or change to the live write path.
