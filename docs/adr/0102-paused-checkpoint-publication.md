# ADR 0102 · Bind a paused PAPER checkpoint before its first acknowledgement

28 December 2026 · Accepted for the existing paused PAPER profile. Extends [first placement review](0088-shared-paper-first-placement.md). The [isolated receipt receiver](0101-witnessed-paper-refusal.md) remains separate.

## Why the order matters

A file may represent a valid Worker state while the Service has no persisted record of the account snapshot it consumed. A successful reply or its retry could let the Worker finish the barrier during that gap. A delayed verification for the same session and generation could also have started before the account and replay report were available.

## Decision

The [Service supervisor](../../native/myrmeon-runtime/src/service.rs) installs a paused candidate in `AwaitingReady`. After the current owner accepts the ready message it binds the paused account and requests the report. No checkpoint may enter verification or receive a successful duplicate reply before that report. On return, match the verifier's actual request to the single pending request. Compare the live account, input cursor, accepted cursor, state digest, clean flag and decision anchor before advancing the watermark. Fail the barrier on disagreement. Same-Service replacement starts at the report step. Ordinary checkpoints require no paused account.

File verification alone can advance the internal watermark. For a paused owner, keep the success reply out of both the writer and the retry slot. The [resume manager](../../native/myrmeon-runtime/src/paper_resume.rs) first saves the existing `resume_verified` record with the economic prefix and event ID, account, session, file digest, generation and distinct input and accepted cursors. The installed row remains `RESUMING_PAUSE` on disk. [Reread the exact image](../../native/myrmeon-runtime/src/worker_checkpoint.rs), repeat the existing authority and liveness checks and require the same unfenced supervisor. Only then queue a success reply, arm retries and proceed to the separate gateway and activation checks. Enqueue success does not prove socket delivery or confer trading permission.

Death after storage leaves a stopped owner with a spent approval pair. A retried command can return the original launch reply. It cannot replace a genuine new pause. Keep the existing file formats, historical economics and first-write gates.

## Controlled observation

A [bounded Journal window](../../native/myrmeon-runtime/src/recovery/overlap.rs) compares the entire ordered risk-domain prefix from a sealed pause with concurrent observations. The two ends must match their exact epoch, sequence and event identities. Equal positions require equal full events. Reordering, omissions, mismatches or overflow invalidate the window. The owner continues processing independent of the reader. Only the [test adapter](../../native/myrmeon-runtime/src/paper_overlap.rs) joins this window to a particular four-row history, a parent commitment and a single account refresh. It can veto a test handoff and cannot grant one.

## Consequences

The final reread uses bounded memory and synchronous file I/O. It samples the image at that point. It cannot prevent a later file replacement and has no maximum-size latency qualification. This experiment covers a snapshot strategy. A subscribed Worker needs its own durable economic cursor and replayable transition for each eligible callback. Do not map an accepted decision, delivered receipt or market input to such a cursor. See [evidence and remaining cases](../../../plans/2.5.0/evidence/engine/overlap.md).
