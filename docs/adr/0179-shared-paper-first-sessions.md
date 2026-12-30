# ADR 0179 · Bind the first shared PAPER write to the resumed sessions

Accepted 29 December 2026. Extends [the zero-byte review](0128-shared-zero-prefix.md) under RV5 and X-M6.

## Problem

The Service checks the Worker and execution Reader at release and before accepting the first placement, including a placement after a no-order decision. Either connection can close after that check. Ingress marks a closed session before it queues the disconnect. The writer could reach the first transport byte while the owner still had that event in its queue. The original lease and approvals could all remain current.

## Decision

When [preparing a shared PAPER release](../../native/myrmeon-runtime/src/paper_shared.rs), capture the existing close indicators of the verified Worker and the execution Reader from the approved head. Use the original connection objects even if a new process has the same strategy or instrument. The [Gateway](../../native/myrmeon-runtime/src/gateway.rs) checks both under the writer lock before clearing the pause and as part of its existing authority check at the write boundary. No disk access or wait was added to this critical section.

A close observed before the first positive placement write invalidates that shared review. A later session cannot clear an earlier connection's close indicator. Keep the review after a zero-byte result or a would-block retry. Preserve the original positive-byte handling and any uncertainty about delivery if the connection fails later. Keep the sibling stopped. No new approval, wire protocol, recovery image field or automatic restart path.

## Limits

The two flags record an observed disconnection. They cannot detect a silent failure before ingress notices it. The check bounds the interval up to the final in-lock observation and cannot retract a write already in progress. Ordinary Live authority, simulation outside shared PAPER and the existing post-write session lifecycle are unchanged. See the [writer and process evidence](../../../plans/2.5.0/evidence/engine/first-session-review.md).
