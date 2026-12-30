# ADR 0035 · Grant deadlines and financial revision evidence

26 December 2026 · Accepted for private Core and bridge development · Initial entry restriction and version 1 writes superseded by [ADR 0038](0038-private-grant-extension.md)

[ADR 0039](0039-grant-confirmation-replay.md) supersedes the rule for installing a later deadline from a new extension event alone.

This extends [desktop funding reviews](0007-desktop-funding-reviews.md), [principal controls](0010-prediction-principal.md) and [cash contract authority](0020-cash-worker.md). Existing activation, cancellation and accounting rules still apply.

## Separate consent from the movement of assets

A new AUTHORIZE replaces a grant and retires its contracts. Repeating that action for a time change would destroy existing authority. Binding a pure extension to every balance change also invalidates consent after an unrelated trade. The [classifier](../../native/myrmeon-core/src/grant_diff.rs) requires exact current terms. An identical request emits nothing. Only an increase of a finite deadline can use the [extension path](../../native/myrmeon-core/src/core_grant_extension.rs). Shortening and changes to identity, limits, scope or Tasks require a separate review.

The owner must authenticate consent for the full command including the requested expiry. Core separately checks the principal and credential, domain, grant reference, authorization generation, exact prior terms and deadline, current authority time, STOP, pending state and unresolved obligations. The command ID and digest identify retries. A fill does not itself invalidate the review. The event advances the financial revision so ordinary financial actions still require current evidence.

The dedicated `myrmeon-grant-extension/1` event orders the decision at owner submission. The later term becomes visible on a matching durable ACK or verified replay. No new money, Task, contract lifetime, Worker activation or release follows. The old deadline still binds a pending request. An observed expiry records the pending command and event identity, closes the generation and preserves that closure through a late ACK and replay. A later STOP remains active. The ACK carries no clock. Without a recorded expiry, replay uses the accepted event time. Runtime must independently observe deadlines and protect the clock before this command can be exposed. The ordinary capital parser rejects the extension.

## Transfer after authorization

New AUTHORIZE events use `myrmeon-capital-authorization/1`. The owner records integer `financial_revision_before` and `financial_revision_after` in the receipt effect. Replay recomputes both from the economic transition. Current authorization replay uses the strict admission decoder. Only management version 6 history retains the legacy turnover exception. That history keeps its original bytes and lacks revision evidence. Other management commands keep their existing schema. Older readers must remain fenced after the new events.

The bridge asks STATUS for the exact reviewed command. Prior revision, actual receipt and current source balance must agree before a new position transfer review. Missing or contradictory evidence blocks a new transfer. A recorded attempt keeps its existing review and recovery path. Arithmetic prediction and treating an unknown attempt as unsent are unsafe. Review this decision if the journal gains a different authority clock or an atomic multi-command protocol.

[ADR 0037](0037-position-takeover-review.md) adds a precondition at the owner commit point for a position takeover. See the [controlled evidence and open boundaries](../../../plans/2.5.0/evidence/phase4/authority.md).
