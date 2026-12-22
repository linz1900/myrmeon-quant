# ADR-0017 · Market data dependencies and recovery

**English** · [简体中文](0017-order-inputs_CN.md)

Accepted for the Windows candidate. This decision leaves account authority, the strategy evaluation protocol and the journal format unchanged.

A personal GTC limit already specifies its price. Previously, an unconditional book lookup could strand the request even when admission and dispatch did not use a market price. For a registered native instrument, [preflight](../../native/myrmeon-runtime/src/service/personal.rs) and [admission](../../native/myrmeon-core/src/personal_request.rs) now share one predicate. A price band or a spot buy subject to a position value cap still requires a quote. The core receives no reference when the quote is absent. A limit cannot stand in for an observed mark. Simulation still uses its market ticket.

Continuous strategies run from declared events. The Worker evaluates the contract, the Service verifies the decision and its execution basis, and the Gateway sends the authorized order. The desktop can disconnect. It cannot create a missing observation or extend a decision deadline. A restarted Reader advances the source generation. Polymarket requires a new baseline before applying deltas.

An outstanding request that explicitly allows waiting can survive a journal interruption in the same writer. Recovery must account for an uncertain send even if final settlement is unavailable. A synchronous Polymarket identity lookup ends after one complete traversal. Background reconciliation may retry. An inconclusive lookup cannot prove non-delivery.

Revisit the predicate if a new order type or valuation rule needs market data. See [verification](../../TESTING.md) for the controlled venue cases.
