# ADR 0095 · Arrival, liquidity and holds in a covered session

Accepted for private local simulation on 28 December 2026. Extends [ADR 0093](0093-local-covered-delivery.md) without changing the historical routes or delivery format.

## Problem

Pricing each intent independently lets two strategies buy the same last share. Waiting until execution to reserve funds lets a second listing spend cash already promised to the first. A scheduled closure can also invalidate a book before a delayed order arrives.

## Decision

One [session](../../native/myrmeon-core/src/delivery/matching.rs) owns the funded ledger, a queue ordered by arrival and admission ordinal, and one consumption record per listing. Bind the fee rule and reserve spendable funds at admission. Earlier arrivals precede the next input at the same timestamp. Apply a zero delay after its input. A cancellation must identify the queued order and its owner. Release unused cover and transfer the executed portion to the existing paired delivery owner once.

Require continuous eligibility and fresh executable depth at arrival. An unchanged absolute quote in the same trading period cannot refill a consumed level. After a halt or session break the next eligible snapshot establishes new depth. Keep the fee rule selected at admission. Reject unknown models and reference bindings before matching. Reconcile reservations to the outstanding queue and deliveries at each reported prefix.

## Consequences

This avoids an independent matching book per strategy and a second settlement ledger. It also rules out credit against incoming shares or sale proceeds. The finite experiment replays the whole prefix and checks the exact previous report before continuing. The caller retains the original bytes and pins. This costs linear replay work in the number of input events plus book, ledger and reporting costs. A report grants no permissions.

The [tests and review](../../../plans/2.5.0/evidence/engine/matching.md) cover a single top level, fixed per-order delay and at most one execution per IOC. Revisit priority and fee ownership before introducing multiple executions, late charges, stochastic delays or durable recovery. The command has no network, live profile, database writer or Worker handoff.
