# ADR-0011 · Owner control of loss limits

2026-12-21 · Adopted in isolated candidate source. No installation or publication.

Tree 6ad9c8a applied delegated tightening to owners of funded strategies and omitted editing in the LIVE funding page. Removing form checks alone would still leave the native rejection.

For verified Binance Spot and Polymarket cash accounts, the owner may set, raise, lower or disable daily loss and drawdown limits individually on the account, Manual or a strategy book. Existing triggers survive edits. Resume requires separate confirmation.

The existing operator, ownership, revision, journal and receipt checks remain in force. LIVE strategy commands bind the funding grant ID, current generation and financial revision. Policy edits need no unexpired funding grant and cannot restore revoked authority, move funds or send orders. Delegated selections keep their existing scope and tightening constraints.

A parallel policy table or lock would duplicate versioning, replay and command identity. Revisit the binding if shared ownership or day-boundary attestation changes.

The desktop requires a connected, verified owner service and current account evidence. Pending operations, reconciliation conflicts, missing valuations or a missing daily basis can still block actions. There is no new basis attestation form. Global STOP remains independent.

[ADR-0007](0007-desktop-funding-reviews.md) · [Rust](../../native/myrmeon-runtime/src/service/protection/loss.rs) · [Python](../../desktop/bridge/funding_risk.py) · [Validation](../../VALIDATION-2.3.1.md)
