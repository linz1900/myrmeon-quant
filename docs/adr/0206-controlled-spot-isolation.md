# ADR 0206 · Verify independent Spot inventory at admission and first write

Accepted on 30 December 2026 UTC for the synthetic Binance Spot loopback adapter. See [B3 and RC4](../../../plans/2.5.0/evidence/engine/11-isolation.md).

## Decision

Two identical open bids cannot be assigned to local attempts by price or tag. Preserve each unknown local reservation including its worst fee. Treat each native bid as potentially additional when checking shared capacity. Neither observation nor an independent sale changes ownership. Missing original records remain a hold.

The [Service owner](../../native/myrmeon-runtime/src/service/independent_spot.rs) can request a bounded, signed inventory read off its event loop for a separately funded third contract. Bind the opening and closing wallet, open sets, per-symbol counted trades and commission policy to the writer's confirmed UID and credential revision. Require current account protection as well as complete evidence of the third book's previously bought inventory. Keep the ordinary rule, deadline, price, loss, authorization and lease checks. The [Core](../../native/myrmeon-core/src/independent_spot.rs) records the proof with the decision and holds the lot before release. Its single-use permission cannot be recovered by replay.

Wait for durable coverage. A superseded head, lost Journal session, failed verification or execution-book gap retires the associated evidence. The [Gateway](../../native/myrmeon-runtime/src/gateway.rs) checks the permit, Worker session, STOP, risk and expiry again under its existing first-write lock. The network read never runs in that lock. The counted sample must remain under one second old. No second venue read occurs inside the socket write.

## Consequences

Keeping every book frozen wastes provably independent resources. Exempting all reductions could spend shared inventory. This exception is limited to one bounded Spot sale with two ambiguous bids and one funded purchase. Revisit broader books, transfers, unsettled fees or real venues only with independent coverage and first-write evidence. This grants no LIVE permission.
