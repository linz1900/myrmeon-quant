# ADR 0033 · Research results, registration and report revisions

Accepted for private 2.5.0 development on 26 December 2026. Extends [ADR 0031](0031-native-report-identity.md).

## Context

A completed task can have incomplete data. A version tag can be registered again after a rollback. A report with the same name can acquire new contents between two reads. A list position, a version string and an earlier successful call provide insufficient evidence for these decisions.

## Decisions

- Preserve the native task state, raw outcome and tri-state coverage flag. [The ledger](../../mcp/myrmeon_mcp_ledger.py) derives one display verdict. Only a successful task with a complete outcome and explicit Boolean true qualifies as complete. A complete outcome with Boolean false becomes `INCOMPLETE_COVERAGE`. Missing or malformed evidence yields `COVERAGE_UNKNOWN`. Other native outcomes keep their meaning. External experiments keep their authored result. Do not infer a new value for an old stored false flag.
- A generated native summary records the task, original report digest, verdict, raw facts and counts. Verify the viewed identity and verdict on export. It is a derived document. Native result pages still refer to the original report bytes.
- For external Markdown, hash the complete bounded UTF-8 source including any front matter and byte order mark. Copy the displayed body and save the original source. Verify ID and digest on the same read used by the action. Reject replacement and use exclusive creation at the chosen destination. Keep each bad catalog entry separate from usable entries.
- Match an external experiment to the exact report ID and digest before cursor selection. Keep optional ID-only history available to existing MCP consumers. Replay cursor boundaries from the first page when refreshing deep links. Rewind to the nearest nonempty page after removal. This costs extra reads proportional to page depth.
- Use recorded registration time on the exact strategy reference. Accept a validated submission's task creation time as registration evidence, independent of deployment. A catalog entry without evidence remains undated. Compare the entire strategy group before filtering versions or paging groups. A tie at the newest instant or an unknown competing timestamp prevents a latest designation. Reference order only makes display stable.
- Read related reports in the visible strategy view. Filter by direct strategy or linked task before pagination. A pending or failed dependency cannot prove an empty result. Keep navigation out of a failed page available.

## Consequences

The desktop, bridge and host must understand the same revision and coverage fields. Changing a selected source can require reopening its current revision. A stale experiment reference cannot silently switch to a newer file. Visibility refresh reuses an in-flight read. A write after that read began may require another refresh. The complete strategy catalog and report scan remain bounded by practical host resources. Large-catalog performance, native dialogs, clipboard effects and installed upgrades require separate qualification.

See the [development evidence](../../../plans/2.5.0/evidence/phase7/desktop-reports.md).
