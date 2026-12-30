# ADR 0148 · Registered snapshot simulation

Accepted for the private local SDK on 29 December 2026. Extends [ADR 0131](0131-source-retention.md).

## Context

The [dataset library](../../tools/research/myrmeon_datasets.py) preserves source bytes, unmapped fields, projections and validation receipts. The [market catalog](../../tools/research/myrmeon_markets.py) evaluates strategy readiness on an inline book. Maintaining a second copy of a registered book allows its units, source or cutoff to drift from the study.

## Decision

An operator can bind one active normalized BookSnapshot registration to a row-free market entry. Keep the original, mapping and normalized bytes. Recompute the projection, then use the same Replay binary to verify the entire native quality report including units. A provider identity, source alias, venue, listing, symbol, quantity convention and quote unit must agree with the profile. Never infer a provider alias or an FX conversion from a ticker.

The time contract requires explicit visibility. Use visibility as a conservative receipt bound only when the operator selects that assumption. Derive a local occurrence key from generation and sequence within the source route. Preserve original occurrence columns for research. Admit only a contiguous visible prefix. A source correction beyond the cutoff changes the outer registration pin while leaving the native tape unchanged.

Use the existing native catalog gates for both the file and memory paths. Bind the selected receipt, revision, clock policy, complete profile, Replay identity and scoped capabilities in a separate digest. Recheck visibility before selection and verify the archived objects, binary and revision again before returning results. A concurrent visibility change can invalidate an already computed local result. The procedure supplies no transactional lease for external effects.

## Consequences

The SDK can use spot, security and cash FX snapshots within the existing native size and model limits. Registration grants no execution authority. The host supplies scope, paths, licensed input and a private simulation profile. MCP exposes a profile check hint only. No service, account, live route or catalog write is added. No order book is inferred from bars or incremental changes. Exact receive timestamps, arbitrary vendor symbol aliases, independent correction handling and streaming playback require additional contracts. See [the tests](../../../plans/2.5.0/evidence/engine/dataset-strategy.md).
