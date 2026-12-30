# ADR 0057 · Verify the replay boundary before enabling a replacement Worker

Accepted for deterministic managed PAPER on 27 December 2026. Extends [ADR 0056](0056-observed-orders-and-managed-capture.md).

## Decision

A replay report can precede the asynchronous file commit. Making a replacement ready on that report alone opens a window for a proposal or a later state save to overtake verification.

For a deterministic Worker replaced within one Trading Service lifetime, require the durable watermark protocol. The [Service](../../native/myrmeon-runtime/src/service.rs) pins the last accepted decision from its own history. Its [lifecycle manager](../../native/myrmeon-runtime/src/service_lifecycle.rs) asks for verified catch-up at the end of the ordered replay. The report binds the current session, manifest, authorization generation, input and accepted cursors and engine digest. The manager stays in the draining phase while the file is outstanding.

The [Worker](../../native/myrmeon-runtime/src/worker.rs) freezes the exact state and waits up to eight seconds for the matching verification. The Service keeps later numbered inputs in its existing bounded outbox. Priority controls can pass the barrier. The Worker also preserves already queued inputs and their byte charges. No additional unbounded queue, on-disk format or per-decision file wait is required.

The [file verifier](../../native/myrmeon-runtime/src/worker_checkpoint.rs) checks the decoded state, drained pending and receipt identities, decision anchor, policy and both cursors. Only the current owner and outstanding generation may complete verification. Recheck recovery authority, lease, STOP, session and suffix health before advancing the watermark. A failed handoff to the verifier or a terminal timeout closes that attempt. A successful reply must enter the session outbox before readiness and release of queued inputs. The status proof includes the checkpoint generation and file digest.

## Scope and trade-offs

Buffering remains bounded. Exhaustion, a missing file or a missing confirmation can terminate recovery. A queued verification does not establish that the Worker received it or that Core accepted a proposal. Confirm both through subsequent behavior. Use matching Service and Worker binaries for this development check. This decision leaves clean cross-Service restore, capital authority and experimental learning policies unchanged.

[Validation and limits](../../VALIDATION-2.5.0.md#verified-paper-replacement) · [Test procedure](../../TESTING.md#verified-paper-replacement)
