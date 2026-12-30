# ADR 0205 · Reconcile interrupted PAPER strategies separately

Accepted for private development on 29 December 2026 UTC. Extends [ADR 0203](0203-repeated-paper-settlement.md) and [ADR 0068](0068-shared-paper-restart.md).

## Context

Two Workers can exit before either replacement finishes. A socket may report readiness before its process handle reaches the Service. Two identical decision cursors can belong to different sessions. A cold Service can inherit a registry marked active with no verified final STOP. A separate case involves fills on both sides of a reviewed pause.

## Decision

- While the Service survives, join each replacement's launch ticket, owned child and socket before promoting its recovery. Keep the original timeout, stop checks and per-strategy checkpoint proof. Never advance a sibling from another strategy's readiness.
- After loss of the Service, keep the Gateway and interrupted installations stopped. Require external account history, terminal coverage, durable corrections and exact individual ledger evidence. Compare the separate Worker launch record, session and generation with the saved image, installation, accepted decision and retained input. Missing or stale evidence yields a blocked report. The observation grants no authority and cannot replace a verified clean pause.
- For an explicitly paused shared Spot buy, bind each order and its fills to its own decision and installation within the global pause prefix. Preserve executions already booked at pause. Match all remaining trades, fees, terminal quantity and unused reservation before recognizing settlement. A sibling can have a different last decision cursor. Each still requires its own evidence.

## Consequences

A cold restart never sends from the previous authorization. Existing Worker and Gateway reviews remain in force. Older launch files without session evidence cannot establish the new interruption report. The [process check](../../../plans/2.5.0/evidence/engine/10-workers.md) and [split execution checks](../../../plans/2.5.0/evidence/engine/10-settlement.md) cover distinct boundaries.
