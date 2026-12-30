# ADR 0219 · Waiting for evidence on an unresolved order

Accepted as a refinement of [ADR 0218](0218-order-review.md).

An account scan and an order monitor have separate schedules. A scan budget alone cannot stop an idle order monitor. A prior acknowledgment does not establish that today's venue index can still supply the order.

For the scoped Polymarket recovery path, carry a missing direct lookup and complete empty filtered lookup into the monitor for the same bound order. After a second miss, a restored monitor without current acknowledgment, matching trade, partial execution, pending receipt or new signal can wait without a deadline. Preserve its scheduler slot, reserve, identity, wake handle and shutdown transfer. A private signal can wake it. Active orders, in-progress pages, current account observations and known settlements retain their own checks.

Without another signal, resolution can be delayed until service recovery. A miss is never a terminal event. No money is released by parking the monitor. See [the isolated validation](../../VALIDATION-2.5.0.md).
