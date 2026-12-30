# ADR-0195 · Check the registered PAPER wallet history on reopen

Accepted 29 December 2026. Amends the cold restart behavior in [ADR-0160](0160-registered-paper-pools.md) for the controlled local Service.

## Problem

A registered parent preserves the wallet history outside the lane. Its seed, record count and latest digest can all match a valid paused head while an earlier wallet record contradicts a retained lane boundary. The offline inspection and Journal replacement paths compared historical entries. Reopening a published lane checked only the ends.

## Decision

After checking the requested head and before restoring its cursor, the [owner](../../native/myrmeon-runtime/src/service/covered_paper.rs) asks [the existing registration](../../native/myrmeon-runtime/src/service/covered_paper/pools.rs) to compare the retained wallet digests with every published marker in order. Each marker must identify its predecessor, starting with `-`. Missing, malformed or divergent digest history refuses the reopen with `COVERED_POOL_FRONTIER_MISMATCH`. Keep the registration, lock ownership, publication sequence and approval protocol unchanged.

The check reads at most 4,096 existing markers once per cold reopen. First deployment still requires the original seed. An active owner continues to check and extend the latest digest. A legacy unregistered lane uses its prior behavior. No new sidecar or migration is required.

## Consequences

A missing earlier marker now prevents a registered lane from reopening even when its latest head remains intact. Preserve both histories for investigation. A refusal does not rewrite the registration, infer an order, consume a new approval, or grant continuation. The comparison cannot detect coordinated replacement of both histories and independent parent evidence. It does not guarantee survival of a power loss. See the [isolated comparisons](../../../plans/2.5.0/evidence/engine/registered-pools.md#cold-reopen-comparison).
