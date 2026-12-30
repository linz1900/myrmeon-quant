# ADR 0189 · Keep accepted obligations visible across wallet checks and recovery


Accepted 29 December 2026. Extends [ADR 0159](0159-queued-capital-risk.md) and [ADR 0181](0181-paper-risk-veto-replay.md).

## Problem

A strategy may have a committed reservation before the order installation appears in the durable prefix. Replaying that prefix can leave no client order to compare with an empty venue export. A second strategy must not gain credit for that absence. A related accounting boundary exists when a closing PAPER purchase reports zero fee while a separate quote obligation is pending or has already been charged.

## Decision

[Recovery](../../native/myrmeon-runtime/src/recovery.rs) requires zero accepted orders awaiting installation for a complete result. Keep the order reservation, include `PENDING_ORDER_INSTALL` in the discrepancies and withhold local order coverage. Keep the independent account-history result separate. An installed order with no known disposition still needs evidence. One proven refusal releases only its own reservation. A matching wallet or another owner's terminal is insufficient. There is no automatic resend, release or replacement installation.

The [resource projection](../../native/myrmeon-runtime/src/account_watch.rs) includes the separate quote hold or the charge on the matching closing execution of a PAPER Spot buy. Use the original order and native fill identity from [Core](../../native/myrmeon-core/src/paper_quote_fee.rs). A principal reflected in a balance cut does not cover a pending fee. A local posting against that original cut counts the actual charge once. A later matching observation can reflect the paid amount. Leave the primary fill, ledger and original fee record intact. The writer excludes its own reservation and still counts every other obligation on the asset.

## Compatibility and evidence

The decision changes neither serialized economic events nor approvals. Earlier incomplete prefixes may now report a blocked recovery. The observer and writer rendezvous in the disposable test owner are compiled only for tests with `paper-fee-fixtures`. They receive quantities from a local observer and cannot grant authority. See [paired wallet verification](../../../plans/2.5.0/evidence/engine/paired-writer.md). The shared pause still requires its existing sibling conditions. This decision does not enable simultaneous resume.
