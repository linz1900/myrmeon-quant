# ADR-0142 · Check working prediction orders independently of balances

Accepted for private controlled recovery on 28 December 2026.

## Problem

A valid Journal prefix can end before a GTC submission. An untouched wallet can still carry an executable order. The local set then has no ID to query. Even complete account balances and a successful check of every *known* order cannot establish absence.

## Decision

During native controlled recovery, read the wallet's complete open-order page set with the existing account rate gate. Require every directly verified open order to appear once with the same native ID, condition, token, side, type, price, size and cumulative matched quantity. Derive the cumulative quantity from validated fills. A terminal ID cannot appear as open. Equal economic terms convey no ownership.

- A valid unmatched ID is `EXTERNAL`. Block both recovery verdicts. Do not adopt, cancel, reserve again or infer a strategy.
- With an unresolved identity, retain the original order failure and mark the wallet unverified. If the core refuses an attribution, withdraw the observation. If pages fail or disagree with verified orders, record an independent collection failure. No partial set yields a count.
- Only a previously eligible controlled GTC lookup failure can use the existing personal recheck. Verify every local order and fill, then require a fresh matching wallet with no unmatched orders. Confirm the original Service cut, deadline, durable head and stop conditions. Keep the startup failure visible.
- Report the recorded ledger count separately. The combined count is unknown if the wallet is unverified or both sets are nonempty and overlap is unknown. Bound the displayed detail to 32 rows. The full set affects the decision.

## Consequences

The observation can veto recovery. It cannot establish historical coverage, recover a disappeared order, grant authority or settle a fee. A changing wallet can require a fresh stopped recovery. The scan does not create a persistent external obligation or a new Journal format. Production LIVE and tape collection retain their prior behavior. See the [controlled observations](../../../plans/2.5.0/evidence/engine/prediction-wallet.md).
