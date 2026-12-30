# ADR-0197 · Complete a reserved PAPER replacement while paused

Accepted 29 December 2026 for the controlled local Service. Extends [ADR-0160](0160-registered-paper-pools.md) and [ADR-0195](0195-registered-wallet-reopen.md).

## Problem

After a complete Journal import, a registered parent records the digest of the proposed head before the Service writes its local boundary and publishes the head. An interruption between these operations leaves the wallet one entry ahead. Treating the previous head as current would disregard the reservation. Importing the same events again could duplicate a delivery.

## Decision

Keep the existing explicit [replacement request](../../native/myrmeon-runtime/src/service/covered_paper/replacement.rs). Only a registered stream can finish an interrupted publication. Require the original published pause, separate parent observation, identical archive, original Worker and header identities, full boundary chain, and the exact independently reserved successor. Its digest binds the destination cluster and proof. Reconstruct all events from the retained inputs, compare the complete SQL history and watermark, and reject a STOP or a conflicting marker.

If the one local boundary is absent, create it exclusively and verify it. If it exists, require exact agreement. Publish only the predetermined paused head with empty reviews and no deployment. Keep the same wallet record, SQL rows and cash reservations. This procedure never starts a Worker or grants a resume.

## Consequences

Without a registered successor an interrupted import still needs a fresh empty destination. Missing original evidence or disputed ownership leaves the run stopped. The new branch adds no approval to normal trading, changes no account ownership and cannot recover lost authority. The controlled [publication exercise](../../../plans/2.5.0/harness/qa_replacement_publication.py) covers the two process exits. It does not simulate a storage power failure.
