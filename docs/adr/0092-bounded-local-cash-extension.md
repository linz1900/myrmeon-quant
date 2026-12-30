# ADR 0092 · Extension boundary for one local cash book

28 December 2026 · Accepted after independent source and evidence review

## Scope of the freeze

Freeze the data contract for adding an ordinary simulated cash venue to the private CLI with an existing absolute-book adapter. This extends [ADR 0087](0087-local-depth-observations.md) and uses the [version 2 schedule](0091-local-schedule-and-continuation.md). The release boundary is deliberately narrower than the universal market registry. It includes the following existing versions.

| Input | Supported meaning |
|---|---|
| `myrmeon-local-listing/1` | Opaque venue and listing IDs. Product SPOT. Native code, non-overlapping effective revisions and visibility. Distinct base and quote. Settlement in quote. Fixed tick, size step and order limits. |
| `cash-spot/1` and `quote-bps/1` | Immediate cash exchange and taker fees in quote. No debt or delayed delivery as buying power. |
| `myrmeon-source-binding/1` and `local-depth/1` | Absolute bid and ask snapshots, one generation and eligible revision per run. Separate reference and simulation rights. One adapter can deliver historical and simulated inputs. |
| `local-depth-inspection/1` | Account-free observation. A reference binding has no placement sink. |
| `local-cash-run/2` and `local-cash-result/2` | One experiment, one wallet and one counterparty. Ordered native programs share depth and hold distinct allocations. BACKTEST or PAPER only. IOC or no order. A settled prefix requires the same complete input to continue. |

New definitions must pass through the [existing listing reader](../../native/myrmeon-core/src/listing.rs) and the [same strategy and economic path](../../native/myrmeon-runtime/src/local_depth/simulation.rs). Provide data, bindings and supported rules. A new adapter can normalize different data into this form. Do not add a venue switch, change the Worker or patch the economic kernel to recognize a symbol. Refuse an unsupported pairing. If an ordinary case satisfying this contract requires such changes, reopen the decision and document why.

## Review and limitations

A second venue with a colliding code, a different synthetic asset pair, reference-only inputs and missing acknowledgements were traced through their actual owners. An incomplete CLI response cannot resume. The separate [placement check](../../native/myrmeon-runtime/src/local_depth/placement.rs) leaves missing proof external and contradictory evidence disputed. Neither path grants permission.

Existing Binance, sim and Polymarket name and unit checks in [Core](../../native/myrmeon-core/src/core.rs) remain for their historical profiles. This adapter only verifies the simulator's own identifiers and provenance. Its private experiment fixes a local domain, one account, native EMA periods 2 and 4, immediate matching and quote valuation at the best bid. The PostgreSQL tests additionally fix BTC-USD, participant identities, schedule and exact cut positions. Those fixtures do not form a generic recovery protocol. Do not infer support for live trading, a second product on one venue, multi-currency settlement or a shared credential resolver.

## Consequences

Changing these semantics needs a versioned reader and differential evidence. The provider registry, generic rights and readiness queries, independent evidence format, Service authorization, non-cash profiles and other clients remain outside this freeze. A manual or published test variant cannot qualify the independent unseen T8 case.

[Add a local listing](../../LOCAL-CASH.md) · [Evidence and remaining work](../../../plans/2.5.0/evidence/engine/fresh.md)
