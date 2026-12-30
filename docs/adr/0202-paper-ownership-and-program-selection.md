# ADR 0202 · Separate PAPER identity, program selection and custody

Accepted for private development on 29 December 2026 UTC. Amends [ADR 0191](0191-paper-stream-writers.md) and extends [ADR 0199](0199-local-writer-and-resume-evidence.md) and [ADR 0198](0198-selection-and-owned-files.md).

[ADR 0203](0203-repeated-paper-settlement.md) extends the repeated pause rule to supported acknowledged orders.

## Decision

An exclusive stream cannot prove exclusive use of a client ID prefix in another stream. An executable selection cannot prove a ledger is current. A transferred asset can still carry the original buyer's disputed cost.

1. Keep the [Journal](../../native/myrmeon-runtime/src/journal.rs) session claim. In one local PostgreSQL database also bind the original PAPER account, venue and client namespace to one stream and opening. Retain the assignment across disconnects and check it again before granting a replacement. Reject an ambiguous legacy overlap and preserve old client IDs. The [owner protocol](../../native/myrmeon-runtime/src/journal_paper_namespace.rs) replaces the initial older-peer fallback of ADR 0191. Upgrade both peers together. It adds no per-order database wait, operator approval or automatic range rollover.
2. In [Spot settlement](../../native/myrmeon-core/src/account_observations.rs) follow a disputed native fill through recorded transfers. Preserve the original order, responsibility for residual cost and existing account restrictions. Account for net delivered and consumed base units in [restoration](../../native/myrmeon-core/src/core_desk_capital.rs). Reject missing links and lots masquerading as opening inventory. Equal balances cannot settle a dispute.
3. On a repeat PAPER pause retain the original deployment and most recent verified authorization. Check the consumed references, installation, current writer, generation and immutable prior pause. Keep [Worker sources](../../native/myrmeon-runtime/src/paper_cycle.rs) separate by epoch. A launch receipt cannot establish activation. Preserve the original expiry and any separate gateway review.
4. A patched [Windows writer](../../native/myrmeon-runtime/src/installed_selection.rs) holds the selected program record. [Maintenance](../../tools/install_release.ps1) keeps the outgoing images idle through selection and interruption repair. The Supervisor may rebind one verified prior PAPER component set in memory. Never change original account files, reuse old approval for a new resume, or restore an older economic checkpoint merely because the program reverted. Keep [historical verification](0200-program-boundary.md) separate.

## Consequences and review

This deliberately refuses an unprovable writer in exchange for a safe handoff. Independent namespaces need no coordination across unrelated wallets. No general allocation across unrelated databases, support for arbitrary unpatched older binaries, automatic restart, extra approval at order submission or external account discovery is implied. Reconsider wider use only with authoritative history and a migration reader for the added domain. See [validation](../../VALIDATION-2.5.0.md) and [local handoff tests](../../native/myrmeon-runtime/src/installed_selection_tests.rs).
