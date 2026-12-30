# ADR 0116 · A bounded incremental source for ordinary cash simulation

Accepted on 28 December 2026 for the private local Replay command. Extends [ADR 0091](0091-local-schedule-and-continuation.md) and [ADR 0087](0087-local-depth-observations.md).

## Problem

Batch continuation verifies the original full tape. A strategy receiving only the currently visible book cannot supply the rest of that tape in advance. Reopening the simulator for each arrival can replenish consumed depth, and accepting a supplied portfolio without replay can move economic state past its evidence.

## Decision

Add an explicit [stdin stream](../../native/myrmeon-runtime/src/local_depth/simulation/stream.rs) for local cash version 3. A pinned header fixes the template, generation, starting sequence and finite row count. It contains no future prices or quantities. Each frame links to the preceding cursor, starting at the header digest. The [incremental reader](../../native/myrmeon-runtime/src/local_depth/incremental.rs) checks continuity, freshness, identity and terms at the synthetic visibility time. The [existing engine](../../native/myrmeon-runtime/src/local_depth/simulation.rs) applies the book, executes the same strategies, risk, simulated IOC orders and ledger operations as the batch path. Retain the same schedule identity and derive the input digest from the batch request for the rows seen so far.

A complete row produces a canonical cursor containing the visible tape, report, Journal and compact checkpoint. The last report requires EOF before the final decision. Recovery accepts an independently pinned cursor, verifies every retained row, rebuilds source and matching state, audits decisions and responses and compares replay with the checkpoint. Verify the last row's own submission count. Historical rows never invoke a fresh submission. Resuming a completed stream at EOF emits nothing.

## Trade-offs and limits

A full cursor after every row costs increasing bandwidth. Bound both decisions and document sizes and keep publication at settled row boundaries. The caller must retain the latest complete cursor and pin independently. A copied earlier valid pair on its own cannot prove recency. There is no source authentication, external route, Service lease, automatic resume or new durable writer. The old batch protocols retain full-input checks. Disabling the new command leaves existing batch readers usable. Revisit the contract for durable ingress, multiple sources, partial row delivery or a change of generation or terms.

[CLI comparisons](../../../plans/2.5.0/evidence/engine/stream.md) · [Operator guide](../../LOCAL-CASH.md#stream-a-private-ordinary-cash-run)

## Controlled comparison

The [incremental PostgreSQL test](../../../plans/2.5.0/evidence/engine/stream-pg.md) retains a binding for each committed prefix. It supplies a later input only after a separate client has audited the preceding row. This is test infrastructure. The CLI contract and durable production formats remain unchanged. [ADR 0117](0117-offline-cash-audit.md) adds a separate diagnostic for a recorded cut. [ADR 0119](0119-native-covered-program.md) separates rule sizing from product-specific order construction.
