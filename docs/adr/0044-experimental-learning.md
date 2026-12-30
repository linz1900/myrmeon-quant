# ADR 0044 · Experimental online learning and ordinary strategy isolation

Accepted for private 2.5.0 development on 26 December 2026. This is a maintenance boundary. It grants no new execution authority.

## Problem and priority

Ordinary trading, its recovery and its operational stability take priority over built-in online learning. The former shared component interface mixed generic checkpoint scheduling with thirteen model lifecycle operations. Both rolling statistics and Candle requested background saving. Using that request as a learning test coupled a non-learning component to model-specific checks and diagnostics. Rolling already has independent mode restrictions. No production rejection of a supported rolling trade was established.

## Decision

Retain built-in online learning as **Experimental**. A plan opts in by selecting an online learner. The static direction estimator updates small per-instance counts. Only Candle owns the managed training and adoption protocol. Including the CPU implementation in a build does not start a trainer. The private source can also be built without the Cargo `candle` feature. That build omits Candle factories. It still supports the direction estimator when selected. The published package profile and its verification requirements are unchanged.

[Calculation components](../../native/myrmeon-core/src/component.rs) opt into a separate [ManagedLearning interface](../../native/myrmeon-core/src/component/managed_learning.rs). Ordinary components implement no model operations. Plan compilation records two independent properties once, background saving and managed learning. [Worker](../../native/myrmeon-runtime/src/worker.rs) uses the former to schedule saves and the latter to apply its native learning restriction and collect model diagnostics. A model confirmation addressed to an ordinary node fails. Rolling retains background state capture and its own factory restrictions. The [Candle implementation](../../native/myrmeon-core/src/strategy/candle_learning/mod.rs) retains confirmation, durability and cursor checks. The public plan-level checkpoint query remains available under its old name for compatibility.

Keep the [MCP product label](../../mcp/myrmeon_mcp_server.py) outside hashed descriptors. Display only available learners. No new configuration field, automatic activation, automatic downgrade, database migration or user-wide switch is introduced. Do not delete or reinterpret existing learning checkpoints. An ordinary plan needs no model history. Replacing a deployed learning plan requires normal review and authorization.

## Alternatives and costs

A second trading engine would duplicate recovery and order validation. Removing the prototype would strand existing plans. A global runtime toggle could change a pinned decision contract after installation. The chosen approach keeps one Worker implementation and isolates model-specific operations behind an explicit capability. External Rust component authors who previously overrode adoption methods on `CalculationComponent` must implement `ManagedLearning` and expose both accessors. Ordinary default implementations and external strategy SDKs require no such change.

## Acceptance and reconsideration

See [the ordinary strategy comparisons](../../../plans/2.5.0/evidence/phase7/callbacks-and-refits.md#ordinary-strategies). Require equivalent decisions and checkpoints and measure resource use on the supported release profile before claiming performance parity. Keep the ordinary path independent of trainer availability and progress. If shared resources harm ordinary trading, defer enabling the prototype in the affected deployment until isolated. Scope changes to the Service verifier only after measuring the mixed workload.

[Service](../../native/myrmeon-runtime/src/service.rs) still shares a bounded verification queue and can re-read a clean checkpoint synchronously during installation. A large active model can contend for host resources or delay a sibling. Separate Worker processes do not establish performance isolation under concurrent load. A build change also changes the registry inventory used by [validation](../../native/myrmeon-core/src/manifest_validation.rs). Do not assume two builds have the same validation digest or interchange their authorized artifacts.
