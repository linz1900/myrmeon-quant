# ADR-0067 · Controlled Grant renewal by a private operator process

**Private controlled test implementation · 27 December 2026 · No production scheduler**

## Decision

A private operator can opt in to a recurring extension of one active, finite-term controlled Spot Grant. The ordinary account Service and strategy Workers do not run a renewal timer. The test-only operator process watches one explicitly selected rule. Closing it stops scheduling. A later watcher reopens the protected state and checks eligibility. A missed expiry is never rolled forward.

The rule pins the original grant and authority generation, owner, credential binding, Grant digest and initial deadline. It specifies a positive lead shorter than the extension duration, plus an optional absolute end. Only a full duration fitting within that end is allowed. The next deadline is calculated from the previous confirmed deadline. A changed amount, Task, scope, operator generation, restored STOP, expired Grant or revocation cannot be repaired by renewing. Contract deadlines are independent. [ADR-0066](0066-independent-grant-limits.md) still governs the two Grant controls.

## Persistence and ordering

The controlled CLI stores one encrypted file per operator owner using the existing protected store. A revision check under its edit lock prevents competing changes. Cancelling writes a tombstone. Re-enabling requires a fresh review and a new rule identity. A rule is never loaded into a strategy or exported as trading permission.

Each occurrence is identified by the canonical rule and prior expiry. The operator records the exact pending command before IPC. The Service verifies that command against the still-active rule and the stored owner proof, then uses the existing [extension intent and confirmation](0039-grant-confirmation-replay.md). No new economic event type is necessary. An exact confirmed receipt moves the cursor. A matching deadline without the receipt is insufficient. The operator lock never spans IPC. Cancellation prevents new verifications. An intent that has already passed verification can still settle. An unresolved submission must remain visible and must never be counted as a confirmed extension.

### Withdrawal with a pending occurrence

A cancelled rule keeps its pending command even if a watcher died before IPC. No new opt-in may overwrite it. The private operator can issue `RENEWAL_RECONCILE` with that rule ID and its current revision. This operation only looks up the original receipt. A verified confirmation advances the recorded deadline and clears the pending flag while leaving the rule cancelled. Missing evidence leaves both the command and the cancellation intact. This conservative behavior can prevent a later opt-in when the original watcher never submitted anything. There is no automatic reset. Resolving a provably unsubmitted command is a separate operator recovery requirement.

The operator compares wall time with its persisted floor on review, pending commit and receipt recovery, including re-opt-in after cancellation. Withdrawal remains available during clock regression and cannot lower that floor. A watcher also compares consecutive in-process observations. This does not establish an independent trusted clock across a host restore.

## Alternatives and scope

A timer in each Worker would couple account policy to strategy availability. A recurring write from the renderer would depend on an open window. A succession of pre-approved manual extensions would allow unposted approvals to outlive cancellation. Instead the scheduler lives outside the trade loop and its pending permission expires with the rule or current Grant.

Only the `capital-controlled-fixtures` build supports this command, with the private LIVE_CONTROLLED Spot test authority. It is disabled by default. The prototype does not install a Windows service or start at login. Production integration, recovery of missing operator state and handling of an already verified in-flight extension require explicit qualification before broadening scope.

## Verification

See [schedule and boundary tests](../../native/myrmeon-runtime/src/credentials/capital/renewal/schedule.rs), [operator implementation](../../native/myrmeon-runtime/src/credentials/capital/renewal.rs), [controlled fixture](../../tools/check_desk_renewal.py) and the [phase evidence](../../../plans/2.5.0/evidence/phase4/authority.md).
