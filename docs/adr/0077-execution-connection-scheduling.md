# ADR 0077 · Schedule a single execution standby

Accepted for 2.5.0 private development on 27 December 2026. The [first timing matrix](../../../plans/2.5.0/evidence/phase0/transport-pair.md#measured-results) established expiry on every direct follow-up at a one-minute cadence.

## Decision

Keep the single TLS-only standby and exclusive placement reuse slot in [the native transport](../../native/myrmeon-runtime/src/native_http.rs). The caller always prefers an eligible previously used connection, then an unused standby, then a fresh connection. It never waits for the standby worker. No request, key, order or signature enters the background task.

With explicit preconnect enabled, observe the interval between consecutive placement connection requests, including reuse hits. After selecting or missing a standby, schedule one replacement. For elapsed whole seconds from 25 to 120 inclusive, target five seconds before the next estimated request. Otherwise request immediate refill. This is an initial bounded heuristic for the controlled study. There is no periodic dial. A new demand signal can interrupt the timer. A missed prediction never authorizes a retry. The first sparse gap has no interval estimate.

Keep the 30-second eligibility limit, 64-request limit and on-demand Polymarket default. USD-M close preparation can overlap the required fresh position read when preconnect is enabled. No position, deadline, authority or send check moves into background setup.

## Receipt boundary

A cached socket must remain quiet and eligible at the first application byte. DELETE cannot consume or populate the placement slot. Pooled Binance order replies require strict JSON and no trailing buffered reply. No new retry or automatic resubmission is introduced. A possible write without a conclusive correlated reply must still go through reconciliation. These checks do not archive original response bytes or rule out a late response arriving after the last socket check.

## Rollout

This is a transport change in the 2.5.0 source tree. It changes behavior for explicit optimization settings without enabling production write reuse by default. Measure sparse and burst workloads separately. Require further evidence on interrupted receipts, real service queueing, shutdown, credential changes and original trade attribution before broad activation. No production deployment is authorized by this decision.
