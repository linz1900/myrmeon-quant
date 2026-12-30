# ADR 0065 · Select whole Windows builds and pin installed callers

Accepted for 2.5.0 development on 27 December 2026. Applies to local Windows installations using the versioned helper. Qualification of the full deployment remains open.

## Reason

Updating one file at a time could leave Python and native components from different releases in one directory. Reusing a version and tag could destroy a working rollback source before a failed smoke test. A running desktop can create another bridge after selection changes. A status call can run recovery, so the method name alone cannot establish that an old process will only read state.

## Decision

Install a complete candidate in a unique physical slot on the same volume. Version and literal tag describe a logical choice. A generated slot ID distinguishes successive copies, including a same-version replacement. Retain the old directory, validate the package and smoke result, and bind the selected row, installation manifest and pointer to one directory. An old unnumbered directory can remain a distinct entry. Never apply a per-file patch, including a documentation-only subset. The former updater provides comparison only.

Serialize helper invocations for a normalized prefix in one Windows session. Flush and replace individual records, with a pending marker containing the exact prior and proposed metadata. Publish history before the selector. With a pointer change, commit at pointer replacement or removal. Without one, commit at history replacement. Check both saved pairs before resolving a marker. Restore the old history only on the uncommitted side. Reject outside changes, ambiguous identities and unrecognized combinations. Keep the marker on conflict. Remove an uninstalled directory only after deselection. Keep external data outside this transaction.

The desktop holds a Windows read handle on the selected pointer for its lifetime. Installed bridge and MCP calls recheck the physical selection and hold a read handle across ordinary dispatch. This prevents the installer's atomic replacement or deletion while a caller is admitted. Preserve the existing desktop's account discovery and target-checked account STOP during a pending change. The MCP comparator cannot prove continuity of a stale PAPER stop ledger. Require the selected installation for that action. A running stale MCP may return limited reconnect guidance.

## Boundaries and reconsideration

This costs disk space, favors a visible refusal over a partial update and requires old applications to close. Validate actual startup separately. Metadata agreement cannot prove the bridge was launched, all descendants exited, or financial authority moved. The mutex is session-local. External in-place pointer edits, power loss, detached workers and older callers lacking these checks need independent treatment. Keep maintenance and sending closed until their own checks pass. [ADR 0009](0009-ledger-forward-recovery.md) governs economic writes. Selecting an older program does not make its reader compatible and cannot roll back a Journal.

See [installer](../../tools/install_release.ps1), [bridge](../../desktop/bridge/installed_selection.py), [desktop](../../desktop/src-tauri/src/installed_selection.rs), [validation](../../VALIDATION-2.5.0.md) and [migration](../MIGRATION.md). Revisit physical copy retention only after deployed rollback and interrupted startup have been qualified.
