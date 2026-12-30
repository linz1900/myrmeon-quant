# ADR 0128 · Keep the first shared write under review

28 December 2026 · Accepted for shared PAPER · Extends [ADR 0126](0126-shared-write-review.md)

## Problem

An opening hold left the [Service](../../native/myrmeon-runtime/src/paper_resume.rs) responsible for reviewing the first placement. An opening placement could release that responsibility before the writer returned. An attempt with zero bytes consumes an order identity, even when the position and both approvals remain intact. A later proposal must still pass the candidate checkpoint and release checks. The order's acceptance and the release of its reservation can have different durable cursors.

## Decision

Keep the shared release after every opening admission. Track the outstanding placement by its decision key and the triggering source sequence. Once the [Core facts](../../native/myrmeon-runtime/src/service.rs) prove every order of that decision unsent, record the Core sequence reached by that transition. A queue refusal and a writer refusal both require actual installation. Another order's evidence cannot move this boundary.

Refuse a competing placement while obligations remain open or the terminal sequence is missing or above the Service's confirmed Journal prefix. A refusal can advance the input position while preserving the last accepted cursor. Never resend the original claim. A fresh placement must pass [the full receipt and checkpoint audit](../../native/myrmeon-runtime/src/paper_deferred.rs), release checks, current book checks and ordinary risk admission. The [Gateway](../../native/myrmeon-runtime/src/gateway.rs) retains its own approval, STOP, generation and sibling checks up to the first positive write. A lost completion after that write remains subject to normal uncertain-order reconciliation.

## Consequences

The new cursor belongs to the current resumed session. It creates no durable authority and makes no old installation eligible. A disconnected or stopped owner cannot acquire an automatic release from an unsent result. Existing approval and historical formats are unchanged. The [process checks](../../../plans/2.5.0/evidence/engine/zero-prefix.md) use an isolated test owner, controlled peers and temporary PostgreSQL.
