# ADR 0063 · Reacquire permission for an independent Spot sale after restart

Accepted on 27 December 2026 only in the Runtime library test executable with both controlled fixture features. Retain [ADR 0059](0059-controlled-spot-history-at-restart.md). A matching persisted inventory proves continuity for specific identities only.

## Problem

The prior owner may have sent both BTC bids. The signed peer shows two open bids with ambiguous ownership. A strict comparison blocks the account even though the independent ETH holding is fully funded. The replayed decisions name an old authorization generation. Updating those decisions, treating a read as approval or reopening all strategies would break recovery guarantees.

## Controlled boundary

1. Recover a complete old Journal prefix under the exclusive new writer. Keep the original generations and identities of every prior order, attempt and receipt. Bind the previous epoch and head, new epoch and generation, and current approval to one recovery proof. Withhold permission if replay cannot establish the old head.
2. Retain the account restriction, the two local UNKNOWN holds, the independent native bid locks and worst-case fees. Prove the synthetic opening, complete history through the current bracket and absence of another writer. Match both the operational configuration and stable account revision. Failure of a page, time boundary, key, resource or generation comparison closes the path.
3. Obtain separate current consent for C, a verified Worker session, a fresh market cut and a bounded order deadline. Permit only an exact standalone ETH sale from C's existing lot. Neither ordinary routing nor an old command may obtain this right. An operator STOP always wins. Startup can transition only under explicit scoped authority with the account restriction intact.
4. Recheck the same evidence after reservation, require Journal acknowledgement and validate the current lease, revision, independent risk and deadlines at the first write. Spend the authorization once. Never reconstruct it on replay. Prove peer receipt and zero bytes after intervening loss of evidence, withdrawal or STOP.

## Qualification

Use synthetic peers on loopback only. [Resource evidence](../../../plans/2.5.0/evidence/phase3/resource-fence.md) distinguishes same-process receipt, read-only recovery and subsequent controlled tests. A pure Core acceptance cannot qualify the Service, Worker or Gateway. Require separate designs for history retention outside the fixture, multiple writers, shared margin, ranged orders or LIVE.
