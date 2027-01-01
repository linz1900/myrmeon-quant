# ADR 0228. Exit review and desktop task identity

Status: accepted for the 2.5.1 candidate.

## Context

[ADR 0227](0227-order-review-and-release.md) scoped first-write review for placements. A pending exit could still lose its attempt when an independent delivery advanced account evidence. The desktop also displays operations for which the underlying object may change during review.

## Decision

Bind a delayed exit to the original order, owner, exit group and attempt, durable journal coverage, authorization generation and worker lease when applicable. Review the installed reservation, remaining exposure, deadline, relevant market and risk constraints before handoff and at first write. An unrelated delivery is insufficient to abandon the exit. Keep STOP, invalid authority and material dependency changes effective. Use the existing gateway and writer fences.

The pending journal queue retains each admitted exit until its own durable prefix or deadline. Only the same owner sees that pending exit as a reason to wait. Maintenance can close an expired item before handoff even if the journal stops advancing. It cannot dispatch a new order. A whole-service shutdown still accounts for every pending item.

A counted delivery must be fully applied before a writer can use a later prefix. Recheck existing placement dependencies for a bound ordinary acknowledgement or an exact replay of an installed fill with no economic change. A trade identifier alone cannot establish this. Unclassified reports, new fills, failed application and changed economic inputs retain conservative handling. Scope operator restriction, attempt and group edits to the affected owner. A reduction against independently covered resources needs the original capital lease and a durable drain. Neither an unknown sibling order nor a partial account view grants trading permission.

Only a verified cancellation refusal with an open remainder and current eligibility can enable a fresh review. Consume the confirmation once. Use the original request ID for withdrawals and show a limited projection of the recorded terms. Preserve recovery review when a service restarts.

For public capture the desktop supplies the reviewed capture ID on stop. Compare it under the same stream lock used for commands, including pending changes. Other observers remain independent. Existing clients without that optional field retain their prior behavior. Use verified source bindings for prediction outcomes. Keep library times, completeness and eligibility separate.

## Public archive follow-up

A public recording can outlive its Reader. The desktop addresses a completed recording using its lane key, capture ID and lifecycle revision. Moving to Trash and restoring update a local sidecar without rewriting the sealed data. The subscription SDK revalidates the exact archive and current use under the stream command lock. Permanent removal is available only for a reviewed item already in Trash. Keep trade journals, legacy Reader roots, unrelated streams and independent imports outside this operation. No new Agent grant is created.

## Consequences

The desktop must not derive a new permission from a status, an archive or a supported market. A stale action can require a new explicit choice. Legacy rows without terms or timing evidence remain incomplete. The changes introduce no account-wide lock or new trading grant.
