# ADR 0007 — Review desktop funding operations against the original service

> [ADR-0011](0011-owner-loss-controls.md) supersedes the entry and direction restrictions below for owner loss control edits.

> Historical decision. [Current cash book rules](../cash-books.md) supersede the funding, contract and profit terms below.

[ADR 0010](0010-prediction-principal.md) extends the personal Live principal scope below and restricts active contract top-ups.

**English** · [简体中文](0007-desktop-funding-reviews_CN.md)

**Status** — Adopted in the working tree on 2026-12-20. This record covers the Funds & risk page. It grants no production trading authority and makes no claim about installation or publication.

## Context

An account selection identifies a target. The desktop still has to establish who controls the service, which actions the account permits and what happened if the bridge closed during confirmation. The [account ledger](0002-unified-account-ledger.md) and [Journal](0004-journal-as-economic-evidence.md) already establish ownership and durable economic facts.

## Decision

The [page](../../desktop/src/pages/lane/FundingPage.tsx) sends typed requests through [Tauri](../../desktop/src-tauri/src/funding.rs) to the [private bridge](../../desktop/bridge/funding_bridge.py). The bridge resolves the original account or lane and calls the existing native control client. It accepts no renderer-supplied path, tool, CLI arguments or operator credential. A task capability or sealed operator profile cannot assume the desktop owner's privileges here. The ordinary MCP tool set stays separate.

| Environment | Authority and limits |
|---|---|
| Personal `LIVE` | Only a verified private Binance spot owner can authorize, renew or revoke principal authority, allocate, add, split across two new strategies in the same task, return idle principal or make a one-time exit under an inactive grant. Reinvestment must be zero. These entries confer no contract, order, risk, profit or delegation rights. All other personal accounts retain the read-only [account health view](../../desktop/bridge/operator_live.py). |
| `LIVE_CONTROLLED` | The configured private operator must match the credential revision, service and supported Binance spot loopback source. [Capital plans](../../desktop/bridge/funding_actions.py) separate grant changes, principal transfers and exits. [Profit and risk controls](../../desktop/bridge/funding_risk.py) require their own checks. A strategy loss limit may be set or tightened. Delegated selection remains closed. A plan check without an allocation cannot activate a contract. |
| `PAPER` | The [Paper adapter](../../desktop/bridge/funding_paper.py) verifies the lane, principal and original service. Prepared single executions require the exact execution grant. Managed activation requires an eligible book, matching artifact and native preflight. Recovery requires a matching approval and preserves STOP. Paper actions cannot control Live. |

The Live bridge checks the registered service path, approved configuration, account read verification, credential revision, risk domain, private operator and current account watch. The native owner supplies an independent credential and opening binding. Before the first grant it must also attest to the original settlement book and its readiness. The review pins the writer instance, recovery epoch and binding. A change requires a new review. An unavailable service leaves balances unknown. When the registered identity still matches, the desktop can show the latest local attempt and its recorded result. Once reconnected it checks unresolved commands against the original owner.

The [read projection](../../desktop/bridge/funding_view.py) computes permitted actions before displaying protection labels. Only an explicit null account policy or a complete loss-limit map without the strategy establishes `configured=false`. Missing evidence remains unverified. Expired valuations, restrictions and latched protection retain distinct meanings.

## Side effects and receipts

1. `funding_view` and `funding_status` read evidence without starting a service, executing a command again or changing the ledger.
2. `funding_preview` saves the original private plan and may perform a time-limited Paper preflight. It moves no funds and starts no strategy. The review lasts at most 120 seconds, or 60 for a one-time exit. Earlier applicable expiry times shorten it.
3. `funding_confirm` takes the original reference and digest within the same account scope. The bridge rechecks authority, identity, expiry and relevant terms. The renderer cannot replace the amount. Before dispatch the bridge exclusively creates and flushes the attempt file. The original Service remains the sole economic writer.
4. The lane's `.desktop-funding/` directory holds the review, attempt and compact result under the same `desk-` identifier. A competing confirmation or a lost reply leads to lookup by that identifier. A torn attempt never authorizes resubmission. Pending or unknown results require reconciliation. A durable command, worker readiness, an execution decision and a venue fill are separate facts.

## Trade-offs and verification

A second desktop ledger would split ownership. Automatic retry after a timeout could repeat a side effect. Keeping the original plan costs local storage and can leave a command unresolved if evidence is incomplete. Preserve these records during recovery.

[Bridge tests](../../desktop/bridge/tests/test_funding_bridge.py) exercise concurrent confirmation, changed scope, expiry, all eight personal Live principal actions, read-only fallback and a lost reply across a disconnect. [Paper tests](../../desktop/bridge/tests/test_funding_paper.py) check execution identity, approvals and preflight reuse. [View tests](../../desktop/bridge/tests/test_funding_view.py) distinguish absent policies from missing evidence. These checks use isolated fixtures. They do not establish production account or venue behavior. Revisit this decision before enabling Live strategy execution, delegated authority, new venues or automatic retries.
