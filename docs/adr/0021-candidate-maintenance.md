# ADR 0021 · Recovering a candidate switch

**English** · [简体中文](0021-candidate-maintenance_CN.md)

Accepted for the P1 candidate. Check orders and liabilities before switching a personal service. Use a unique command ID and a reason starting with `maintenance-upgrade-`. Verify durable STOP, closed send gates and owner exit before resuming from the same Journal. Ordinary and emergency stops remain outside maintenance recovery.

A P1 handoff used the literal reason `P1 candidate version switch`. Only for this reason and its P1 command format, the private operator can include the SHA-256 of the canonical STOP record in the existing `RESUME_ACCOUNT` request after user review. The service matches the record, domain, authorization generation and sequence. The durable end event retains the digest for archive verification after a crash. A normal resume without the digest cannot close this STOP. Preserve the original event and archive. Never replay an order.

A Journal with this end event requires a reader that supports this validation. Do not replay it with an older build.
