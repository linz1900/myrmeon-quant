# ADR 0069 · Preserve terminal Spot order and trade facts across restarts

[ADR 0070](0070-controlled-spot-open-bracket.md) extends the scan with a closing open-order comparison.

Accepted for private development on 27 December 2026. Extends [ADR 0058](0058-controlled-spot-order-continuity.md) and [ADR 0059](0059-controlled-spot-history-at-restart.md) for the controlled history reader.

## Problem

A short forward page can omit an order. An independent recent query can expose the missing suffix. Both views can also agree on a changed order or trade under an already observed ID. A wallet comparison cannot reveal a change to a timestamp or a fee offset elsewhere.

## Decision

After the forward scan, request the latest 1,000 rows for both indexes of each symbol without a cursor. Compare against the corresponding suffix across all pages inside the same account bracket. Require consistent aliases, direction and standalone executions. Preserve the existing scan limits.

For every reconciled terminal, bind its native symbol and order ID to separate digests for the complete canonical order object and the list of matching trade objects in verified ascending trade ID order. Page boundaries are excluded. Field additions and changes to numeric strings can therefore cause conservative refusals. A later ordinary scan must contain the same facts. A counted inventory lacks the historical order index. Before accepting the acquisition, group its trades by symbol and order ID and compare every previously recorded terminal trade digest, including empty lists. Maintain the original order digest. A counted view alone cannot create terminal order evidence. Reject changes before replacing either continuity file. An observation can only veto admission.

## Compatibility

The [bounded record](../../native/myrmeon-runtime/src/service/known_orders_store.rs) now writes `myrmeon-controlled-open-orders/2`. The earlier private experiment that recorded a single combined digest has no compatible split history. Preserve that file and keep the lane stopped. A canonical version 1 record with an empty terminal set retains its open observations and migrates on the next successful publication. A nonempty legacy terminal set lacks the original facts. Keep both files and remain stopped pending independent investigation. No automatic rebaseline or downgrade is supported. The 1 MiB ceiling remains, so fewer terminal identities may fit.

## Limits

The two API views share a source. Neither proves a trustworthy opening, full retention, absence of concurrent writers or facts omitted before the first observation. A coordinated rollback of both files after process loss remains outside the guarantee. The ordinary scan never grants a send. See the [history evidence](../../../plans/2.5.0/evidence/phase3/resource-fence.md#cross-checking-recent-spot-history) and [procedure](../../TESTING.md#controlled-spot-order-continuity).
