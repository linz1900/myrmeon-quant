# ADR 0152 · One simultaneous covered PAPER owner per Windows host and pool

Accepted 29 December 2026. Extends [ADR 0122](0122-covered-paper-pause.md).

## Decision

The original lock file is relative to the executable. Two different directories can each grant an exclusive lock for the same simulated funds. In the controlled Windows Service, [claim the same pool](../../native/myrmeon-runtime/src/service/covered_paper.rs) in the global kernel namespace after verifying the pinned PAPER header and taking both local locks. Use the existing digest of the venue and wallet pair. The source alias, quote, program, review, process and installation directory cannot create an additional pool.

The [platform function](../../native/myrmeon-platform/src/proc.rs) uses the lifetime of a non-inheritable named mutex handle. Only creation of a new name succeeds. A prior object or any OS error refuses entry before Worker launch or publication. Retain the handle while paused in process. Closing it does not authorize an automatic restart. The original header, boundary chain, paused Worker proof and approvals still govern continuation.

## Alternatives and limits

A lock under a temporary directory would still depend on launch settings. A database lock alone would miss local file owners. The old file locks remain in place for older executables in the same directory. Older executables elsewhere do not participate. Use matching builds for all contenders. A conflicting name can prevent progress. This is a concurrency guard for an exact synthetic venue and wallet, with no claim of durable ownership after exit, cross-host exclusion, mapping undisclosed account aliases, or native account protection. Other operating systems retain directory scope. Revisit when an authenticated custody registry can mediate every writer.

[Process comparison](../../../plans/2.5.0/evidence/engine/pool-writers.md)

[ADR-0160](0160-registered-paper-pools.md) adds optional registration and retained wallet progress for controlled installations. The original simultaneous lock remains in use.
