# ADR 0068 · Resume one managed PAPER installation with stopped siblings

Accepted for private development on 27 December 2026. Extends [ADR 0061](0061-paused-paper-authorization.md) with a separate opt-in protocol. The original exclusive protocol remains unchanged.

[ADR 0071](0071-shared-paper-pending-ioc.md) adds an opt-in version 3 for one pending Spot IOC under a separate settlement proof. It preserves the version 2 open-order rejection.

[ADR 0190](0190-unsent-shared-pause.md) adds a separate proof for a version 2 pause when all orders were rejected for risk before transport.

## Problem

A restart normally bounds a whole Gateway. An installation's historical approval, a clean exit or a new management name cannot grant partial access. Scoped release can remove a tag from the active restriction set while its original STOP must still protect the next owner. An independently balanced account and a valid market journal prefix can also coexist with a missing terminal.

## Decision

Use the existing ordinary loopback Spot PAPER lane with a deterministic managed Worker, the local simulator, a private Journal and one positive quote allocation per managed name. All names must be installed and match the allocation set. Reject outstanding orders, unsettled or external obligations, single executions, desk funding and unsupported Worker programs. The new path is limited to one paused target. Every other installation must already have a matching, durably acknowledged, completed scoped STOP. Existing STOP does not create pause intent.

1. The [version 2 pause](../../native/myrmeon-runtime/src/paper_pause.rs) seals the allocations, other installations' registry digests and stop commands. Verify the [sibling files](../../native/myrmeon-runtime/src/paper_shared.rs) from the managed directories, including final proof, actual checkpoint and receipt identity. A retained successful final STOP on the first owner must agree with the saved evidence. A later owner uses the saved proof.
2. Require two complete process replacements, an independent account witness and a verified prior epoch end. The [recovery check](../../native/myrmeon-runtime/src/recovery.rs) compares the terminal set against the original accepted order references and replayed Core before applying corrections. Compare client and venue IDs, account, product, ownership, status, quantity and final execution details. Reject missing or duplicate identities and unsupported archived orders. Account reconciliation remains separately observable.
3. A [version 2 resume](../../native/myrmeon-runtime/src/paper_resume.rs) binds the pause, installation, writer, account witness, epoch, stream and generation transition. The Worker operation `resume_paused_strategy` and Gateway operation `resume_shared_paper_strategy` have different references, actions and scopes. Both approvals cover the same request, deadline authority, domain and expiration. Persist both uses and one launch receipt before starting the candidate. A missing approval, later STOP or invalidated file prevents release. Both approvals can come from one operator. This is separate consent for two actions, with no two-person guarantee.
4. At handoff the [Gateway](../../native/myrmeon-runtime/src/gateway.rs) compares startup, target and sibling fences under the writer lock. Retain a single strategy, generation, lease and approval binding. Prevent another lifecycle launch in that epoch. Recheck the first proposal against the verified checkpoint, head, new input, two approvals and sibling evidence. Normal STOP remains available. [Service persistence](../../native/myrmeon-runtime/src/service.rs) maintains a separate restart set from the local revocations so another STOP cannot drop a process-only release from the next owner's protection.

## Alternatives and compatibility

Reopening the whole Gateway would allow unrelated work. Counting one terminal per strategy fails for multiple orders and idle books. Requiring a new account balance alone misses offsetting history. Earlier pause records cannot opt into the shared protocol. Omitted approval use flags remain compatible. A present flag must be boolean false and an approver must have a nonblank permitted identity. No LIVE permission, desktop flow or general restart delegation is introduced.

## Verification and revisit conditions

Use the [controlled process checks](../../../plans/2.5.0/evidence/phase5/worker-checkpoint.md#shared-paper-restart-with-two-approvals) and [test instructions](../../TESTING.md#shared-paper-and-simultaneous-orders). Revisit before supporting active siblings, archived history, overlapping open orders, another resume cycle, external callbacks or any nonlocal authority. Preserve the independent account, terminal, durable fence and first-decision controls.
