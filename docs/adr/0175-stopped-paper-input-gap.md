# ADR 0175 · Stopped PAPER input gaps


Accepted for the stopped shared PAPER observer. Extends [ADR 0155](0155-detached-paper-refusal.md) and [ADR 0166](0166-worker-suffix-integrity.md).

## Decision

An empty pending map describes only one image. Compare its scope, launch floor, receipt identity and accepted decision to the recovered owner. Compare the Worker input cursor with both durable suffix counters and the actual retained records. Check every retained frame in order without opening the writable store. A verified checkpoint may already have retired all its segments. Missing or inconsistent evidence does not establish coverage.

Report the durable end and its frame digest separately from the Worker's input and Core's last acceptance. Label a receipt key only when the complete final envelope matches. A receipt can predate delivery or a restored image can predate a later consumption. Keep delivery unknown. Never rebuild a proposal, apply a receipt, repair files or issue a lease in this observer. A pending rejection still requires the original identity. An interrupted owner cannot create another pause.

## Consequences

Observation remains bounded to the existing 16 files and 4 MiB inspection budget. A matching end does not prove custody or rule out loss of all independent records. Replacement Workers can legitimately have a different session. A comparison of an idle image never authorizes that session to consume a pending receipt.
