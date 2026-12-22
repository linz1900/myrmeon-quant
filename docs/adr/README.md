# Architecture decision records

**English** · [简体中文](README_CN.md)

Records 0001–0006 were reconstructed on 2026-12-20 from code, commits and tests. Numbers identify decisions without implying chronological order. Scope and exclusions form part of each decision.

| ID | Decision | Question |
|---|---|---|
| ADR-0001 | [Fixed-point precision](0001-fixed-point-precision.md) | Why eight decimals, and which instrument checks remain open? |
| ADR-0002 | [Account ledger](0002-unified-account-ledger.md) | How can manual and strategy trading share funds while retaining ownership? |
| ADR-0003 | [Retiring the pool switch](0003-retire-capital-management.md) | What should new configurations omit and what must survive migration? |
| ADR-0004 | [Journal and recovery](0004-journal-as-economic-evidence.md) | Which facts are durable and what does a checkpoint restore? |
| ADR-0005 | [Spot FIFO](0005-fifo-execution-order.md) | When can a late fill change lot order safely? |
| ADR-0006 | [Zero equity](0006-zero-equity-valuation.md) | How do loss, drawdown and obligations survive an exit? |
| ADR-0007 | [Desktop funding reviews](0007-desktop-funding-reviews.md) | Which service may act and how does the desktop reconcile a lost reply? |
| ADR-0008 | [Paper capital approvals](0008-paper-capital-approvals.md) | How can a funded simulation use the existing operator and Journal without inheriting Live or prepared execution authority? |
| ADR-0009 | [Forward recovery after LIVE principal writes](0009-ledger-forward-recovery.md) | How do we recover when an older release cannot replay new economic events? |
| ADR-0010 | [Prediction principal and active contract budgets](0010-prediction-principal.md) | How do prediction books share the ledger and when may principal increase? |
| ADR-0011 | [Owner control of loss limits](0011-owner-loss-controls.md) | How can an owner edit limits and resume separately without expanding delegation? |
| ADR-0012 | [Dynamic strategy cancellation and order ownership](0012-desk-cancellation.md) | How can an existing order be cancelled without restoring trading authority? |
| ADR-0013 | [Archive an unused Polymarket service](0013-polymarket-handoff.md) | How can one wallet start fresh without reusing old authority? |
| ADR-0014 | [On-demand historical performance](0014-status-history.md) | How can routine status reads avoid walking order history? |
| ADR-0015 | [Emergency dispatch](0015-risk-journal.md) | How can cancellation and reduction survive a database outage? |
| ADR-0016 | [Initial strategy funding](0016-contract-funding.md) | How does one confirmation cover separate durable operations? |
| ADR-0017 | [Order inputs and recovery](0017-order-inputs.md) | When does an order need a quote and what survives a disconnect? |
| ADR-0018 | [Market fee ownership](0018-market-fees.md) | Who supplies the fee basis? |
| ADR-0019 | [Account order history](0019-account-activity.md) | How do orders share a stable chronological view? |
| ADR-0020 | [Cash contracts and external workers](0020-cash-worker.md) | How do a selected worker, market and reservation reach the gateway? |
| ADR-0021 | [Recovering a candidate switch](0021-candidate-maintenance.md) | How can a reviewed switch resume without rewriting the STOP? |

## Maintaining the record

Use the next available number for changes to ownership, durable formats, recovery, authority or other costly decisions. Explain the problem, decision, scope, alternatives, trade-offs, verification and conditions for reconsideration. Cite source files, test names or commits.

Mark proposals as proposed. On adoption, record the evidence and actual scope. When replacing a decision, link the old and new records in both directions and preserve the original context. Record routine fixes in the development log and defect register.

[Architecture](../../ARCHITECTURE.md) · [Roadmap](../../ROADMAP.md) · [Testing](../../TESTING.md) · [2.3.1 validation](../../VALIDATION-2.3.1.md)
