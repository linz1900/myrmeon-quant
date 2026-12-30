# ADR 0169 · Verify historical inputs against the independently pinned stopped copy

Accepted for local controlled rehearsals on 29 December 2026. Extends [ADR 0167](0167-closed-copy.md) and complements [ADR 0168](0168-offline-rebuild.md).

## Context

A retained digest alone cannot establish that the dependencies of an earlier run are still readable. The control comparison verifies the stopped economic history but previously had no way to check the files named by the outside references. Reusing the current registry or schedule could silently substitute a different definition.

## Decision

At original capture the [private writer](../../tools/closed_archive.py) takes supplied bytes and creates a new content-addressed directory. It writes the stopped copy last. Its owner must retain the original copy digest independently. Preserve the existing closed-copy schema. The `run_manifest` digest now has a defined archive representation for this separate reader.

The [archive reader](../../native/myrmeon-runtime/src/bin/myrmeon-control/archive.rs) first verifies the pinned copy with the native stopped reader. Then it checks all five frontier files, historical builds, model definitions, exact configuration and opening, schedules, rule revisions, supplied strategy artifacts and original market cuts. For each recorded proposal require the strategy version, cut, trigger scope, run, mode and schedule to agree. The event stream identity in domain event version 2 is the configured risk domain. Keep the display domain distinct.

The reader takes an explicit local directory and accepts only lowercase digest names within it. It does not execute archived programs, connect to a Service, rewrite a checkpoint or grant order authority. Returning counts and digests limits disclosure.

## Trade-offs and limits

An inventory adds archival I/O and requires immutable source custody. An ordinary closed-copy comparison remains usable for legacy references, with no archive verification claim. Missing historical inputs cannot be filled in from the current installation. No writer behavior changes. This version covers one execution scope and one artifact per strategy. Proving capture provenance, interpreting every external record, reproducing a strategy decision, changing strategy versions within one stream and verifying automatic publication require separate work. Revisit with a reviewed multi-scope historical reader. See [procedure](../closed-copy.md) and [measured evidence](../../../plans/2.5.0/evidence/engine/closed-copy.md).
