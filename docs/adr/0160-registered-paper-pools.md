# ADR-0160 · Registered owners for local PAPER wallets

Accepted 29 December 2026 for the controlled research Service only. Extends [ADR-0152](0152-windows-paper-pool.md).

## Problem

A Windows claim on one spelling of a wallet expires when its owner exits. Two declared routes can refer to a single balance. A cold copy can also start with the original funding if all receipts and local reservations are inside a missing or rolled-back lane.

## Decision

An experiment owner may enroll a group of controlled installations under one retained directory named `covered-pools`. Provision a canonical registry and one seeded history per wallet there before deployment. The Service derives the path from its own installation. It only compares registry strings with actual identities. One reviewed version 2 stream binds the registry and route to the unchanged canonical economic template. The registry in turn binds the original version 1 economic header, Worker, installation and lane. This ordering avoids a digest cycle. Reject version 1 inside the group and version 2 outside it. The existing deployment and resumption reviews remain the only reviews.

Take the [existing locks](0152-windows-paper-pool.md) in sorted order for the canonical key and every declared alias. Keep the wallet history open without sharing write or delete access on Windows. Before any publication, verify enrollment and the prior wallet position, append the next head digest, synchronize and read back. Then reserve the lane boundary, perform the applicable Journal operation and publish the head. The Service cannot initialize a missing history. Refuse automatic continuation after any discrepancy.

A live read-only inspection checks the exact reserved sequence against the entire wallet history, including one witnessed but unpublished boundary. This lets inspection distinguish the two SQL outcomes without accepting a stale execution head. Journal replacement still requires a coherent published pause. Ordinary continuation checks the seed, length and final digest in constant record reads.

[ADR-0195](0195-registered-wallet-reopen.md) amends the preceding cold reopen decision. Active publication retains the existing constant record checks.

## Consequences

A trusted parent must preserve assignment and wallet history independently of lane storage. Refusing an interrupted publication can cost availability. Neither inferring aliases from labels nor keeping another file inside the lane would establish owner continuity. Independent registrations, undeclared aliases, nonparticipating writers after exit, coordinated rollback, total loss, power failure, distributed custody and authentication of real accounts are outside this experiment. Version 1 remains available in its ordinary location. No production authorization policy or release is changed.

[Recorded evidence](../../../plans/2.5.0/evidence/engine/registered-pools.md)
