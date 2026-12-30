# ADR 0097 · Reconstruct one local cash experiment from committed events

28 December 2026 · Accepted for private synthetic ordinary cash and single-signal comparisons. Extends [ADR 0096](0096-local-signal-and-account-revision.md) within one continuously held Journal epoch.

## Problem

An interrupted simulator client can lose its entire report after the Journal has accepted a decision or a peer has executed a trade. One rejection can advance the event sequence without advancing the financial revision. The last accepted decision does not identify how many rows were observed. A displayed symbol, similar fill or final balance cannot prove ownership. Two experiments can share the same visible prefix.

## Decision

The independent owner retains a [binding](../../native/myrmeon-runtime/src/local_depth/simulation/committed.rs) of the canonical experiment, processed source count, original ordered event bodies and ordered [placement commitments](../../native/myrmeon-runtime/src/local_depth/placement.rs). The latter bind pre-reply state and exact native reports. Capture that evidence before losing the client. The reader needs the complete durable epoch and exact ordered peer history. A hash calculated from untrusted fragments cannot establish provenance.

The [reconstruction](../../native/myrmeon-runtime/src/local_depth/simulation/restore.rs) shares the pure observation, decision and admission audit with a normal prefix continuation. It never invokes the strategy callback or submits an order. It verifies original handoff evidence, rebuilds consumed depth and checks every durable event. A second Core replays the authoritative prefix. Both states must agree after staging any verified missing receipt effects. Validate the final valuation and report size before returning either outcome.

- A complete prefix returns the exact local projection with zero submissions in that invocation.
- A missing tail for the last placement may return only receipt effects after a whole native report boundary, including a separately confirmed cancellation after a partial fill. It cannot recreate an admission, missing transport or sibling decision. An incomplete transition inside one native report is refused.
- A proposed tail carries the previous sequence and event identity. It cannot advance the source. A separate owner must recheck the current head, commit only the matching suffix and reread the Journal. No evidence of a committed suffix means no completion.

## Scope and consequences

This chooses full deterministic reconstruction over inferring a cursor from the last accepted event or trusting a lost client's checkpoint. Cost scales with the bounded experiment. The [interruption checks](../../../plans/2.5.0/evidence/engine/committed.md) use an independent parent, a synthetic peer and disposable PostgreSQL. Only the test owner writes. The reader has no database connection, write permission or external transport. Existing cash versions 1 and 2 retain their prior semantics. The reader refuses other epochs, unsupported products and live modes.

Revisit ownership and durable witnesses before supporting authority changes, multiple writer epochs, missing original evidence, late corrections or a running Service. Existing EXTERNAL, dispute, STOP and approval rules still apply. No product Journal schema, approval or account migration is authorized by this decision.
