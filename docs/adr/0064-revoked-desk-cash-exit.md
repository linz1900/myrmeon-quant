# ADR 0064 · Return settled cash from a revoked controlled Spot desk

[ADR 0194](0194-revoked-spot-inventory-exit.md) adds a distinct controlled Spot inventory exit after revocation. It leaves this cash decision in force.

[ADR 0162](0162-capital-cancel-history.md) applies the same interruption evidence to resting reservations during contract replacement and a revoked desk return.

Accepted on 27 December 2026 for G4. Keep the existing EXIT_PRINCIPAL command and its short-lived approval. This decision applies to LIVE_CONTROLLED Spot in Core only.

## Reason

A revoked grant prevents future placement. It does not cancel a resting order or extinguish a fill obligation. A second allocation's fully identified native reservation previously prevented even a flat first allocation from returning cash. The cash, order and contract checks must agree before relaxing that refusal.

## Decision

Keep the original contract deadline or durable closure requirement. Require an inactive grant, current financial revision, independent operator review and existing risk and settlement checks. Permit a sibling order only after revocation and only when its native acknowledgement, capital owner, contract generation, reservation quantities and asset balances reconcile. A pending cancellation, unidentified order or discrepancy still blocks the exit. Keep the existing account-wide restriction outside controlled Spot.

Require the source strategy to have no open orders, assets other than settled quote cash, positions or unpaid liabilities. Use the existing split of non-principal cash and principal. Hold the credit until Journal acknowledgement. Preserve all command, trade and lot references and keep revocation in force.

## Boundaries

The [controlled cases](../../native/myrmeon-core/tests/capital_management/desk/revoked_exit.rs) exercise the ledger boundary. A separate design is required for returning inventory, non-flat cash, redemption proceeds or shared margin. Do not infer authority for a connected venue or LIVE account.

## Service integration

The [Service](../../native/myrmeon-runtime/src/service/capital.rs) uses the same reconciled-order rule in the desk readiness view and retains lifecycle, risk, writer and Journal checks. The source-specific proof is mandatory in Core. The [cold retry](../../../plans/2.5.0/evidence/phase4/authority.md#connected-revocation-and-exit) covered idle allocations. The [controlled Spot follow-up](../../../plans/2.5.0/evidence/engine/sibling-exit.md) retained a sibling order through revocation, credit and cold replacement.
