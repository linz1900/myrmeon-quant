# ADR 0037 · Contract impact at position takeover

26 December 2026 · Private development · Extends [0016](0016-contract-funding.md) and [0035](0035-grant-deadline-and-revision.md)

## Risk

A position takeover may need a replacement grant. The replacement can retire a contract before a transfer is attempted. A later rejection of the transfer cannot undo that retirement. A preview and an immediate bridge recheck leave an interval in which a different contract can become subject to retirement.

## Decision

The desktop lists each affected strategy, contract and generation, identifies the grant transition and warns about a failed transfer. Before the first attempt it rechecks the reviewed grant and the exact set of unclosed contracts. The [desktop command builder](../../desktop/bridge/funding_actions.py) binds the result as `reviewed_replacement_digest` in AUTHORIZE. Only the internal position takeover flow supplies this review context.

The canonical object uses schema `myrmeon-desk-replacement/1`, an integer `financial_revision` and an `impact` object. Impact contains the prior grant digest `grant_sha256`, its `generation`, durable `expired` flag and `contracts` array in strategy order. Each row carries `strategy_id`, `allocation_id`, `contract_id`, `generation` and `expires_at_ms`. Only the durable closure watermark can exclude a matching contract. The absence of a Worker and the passage of wall time are insufficient evidence. This scope matches the retirement that a replacement actually performs.

The [Core projection](../../native/myrmeon-core/src/core_grant_replacement.rs) recomputes the digest inside the sole owner's staging step, before mutating the grant or posting a journal event. Preflight and replay use the same check. A valid prior receipt can still be read after state advances. The digest is part of the command and its receipt. It adds no grant terms, transfer permission or Worker authority. Concurrent financial changes can invalidate a replacement. [ADR 0038](0038-private-grant-extension.md) applies the unrelated-fill exception only to a deadline extension. The combined takeover still checks financial evidence.

## Operator review and interrupted replies

Before reserving a previously unseen generation, the native operator compares the reviewed digest to the authoritative STATUS for that command ID. A missing or changed digest refuses the request before registration. Exact historical requests retain their original lookup path. This early check reduces stale reservations. The final Core comparison still owns the posting decision.

The operator catalogue and Core journal commit separately. A change after operator verification can leave a reserved generation even though Core rejects the replacement. A saved rejection can qualify for the existing retirement process after the proposed expiry. A lost reply can leave the result unknown even then. Neither absence from a later grant nor a timeout is evidence that an older request can safely be replaced. Keep the generation restricted until a definitive outcome or a verified recovery procedure is available.

## Compatibility and trade-offs

A canonical lowercase digest is valid only on a replacement desk authorization. Legacy management version 6 never accepts it. Commands with no digest keep their existing semantics. A new takeover review cannot silently remove the field. Older readers and operators that do not recognize the command must stay fenced. Rust callers constructing `CapitalCommand` literals must now specify the optional field. The existing activation, funding and direct authorization policies remain in force.

This binds the decision to the specific effects that were reviewed. Checking only a revision would miss equal-revision contracts on different recovered states. Making transfer and activation part of one operation would require a different recovery protocol. Reconsider when a durable multi-stage operation is introduced or non-continuous contracts gain a reviewed takeover path. See [validation and limitations](../../../plans/2.5.0/evidence/phase4/authority.md).
