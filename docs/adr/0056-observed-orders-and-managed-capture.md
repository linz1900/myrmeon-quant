# ADR 0056 · Preserve known order identities and verify managed Worker capture

Accepted for controlled development on 27 December 2026. Extends [ADR 0054](0054-history-consistency-and-pause-origin.md) and [ADR 0055](0055-late-fee-evidence.md).

## Known exchange orders

Two independently requested snapshots can each balance while one anonymous bid silently replaces another. Matching a multiset of terms is necessary when the owning strategy is unknown. It is insufficient once a native order identity has been observed.

Keep [known open orders](../../native/myrmeon-runtime/src/service/known_orders.rs) with the controlled capital owner across both kinds of acquisition. Revoke the sale permission before starting any read. Validate the next observation against the prior account, credential revision, time and instrument-scoped order IDs. Compare price, original quantity, side and any known creation time. Updates and executed quantity cannot regress. A counted read omitting creation time preserves a previously known value. An absent open order needs its matching reconciled terminal record. An incomplete or contradictory replacement cannot clear the earlier set.

Use these facts only to deny an inconsistent observation. They confer no ownership or authority. A complete ordinary scan still cannot enable trading. The owner holds a bounded set in memory, without writing another order registry or changing Core replay. This cannot establish an account opening, prove unseen activity, preserve the set after owner destruction or cover concurrent writers. Revisit persistence alongside durable external obligations before extending this exception beyond the controlled owner.

## Managed Worker images

A reconstructed pre-pause image alone cannot establish compatibility with a running managed Worker. Start the ordinary PAPER executable on a synthetic loopback session. Supply the authenticated fixture's accepted receipts, subscribed observations and first market book. Only an explicit no-order proposal is eligible at this stage. Require a clean final boundary, verify the actual committed file and wait for a normal exit. The [test-only comparison](../../native/myrmeon-runtime/src/worker/paused_capture.rs) binds the captured engine to the independently reconstructed state at the same cut. Keep the normal checkpoint with its account, source cursors and quality state intact.

After Service restarts a new managed process opens the original file under a new session. The controlled peer requires equivalent restoration and supplies the eligible economic suffix while replay is active. Check both the catch-up reply and its committed checkpoint against the reference before the next market input. Match the actual proposal against the independently evaluated draft, explicitly reject it at the peer, and compare the final engine bytes and unchanged accepted cursor.

The alternative of inferring recovery from a successful process start would miss lost callback state or stale account input. The [controlled peer](../../native/myrmeon-runtime/src/service/rv5_paused_fills/capture_peer.rs) negotiates synthetic recovery flags. It is separate from the Trading Service and never forwards a proposal to a venue. Qualification of the real owner requires authority, original receipt and input coverage, verified acceptance and interruption tests. No ordinary activation path or persisted schema changes here.

[Verification](../../VALIDATION-2.5.0.md#order-continuity-and-managed-worker-recovery)
