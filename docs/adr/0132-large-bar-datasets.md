# ADR 0132 · Publish large Bar datasets atomically

28 December 2026 · Accepted for private research · Extends [ADR 0131](0131-source-retention.md)

## Problem

A library entry must identify the entire source and the exact conversion that was checked. An interrupted writer must not expose an apparently complete prefix. Nanosecond visibility also has to survive clients that treat JSON numbers as binary64.

## Decision

Retain one exact CSV and one original receipt per explicit import. Bind the byte count, header and each source slice to the receipt. The raw index records the first row, row count, file offset, length and SHA-256 over the original header plus that slice. Avoid assigning identities to separate pieces of a single source.

Use the same [offline conversion](../../tools/research/myrmeon_datasets.py) for checking and registering. Validate every group with native Replay. Include the preceding Bar once for validation at group boundaries. Pin the active input revision, original, mapping, Replay executable, normalized stream, quality and page indexes. Save one JSON Lines projection in content storage only when the complete validation digest agrees. Insert the receipt, its searchable fields and its first revision in one [SQLite transaction](../../tools/research/myrmeon_data_catalog.py). Check parent visibility and revision inside the transaction and check research access again before committing.

An Agent asks for rows at an explicit visibility cutoff. Use decimal strings on the MCP wire for nanoseconds and book counters. Do not return a next offset unless another visible row exists. Check the mapping, relevant original and projected slices before returning a page. Capability queries, full SDK studies and restoration check the complete archive objects. Original field inspection remains a separate research operation and does not enforce a historical cutoff.

## Consequences

The archive can contain unpublished objects after an interruption. A caller may validate the original again and reuse identical bytes. Search and the desktop expose only committed receipts. Hiding a registration does not erase shared bytes. The retained source and its projection have independent visibility after registration.

Index size grows with the page count. Registration needs temporary disk space for the complete projection. The two validation passes trade conversion time for detection of changes between review and publication. A page check cannot detect damage outside the sections it reads. The server does not establish vendor identity, licensing, actual release times or correct units from the bytes alone. This decision covers local Bar CSV files. It grants no order authority. See the [process tests and scope](../../../plans/2.5.0/evidence/engine/bar-library.md).
