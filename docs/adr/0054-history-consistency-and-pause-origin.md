# ADR 0054 · Separate history consistency from permission and preserve the pause origin

Accepted for controlled development on 27 December 2026. This extends [ADR 0053](0053-controlled-history-and-resume.md). The counted protocol remains available alongside the diagnostic reader.

## History consistency

The counted peer can declare a page incomplete. An ordinary list has no equivalent witness in this implementation. Acquire the native-shaped order and trade lists independently for each granted instrument. Compare cumulative quantities, executions, commissions, open inventory, wallet balances and existing local orders at the same bounded observation. Retain the request origin, current owner head and credential binding. Anonymous orders can match a group of local terms without identifying the owning book.

The [reader](../../native/myrmeon-runtime/src/binance/watch/spot_history_scan.rs) returns diagnostic data. The Service revokes the previous acquisition before either type of read. A consistent ordinary scan cannot replace the previous permit. Two histories can omit the same unknown round trip, with unchanged balances. Enabling a sale based on that result would silently assume a trusted origin, exhaustive retention and no intervening writer. Require independent evidence for these properties before changing authorization. Bounds on pages, duration and supported order types prevent this fixture from making an unbounded query. This synchronous path remains outside normal execution.

## Original checkpoint

An empty Worker can reproduce a resumed result while forgetting earlier state. For the Service restart case the [owner](../../native/myrmeon-runtime/src/service/rv5_paused_fills/pg.rs) pins the pre-pause Journal history after activation and the receipts for three accepted orders. The [Worker](../../native/myrmeon-runtime/src/worker/paused_prior.rs) consumes them in order and evaluates a book before persisting its checkpoint. Use the normal receipt handler and market evaluator. Assigning a nonzero cursor directly would bypass their state transitions. The synthetic book must produce exactly one no-order action. The old accepted cursor belongs to the original orders and never advances during this comparison.

The first checkpoint includes the prior callback history, remembered book and independent cursors. Recovery verifies canonical state, persisted metadata, the prior file and active owner pins. Both SDKs must preserve the original state through catch-up. Retain the empty-image Journal case separately. This qualifies a controlled checkpoint prepared from prior economic records. The original submission of those orders by a live Worker, capture from an already running strategy, and renewed execution authority require separate evidence.

## Handoff before the successor writes

A forced exit after reading the durable suffix exposed a separate problem. The successor owns a new epoch but the authenticated Journal still identifies the predecessor until the first append. Requiring a new write just to read existing history would either strand a stopped Worker or add a synthetic economic event.

The [controlled reader](../../native/myrmeon-runtime/src/service/rv5_paused_fills.rs) accepts a predecessor head only when it is exactly one epoch behind, the final event belongs to that predecessor, the last epoch agrees with the watermark, and startup verified the same prefix and event digest. Require completed economic restoration, stopped sending, an active Journal session and agreement of Core and the durable outbox. The ordinary authenticated chain visit and economic replay still apply. A new append invalidates the inherited head. This qualifies a read-only boundary. It does not restore the old writer or its authority.

[Verification](../../VALIDATION-2.5.0.md#ordinary-arrays-and-nonempty-worker-state)
