# ADR 0039 · Proof of a timely grant confirmation

26 December 2026 · Accepted for private development · Release qualification open

This replaces the rule for new extension writes and replay in [ADR 0038](0038-private-grant-extension.md) and [ADR 0035](0035-grant-deadline-and-revision.md). The grant review, independent contract terms and separate transfer authorization still apply.

## Evidence

The [controlled failure](../../../plans/2.5.0/evidence/phase4/authority.md#interrupted-confirmation) left PostgreSQL with a version 2 extension alone. The owner had observed expiry and closed the old term. Its process tree was killed before the linked closure reached the Journal. Epoch 2 restored the extra 600 seconds. STOP prevented use of the recovered grant. An append timestamp cannot tell when the owner saw a durable acknowledgement. A lost expiry record cannot distinguish this failure from a timely confirmation.

## Decision

Write one version 3 extension intent with the same reviewed command, original receipt and exact financial revision pair. Continue using the prior grant while it is pending. A matching durable Journal acknowledgement lets the owner sample the same contract clock used at application. Only an observation strictly before the prior deadline can confirm an extension. A previously observed lapse wins even if the clock moves back.

Persist a timely observation as `myrmeon-grant-extension-confirmed/1`. Bind it to the intent ID, epoch and sequence, command, old and proposed deadlines and observation time. This fact cannot change balances, advance the financial revision a second time, launch a Worker, renew a contract or clear STOP. The original caller and pending lookup wait for the proof to become durable before the longer term can be used. Requiring another timely observation of the proof's own acknowledgement would create the same ambiguity again.

A timely decision can still be awaiting its proof when the old deadline passes. Keep the original restrictions for dispatch while waiting. Check expiry of the chosen term separately from individual contract deadlines. If the intent acknowledgement is late, keep the old term and record closure. An original durable receipt identifies recorded consent. Current grant status determines which deadline actually applies. A takeover independently checks the expected grant and both financial revisions before transferring inventory.

## Recovery and compatibility

Replay requires the corresponding proof before installing the longer term. A lone version 3 intent retains its original receipt and prior deadline. A fresh writer cannot manufacture a timely observation for an earlier writer. It can close the original term when due. The prior writer's linked closure can also be replayed. In either case the same command ID cannot post the revision again. An interrupted timely confirmation with no durable proof can lose the proposed extension. The operator must check current status before requesting a new decision.

Capital snapshots containing the current intent use `myrmeon-capital-state/5` and retain the corresponding proof when present. A pending live receipt still identifies the intent. The Journal target switches to the exact proof after a timely observation. State without the new marker keeps version 4. A later writer can never acknowledge a previous epoch's intent as if it had just been delivered.

Historical version 1 and 2 records keep their prior replay rules. They cannot retrospectively establish an unrecorded observation. Version 1 lacks transfer revision evidence. Keep readers without version 3 support fenced once the new records exist. This change does not establish a persistent system clock floor, upgrade compatibility or power-loss durability of the storage device. Revisit this decision if the Journal gains independent durable evidence of owner observation.

[Core](../../native/myrmeon-core/src/core_grant_extension.rs) · [Owner](../../native/myrmeon-runtime/src/service/capital.rs) · [Test procedure](../../TESTING.md)
