# ADR 0129 · Local market capabilities

28 December 2026 · Accepted for private research, Replay and Paper

## Problem

A symbol can identify several listings. Even a correct symbol and venue cannot establish that an observation is current, a strategy can run against the data or its fees and delivery dates are knowable. A private limit can invalidate a selection without changing any public label.

## Decision

One [native catalog reader](../../native/myrmeon-runtime/src/local_depth/simulation/catalog.rs) validates all entries, reconciles cash listing history and refuses conflicting versions of a shared calendar. Each ID identifies a single venue and listing. A reference may stand alone. A simulation profile must match that reference and explicitly identify a simulation source. The [dated adapter](../../native/myrmeon-core/src/delivery/matching/catalog.rs) checks books, clocks, fees and settlement coverage at potential execution times without running a strategy. Observation can remain available when a fee or delivery date cannot be established.

Project four independent facts and a reason for each operation. Include the digest of the original bytes and the effective research or Paper scope in the report. Hash the report before adding its own digest. Require that digest, the entry ID and operation for execution. Resolve private terms and the strategy from the same validated input. Never accept replacement orders, accounts, paths or terms through selection. Re-read the file and reject a stale selection, including a private change. A client may query again to display new data. A run requires a new selection.

The [local SDK](../../tools/research/myrmeon_markets.py) and operator can run an isolated experiment. The desktop also runs isolated observation and backtest requests. MCP market discovery cannot submit a run. The MCP host checks its grant before and after the query. A local scope describes allowed simulation operations and confers no account authority.

## Trade-offs and review

The whole-file digest also invalidates harmless formatting changes. This keeps the identity independent of any client's projection. A separate catalog per client would duplicate policy and permit inconsistent selection. A ready profile can still fail ordinary risk checks. Revisit the file boundary before supporting shared persistent wallets, multiple writers or remote catalogs. See the [client comparison](../../../plans/2.5.0/evidence/engine/platform.md).
