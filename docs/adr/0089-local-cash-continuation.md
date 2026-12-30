# ADR 0089 · Verify settled prefixes for local cash simulation

28 December 2026 · Adopted for private offline Replay and PAPER

## Problem

The [observation reader](0087-local-depth-observations.md) cannot account for an order. An economic checkpoint alone lacks the consumed depth, Worker observations and original simulator responses needed to continue a shared book. Two internally consistent totals can hide a repeated fill, a changed decision or an incorrectly advanced Worker cursor.

## Decision

Keep observation separate. The [local runner](../../native/myrmeon-runtime/src/local_depth/simulation.rs) accepts a bounded, caller-pinned synthetic tape, one historical listing revision, an isolated funding specification and ordered native cash programs. It uses the same strategy, risk, transport fact, ledger and simulation implementations in both modes. The request digest binds the whole experiment, including mode, program order, funding and data. No external adapter, account resolver, extension loader, persistent output or live mode can be selected. This local envelope changes no stored product format.

The experiment accepts a continuation only at a settled end of input. An order needs a terminal outcome with complete fills. Every strategy must have zero reservation and debt in both assets. Total balances across the strategies, unallocated funds and simulated counterparty must equal opening balances. Mark inventory at the visible best bid. This is a quote-based valuation without an assumed disposal trade. Reject expired closing data. Keep the existing principal and entry fee convention for realized results.

[Verification](../../native/myrmeon-runtime/src/local_depth/simulation/restore.rs) requires the original request and a separately pinned previous report. The caller must retain the authentic pin independently. In private staging, rebuild the price indicators and use the [pure native rule evaluator](../../native/myrmeon-core/src/strategy.rs) with the original account view. Audit risk and compare the entire decision batch including provenance. No historical Worker trigger or simulator submission is dispatched. [Verify the original reports](../../native/myrmeon-runtime/src/local_depth/simulation/history.rs) against remaining liquidity, counterparty inventory, fees, native identifiers and terminal quantity. Restore consumed depth once per fill. Rebuild the economic events and compare the complete report. Full Journal replay, the audited economic projection and the decoded checkpoint must agree before any new input. A refusal discards the entire staging state.

A delivered rejection advances the observed input without moving the last accepted cursor. A new accepted no-order decision can advance that cursor. These local synchronous steps do not resolve a lost callback in a stopped Service. [Stopped-owner evidence](0086-stopped-paper-receipt-evidence.md) and [first-write review](0088-shared-paper-first-placement.md) remain separate controls.

[ADR 0091](0091-local-schedule-and-continuation.md) separates the version 2 decision schedule from the full experiment pin. Version 1 keeps its historical identity rules.

## Alternatives and limits

Trusting a mutable checkpoint would miss mismatched historical inputs. Reissuing historical IOC requests could consume liquidity twice. Independent verification costs work proportional to the inspected history and uses additional memory. Keep the command bounded. Do not use it to repair production history, authorize a replacement owner, import a position with an unresolved ACK or infer that a renamed venue supports live execution.

[Tests and evidence](../../../plans/2.5.0/evidence/engine/continuation.md) separate the CLI from a two-cluster test of independently retained simulation evidence. In that test the parent survives both process trees. Before extending this protocol, require a separately reviewed identity and durability contract for external evidence, streaming inputs, component callbacks or partially settled prefixes.
