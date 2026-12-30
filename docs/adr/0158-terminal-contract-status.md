# ADR 0158 · Read a terminal order after contract replacement

29 December 2026 · Private development · Extends [ADR 0140](0140-contract-history.md) and [ADR 0154](0154-spot-contract-settlements.md)

## Context

A controlled Worker bought Spot inventory, expired and handed the same strategy book to a successor. After the successor sold the inventory, the desktop could identify the old order but Service refused its STATUS. The historical lookup depended on an approval cursor that is removed when an order becomes terminal. Keeping a live cancellation index for every closed order would change its purpose and lifetime.

## Decision

Only an explicitly selected terminal order of a superseded managed subscription can use the new read path. The [Core](../../native/myrmeon-core/src/risk_records.rs) requires one retained accepted proposal with a matching decision key, order derivation, strategy, native terms, scope and original cursor. A recorded venue ID must resolve back to that order. Missing or ambiguous admission evidence fails the lookup.

The [operator](../../native/myrmeon-runtime/src/service/operator.rs) still verifies the owner, account, grant, book, original activation interval and durable approval. The read returns the selected order only, with no lease or capital stop target. Open orders, cancellation, single tickets and new dispatch retain their existing checks. There is no additional operator approval, durable event or change to the state format.

## Cost and limits

This lookup scans resident decisions for the selected historical order. It adds no index or per-order work to admission. Long-history latency has not been qualified. A missing proposal cannot be replaced with the current strategy name, balance or client ID. Aggregate ownership of transferred inventory and charges outside fills remains separate.
