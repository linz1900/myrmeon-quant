# ADR-0198 · Preserve the selected predecessor and user files

Accepted 29 December 2026 for the versioned Windows [helper](../../tools/install_release.ps1). Amends [ADR 0065](0065-windows-selection.md) for rollback and file removal. Publication order, selection recovery and external storage rules still apply.

## Problem

History order can differ from selection order. After selecting A, installing B, rolling back to A and replacing B, the row preceding the replacement is B. Its predecessor in use was A. Also, verifying declared files does not establish ownership of every other file that a user or program has since put in the same directory.

## Decision

Record the selected physical predecessor at installation, including a null value when nothing was selected. Bind each new installation record to its manifest digest. On rollback require that exact earlier record and verify its files before switching. A missing or changed predecessor refuses selection. Only legacy records without either new field retain their previous chronological lookup.

Before uninstall, check the literal slot, installation record, manifest and physical files. Do not traverse reparse points. Preserve additional files. Modified or missing payloads require an explicit forced uninstall, which still preserves changed files. Deselect before removing matching payloads. Recheck each path and digest, process the manifest last and remove only empty directories that held verified files. Report incomplete cleanup separately if it fails after deselection.

## Consequences

The prior selected program can differ from an older copy with the same version and tag. Keep an unavailable predecessor visible as a failed rollback. An old manifest lacks the independent hash stored by newer helpers. Selection history cannot recreate a missing original. Switching programs never reverses economic writes. Follow [forward recovery](0009-ledger-forward-recovery.md).

The [in-memory check](../../../plans/2.5.0/harness/selection_ownership.ps1) exercises record and file decisions. Installation, physical removal, interruption during cleanup and deployed compatibility still need a separate rehearsal.
