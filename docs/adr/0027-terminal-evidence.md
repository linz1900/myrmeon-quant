# ADR 0027 · Preserve terminal disputes through settlement and replay

26 December 2026 · Accepted for private development. Extends [ADR 0025](0025-order-identity.md) and [ADR 0026](0026-recovery-capacity.md). No upgrade or production activation.

## Problem

A cancellation can claim 1.5 executed units when the local ledger holds one distinct execution of one unit. The missing 0.5 may arrive later. A second terminal can instead contradict the first reason or total. Taking the larger total loses this distinction. If the final execution arrives in the same recovery pass as the contradiction, it could make the old total appear complete and release the reserve before the contradiction reaches Core.

## Decision

* Keep the first coherent terminal and the existing reserve while execution detail is missing. Settle each independently attributable execution once. Release the remaining reserve only on coherent completion. An identical terminal adds no new economic event.
* Check each typed terminal against one local obligation, one native order, the account, instrument, timeline, product, exact submitted execution IDs and all booked economics. For an individual final execution compare native ID, quantity, price, gross consideration, fee, asset and occurrence. A cumulative status cannot carry an execution. Refuse malformed, ambiguous and duplicate evidence for the affected client before charging it. Preserve verified siblings.
* For an existing cancellation or expiry, stage a verified contradiction **before** the trade pass. Core binds the original order, strategy, prior terminal, cumulative amount, booked quantity and a digest of distinct fill economics to the conflicting observation. The durable event is `RECOVERY_OBSERVED` with disposition `TERMINAL_DISPUTE_V1` and payload schema `myrmeon-terminal-dispute/1`. It changes the financial revision. It supplies no execution. The Journal remains the only durability authority.
* Continue to book attributable executions within approved terms. Retain the remaining reservation, the original terminal reason and the dispute. A fill may advance the existing numerical lower bound on the order. The marker preserves the earlier assertion. A repeated account observation, a matching later terminal and a restart cannot clear the marker. Keep the order visible to recovery and settlement even when no reserve remains. Do not invent a compensating hold for money already released.
* Keep signed zero-execution rejection separate from generic late failure. A denial must bind the original order and exclude fills and child exposure. A metadata omission, timeout, failed delivery or unsupported response cannot prove that denial. The adapter retains uncertain evidence and never repeats a placement to resolve it.

## Interrupted native observations

Transfer incomplete observations to the fresh monitor once, under the original account, instrument, client and native order constraints. Binance preserves the signed quantity, terminal, trigger and candidate child identity. Polymarket preserves the cumulative, terminal reason and required transaction hashes. If a finalized execution was used to discover the order itself, its transaction remains required even if the next page omits it. A partial response cannot settle a fill or become an empty history. These constraints live only in the running client. Until there is a durable correction a process death requires fresh evidence. The transfer does not replace a dispute record.

## Compatibility

|Core state|No recorded client ranges|Recorded client ranges|
|---|---|---|
|No terminal dispute|Existing `myrmeon-core-state/2`|Existing `myrmeon-core-state/3`|
|At least one terminal dispute|`myrmeon-core-state/4`|`myrmeon-core-state/5`|

Full and compact images retain their existing outer versions. Both validate the nested schema, the nonempty `account_observations.terminal_disputes_v1` map and its event bindings. Preserve the older state when the map is absent. Do not change older events, remove the map, reseal a downgraded image or automatically replay an affected account under an older reader. A dispute requires a compatible reader and independent reconciliation. There is no automatic repair operation.

## Alternatives and consequences

A volatile error loses the conflict at restart. A blanket ban on subsequent fills would suppress real debits. A generic ACK or rejection edge would allow other transports to bypass native verification. The selected design consumes a durable record for the first attributable dispute and retains an obligation until a separately reviewed resolution exists. It trades availability of the affected scope for reproducible settlement. An in-memory delivery retry protects only a surviving process. The pre-send identity and a fresh read remain necessary after a crash.

## Evidence and reconsideration

See [Core classification](../../native/myrmeon-core/src/terminal_evidence.rs), [Core tests](../../native/myrmeon-core/src/terminal_evidence_tests.rs), [native preflight](../../native/myrmeon-runtime/src/recovery/terminal.rs), [recovery tests](../../native/myrmeon-runtime/src/recovery/terminal_tests.rs) and [validation](../../VALIDATION-2.5.0.md#terminal-evidence). Revisit this decision for an authorized conflict-resolution event, independent historical child discovery, a different recovery image contract or a change to the writer fence. Normal account readiness still requires all applicable history, resource, shutdown and authority checks.
