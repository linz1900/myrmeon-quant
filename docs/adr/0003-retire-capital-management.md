# ADR 0003 — Retire the capital_management flag from new configurations

**English** · [简体中文](0003-retire-capital-management_CN.md)

**Status** Accepted. The 2.3.1 local candidate retains compatibility with existing approvals. This record is retrospective.

## Context and decision

A single `capital_management` flag cannot identify the operator, funding source, approved strategies or components needed for recovery. Under the [shared account ledger decision](0002-unified-account-ledger.md), the [launcher](../../release/runtime/Myrmeon.py) rejects the field during preparation and new Live approval, even when explicitly set to `false`.

Regenerate the configuration and review `manual_operator`, `funding_source`, `strategy_grants` and `required_components` together. An empty grant list alone cannot identify a personal account.

## Alternatives and trade-offs

Keeping the flag would carry ambiguous account classifications into new approvals. Removing every occurrence could change approved file digests or break ledger recovery. Rejecting the field for new approvals while retaining support for existing ones preserves reconciliation but requires operators to check dependencies during upgrades.

## Compatibility boundaries

- **Approved configurations.** Keep the original bytes and digest while an existing Service, reconciliation or outstanding obligation depends on that approval, whether the field was true, false or absent. Discard duplicates only after confirming they are unreferenced and a trusted original is available. Unused, unreferenced drafts need no retention. Upgrades do not automatically migrate or delete files.
- **Persistent data.** The [core checkpoint](../../native/myrmeon-core/src/core.rs) uses the same key for an object containing economic state. Preserve that object and the Journal's `CAPITAL_MANAGEMENT_INSTALLED` records. Neither grants trading authority.
- **Live authority.** A legacy pool remains bound to its approved `UNALLOCATED` source and delegation scope. Fixed strategies retain their original limits. Personal accounts cannot borrow legacy pool grants. Controlled fixture receipts confer no Live authority.

## Verification and review

Commit `d8fbd5b` retired the launcher switch. Commit `f394ef7` clarified when to retain originals. The [launcher tests](../../tests/launcher_identity.py) check that preparation rejects old drafts before reading private inputs. The [migration preflight](../../tests/migration_preflight.py) covers compatibility with existing approvals.

Reconsider retiring legacy readers only after resolving all dependencies and outstanding obligations and verifying that a replacement can replay historical state under the [upgrade and rollback procedure](../live-account-upgrades.md). Block rollback if the previous build cannot reconstruct later funding events or fills.
