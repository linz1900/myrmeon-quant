# ADR 0213 · Separate offline installation from writer shutdown

Accepted for Windows operator tooling. [Shared recovery](0212-shared-recovery.md) does not grant permission to retire an old writer. An inherited maintenance STOP can match the economic event while lacking the current boot identity. A blocked old executable cannot adopt a new drain protocol in memory.

## Decision

Preserve the refusal and the original STOP. An explicitly authorized session end may leave no drain receipt. For this legacy case, [prepare](../../tools/prepare_maintenance_handoff.ps1) compares a live status response from the original installation to the local record and captures the stopped writer, replay prefix, unresolved orders and holds in the user's private directory. It checks the original executable paths. No credential files or database contents are copied. Registration at login is a separate operator action.

[Apply](../../tools/maintenance_handoff.ps1) rejects changes to the approved inputs, STOP, recovery record, orders or reserves. It requires the original installation to be offline and delegates publication to the archive's unmodified installer with its existing selection lock, history and smoke checks. Recheck the evidence before changing the desktop shortcut. Keep the old slot. A post-install failure can leave a new selected slot with an unchanged shortcut. Inspect the selection before retrying.

## Consequences

This transfers program selection only. It creates no shutdown event or replacement writer and conveys no authority to resume. It does not independently query PostgreSQL or the venue. The next writer still needs normal recovery. A user session ending cannot establish that the venue has no further reports. See [operations](../lane-operations.md) and [validation](../../VALIDATION-2.5.0.md).
