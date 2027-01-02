# ADR-0235 · Optional local position observations

Adopted in development. Extends [Parent discovery](0233-mcp-tool-audience.md).

## Decision

Extend `get_live_account` with optional boolean `include_positions`. Retain the Parent audience and existing native `live_read` authorization. Omission or false preserves the previous call. Never use a refresh, a venue request, an all-account query or a reconstruction from orders.

The existing registered Live lane is verified before and after disclosure preparation. Read only `credentials observations ACCOUNT`. Trust the native writer's identity comparison to the registered scope and require a matching credential revision, venue, product, latest matched attempt and observed segments. Withhold stale, partial, malformed, duplicate or oversized snapshots. Never return the wallet, identity material, credential data or native diagnostics.

## Consequences

These rows are historical evidence from a separate clock. No age threshold can make saved positions current. The nested completeness flag only covers the recorded observation. A 100-row ceiling bounds context and sensitive data without silently truncating a portfolio. Cash completeness retains its previous meaning. Older deployments omit the option.

See [operator guidance](../../mcp/README.md#historical-positions) and [verification](../../TESTING.md#historical-position-checks).
