# ADR 0201 · Price local volume and project historical portfolio returns

Accepted for local research on 29 December 2026 UTC. Extends [covered delivery](0093-local-covered-delivery.md), [execution fees](0106-covered-multi-level-ioc.md) and [reported fees](0107-reported-covered-fees.md).

## Decision

- Select a tier at order admission using [prior executed quote principal](../../native/myrmeon-core/src/delivery/matching.rs) from the same covered wallet and listing since the explicit synthetic opening. All strategies on that listing contribute. Count pending delivery once. Preserve the original rate through queueing and partial execution. Unfilled size, later delivery, corrections and fees do not create turnover. Replay the original events to recover the volume. The old single-tier input and report retain their shape.
- Keep [portfolio projection](../../mcp/myrmeon_mcp_portfolio.py) a read-only experiment result. An account total alone cannot distinguish income from an external contribution. Align both endpoints across accounts, price cash flows using visible historical rates, and remove both sides of exact internal transfers within each group. Retain a flow across the boundary of a subgroup. Deduct external net contributions from the change in value. Report fees separately because the posted closing balances already include them.
- Use Modified Dietz for a period with dated contributions and withdrawals. Divide gain by opening value plus the sum of each net flow weighted by the fraction of time remaining. A nonpositive denominator yields no percentage. Keep fixed-point native balances, coverage, rates and missing inputs visible in [experiment details](../../desktop/src/pages/research/PortfolioReturns.tsx).

## Consequences

An imported rolling-volume default or an average of account percentages could give a plausible but incorrect result. Reject unsupported volume bases and withhold incomplete returns. A digest establishes which report was supplied. It cannot establish completeness of an external ledger. No account permissions or live fee schedules change. Reconsider with an authoritative external history and a separate model for different tier periods. See [listing terms](../../LOCAL-CASH.md), [portfolio instructions](../portfolio-returns.md) and [verification](../../VALIDATION-2.5.0.md).
