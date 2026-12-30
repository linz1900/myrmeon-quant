# ADR 0070 · Check open Spot orders at both ends of history collection

Accepted on 27 December 2026 for the private controlled Spot readers. Extends [ADR 0069](0069-controlled-spot-terminal-facts.md).

## Problem

A writer can cancel an outstanding bid and place a different bid for the same amount. Both wallet samples can agree. An early open list and a historical index collected before the replacement may agree as well. Terminal digests alone cannot identify a change to a still open bid.

## Decision

Take a second signed, unfiltered open-order inventory immediately before the final wallet. On the [ordinary path](../../native/myrmeon-runtime/src/binance/watch/spot_history_scan.rs), read it after the independent recent windows. On the [counted path](../../native/myrmeon-runtime/src/binance/watch/independent_spot.rs), read it after the trade pages. Use the same isolated client, account, time budget and Grant. A counted page must have the expected UID, wallet timestamp, two null cursors and the allowed fields at both reads.

Require identical complete rows under each symbol and positive native order ID. Reject duplicates in either list, even when both contain the same duplicates. Ignore changes to list order. Fail before publishing either continuity file or replacing an acquisition. Attempting a refresh already revokes prior authority. Retain the independent watch and the first-write checks after acquisition.

## Scope and cost

This adds one synchronous GET per controlled acquisition. Retain the one-second deadline. The second sample acts as a veto and is not written into the historical event schema. Existing events and continuity records keep their original replay rules. The Service does not create an authorization from an ordinary scan. No new deployed endpoint, configuration switch or permission is introduced.

The bracket detects a visible difference. A change reversed between samples, a change after the second sample, matching omissions or an untrusted baseline still require independent evidence. See the [process evidence](../../../plans/2.5.0/evidence/phase3/resource-fence.md#open-order-replacement-during-collection).
