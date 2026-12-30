# ADR 0123 · Dated Service and Journal

Accepted for isolated testing on 28 December 2026. Extends [ADR 0122](0122-covered-paper-pause.md).

## Context

The managed simulation had its own durable head. The earlier PostgreSQL comparison started a separate economic client. An equal final balance alone could conceal a different order or two postings of the same obligation.

## Decision

A recording stream captures the transition from the same session that accepts a Worker proposal or posts an obligation. The host records each verified input once. A retained cursor reconstructs the recording locally without a new Worker or an append. At most 128 inputs are eligible.

Use a separate controlled Service option and the existing private Journal test listener. Bind the synthetic request and durable head to the database system identifier. Use distinct schemas for both. The caller supplies its last observed Service head digest independently. Recovery requires the original header and Worker pins, a matching event count and archive digest, the exact reconstructed cursor, full SQL envelopes and a verified rolling Journal prefix. An identical event history in another initialized cluster does not transfer approval.

Require an empty, unadmitted stream for deployment. Establish the rolling chain at zero after the reviewed deployment boundary has been reserved and before publishing the initial Service head. Recovery may only inspect an existing chain. [ADR 0145](0145-paused-journal-replacement.md) adds a separate controlled command to rebuild a new stream after loss while a genuine paused owner and independent evidence survive. Ordinary reopen still requires the original cluster.

Reserve the one-use boundary before sending the transition. Match the current session, stream, epoch, received and durable prefixes, event and rolling anchor. Read back the SQL records before publishing the Service head. An interrupted reservation with no successor head blocks further commands even if the old stage was PAUSED. The owner cannot infer whether to retry. A completed head or matching Journal alone cannot reopen trading.

[ADR 0124](0124-publication-inspection.md) adds read-only inspection of one outstanding input. The replacement and retry rules here still apply.

## Limits

This is a fail-closed process interruption protocol. It does not make a file and a database one atomic resource. It assumes independent custody of the caller's pin, a trusted disposable cluster and exclusive local writers. A PostgreSQL system identifier distinguishes independently initialized clusters and can be shared by physical copies. No automatic database restore or transfer of management authority is provided. The test listener remains behind its original library-test gate. Production append policy is unchanged.

[Procedure](../../TESTING.md#dated-service-with-a-private-journal) · [Evidence](../../../plans/2.5.0/evidence/engine/covered-journal.md)
