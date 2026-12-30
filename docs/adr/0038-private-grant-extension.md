# ADR 0038 · Private grant extension and position takeover

26 December 2026 · Accepted for private development · New writes and replay superseded by [ADR 0039](0039-grant-confirmation-replay.md)

This decision updates the entry restriction and event format in [ADR 0035](0035-grant-deadline-and-revision.md). [ADR 0037](0037-position-takeover-review.md) continues to apply to replacements.

## Decision

A private desk may keep the same generation when its only requested change is a later finite deadline. The desktop first validates all terms against the current grant. Identical terms produce a local review and no command. An earlier future deadline, a changed budget or a confirmed expired grant goes through replacement review. A missing deadline proof never converts an extension into a replacement. A previously attempted operation keeps its original identity and request.

The [owner](../../native/myrmeon-runtime/src/service/capital/extension.rs) returns a private review only for a confirmed, eligible desk. Its grant digest lets the bridge verify the exact displayed terms. A separate digest binds the domain, authorization generation and complete prior grant including principal, credential, generation, limits, instruments, Tasks and prior deadline. Unrelated account turnover does not enter the review. The [operator](../../native/myrmeon-runtime/src/credentials/capital/extension.rs) checks a fresh owner projection and command ID before storing one exact approval under the catalogue lock. The existing review store holds no replacement generation or batch reservation for this command. Service verifies this approval again and rechecks current authority. Scoped capabilities, ordinary capital input, Paper approval and controlled witness files cannot authorize an extension.

The accepted event changes no cash, allocation, contract term, lease or STOP. The owner samples its contract clock at application and before a matching durable ACK. A received prefix alone cannot extend authority. During a pending request the original deadline applies. Maintenance retains a due expiry behind the extension even when the regular outbox has no headroom. Once durable, that expiry prevents revival after clock correction and replay. A receipt proves the original decision. Check current authority separately.

## Receipts and ordered steps

New `myrmeon-grant-extension/2` events and receipts include the exact command, empty credits and the financial revisions on each side of the transition. The [reader](../../native/myrmeon-core/src/core_grant_extension.rs) recomputes the effect on replay. The review digest keeps the original version 1 domain. Version 1 history retains its original effect with no invented revision evidence. Older readers must stay fenced after new events.

For a position takeover, a short active term uses the same extension. The combined review separately pins the current grant, unclosed contracts and original inventory revision. Busy source or destination books cannot rely on a deadline change to close their contracts. The [bridge](../../desktop/bridge/contract_funding.py) checks the reviewed inputs before the first attempt. Transfer requires an exact durable receipt whose prior revision matches the reviewed inventory and whose resulting revision matches the current owner. Transfer and activation keep separate approvals. Failure at a later step leaves earlier durable steps in place. A missing reply keeps the original attempt available for lookup without issuing a second write. After a posting, the next account observation may lag the durable receipt. Preserve the original pending operation while evidence refreshes. A saved transfer preview can still be unattempted. On a stale revision, compete for the same exclusive attempt file to record that no submission will occur. An existing or torn attempt file requires original-ID observation instead.

## Limits and reconsideration

The Journal can establish a durable accepted extension without a durable subsequent expiry. Replay of that prefix applies the new term. An in-memory observation alone cannot prove the prior deadline lapsed across process loss. Qualify this cut and the owner clock before release. A lost replacement refusal can still leave a reservation blocked. An absent receipt does not prove rejection. Reconsider the protocol if durable evidence of the owner's observation is required at the same commit as consent. See [validation and open work](../../../plans/2.5.0/evidence/phase4/authority.md).
