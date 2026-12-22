# ADR 0002 — Share one account ledger and approve trading authority separately

> Historical decision. [Current cash book rules](../cash-books.md) supersede the funding, contract and profit terms below.

**English** · [简体中文](0002-unified-account-ledger_CN.md)

**Status** Accepted. Retrospective for the 2.3.1 local candidate.

**Subsequent decision** — [ADR 0007](0007-desktop-funding-reviews.md) revises the restriction on personal Live transfers below for principal movements on verified private Binance Spot accounts. Contract activation and trading authority remain separate.

## Context and decision

Different API keys, aliases or instruments can refer to the same wallet. If the personal book and each strategy treat the entire wallet balance as available, they can commit the same funds twice. After a restart, responsibility for open orders may also be unclear.

Identify the account by environment, venue, verified wallet, product and responsibility scope. Use one recovery owner and one Journal per wallet and scope. All books share account limits. The [native ledger](../../native/myrmeon-core/src/ledger.rs) tracks committed funds, orders and fills separately for the personal book and each strategy. If ownership conflicts or evidence is incomplete, suspend new risk while continuing reconciliation and report intake.

The user confirms each personal order. Each strategy requires separate review of its budget, task scope, reinvestment rules and expiry. Ledger entries, returned funds and restarts confer no additional authority.

## Trade-offs and scope

Independent ledgers simplify deployment but can double-count funds. A single undifferentiated balance obscures who bears fees, losses and outstanding obligations. Separate books on a shared ledger preserve attribution at the cost of a common recovery sequence. Operators cannot roll back one strategy's balance independently.

The local operator controls `desk-tickets` on personal Live accounts. The [desktop funding path](../../release/runtime/Myrmeon.py) rejects strategy draws from these accounts before looking up legacy grants. Allocations, splits and separately confirmed activation from the personal book have been tested only in the isolated Binance Spot `LIVE_CONTROLLED` fixture with quote-currency fees. An allocation receipt proves only the transfer. [ADR 0003](0003-retire-capital-management.md) covers legacy pools.

## Verification and review

The history spans personal order recovery (`f650dad`), controlled allocations (`58eea31`) and the Live funding restriction (`103f5f0`). The [native book tests](../../native/myrmeon-core/tests/capital_management/desk.rs) cover fees, losses and exit restrictions. The [desktop tests](../../tests/test_desktop_funding.py) cover refusal of strategy draws from personal accounts.

Before enabling these transfers in Live or changing recovery ownership, reassess authority boundaries and verify that all funds reconcile. Follow the [recovery checks](../live-account-upgrades.md) to compare full replay with replay from a checkpoint. After a second restart, compare balances, outstanding principal, order ownership and receipt uniqueness. Block rollout on any mismatch.
