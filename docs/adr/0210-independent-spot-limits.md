# ADR 0210 · Account for concurrent Spot limits during a placement dispute

Accepted on 30 December 2026 UTC. Extends the placement decision in [0209](0209-native-history-and-reviewed-continuation.md). The native client range and PAPER decisions remain unchanged.

## Problem

An ambiguous placement can have an economic effect even if its owner cannot be proved. A different instrument alone does not establish funding independence. Requiring two symbols also excludes an account intentionally configured for one pair. An order can be acknowledged, partially executed, cancelled or still in transit while another strategy is making a decision.

## Decision

- Use the original verified native opening with exact symbol coverage. A single symbol is sufficient only when the complete configured universe consists of that symbol. Bind both the price-band reference and the position mark. Preserve the historical Journal field and old proof readers. Only the native order proof version 7 can authorize this extension. A counted scan, an old record or replay cannot become a new permit.
- Accept one standalone fixed-price Spot LIMIT with GTC or IOC per qualifying decision. Reproduce the approved strategy terms and reject any possible account-side cross at the actual limit, including equality. Keep anonymous sales with no proved source blocked. Keep unavailable evidence, uncertain fees and child obligations closed.
- Reconstruct delivered lots, transfers, fees, unfilled debits and locks from the current Journal and native history. Match acknowledged orders by exact identity and remaining quantity. Count ambiguous local bids in full and charge additional anonymous bids against spare unallocated resources. A wallet lock covers at most the same asset obligation. Never finance an order with an expected receipt. Check all simultaneous buys and remaining orders against the applicable book, task and account limits.
- Keep the existing owner and durable admission sequence. Count the installed reservation once on recheck. Invalidate a pending order on conflicting sibling intent, stale market or account evidence, execution changes, STOP or lost authority. Retain the Gateway's one-use expiry check through the first byte. A proved no-send can retire that attempt. A possible write retains its obligation.

## Consequences

This favors false refusals when the records cannot rule out additional liability. Similar amounts or tags never settle ownership. No account-wide lock or new operator approval is introduced. Acknowledgement alone is insufficient to release a hold. A replacement that cannot establish the original client inventory must remain blocked even after C has settled.

See the [portfolio check](../../native/myrmeon-core/src/independent_portfolio/bounded.rs), [Service owner](../../native/myrmeon-runtime/src/service/independent_spot.rs), [operator guide](../controlled-execution.md#funding-during-disputed-placements) and [targeted checks](../../TESTING.md).
