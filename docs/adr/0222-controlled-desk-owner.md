# ADR 0222 · Verify the controlled desk owner before reviewing capital

Accepted for the development candidate on 2026-12-31. Extends [ADR 0221](0221-strategy-membership.md).

## Context

A normal loopback prediction writer could verify a synthetic wallet for Manual orders but could not bind that wallet to a private strategy grant. Spot already bound an owner, yet the client assumed the digest of a fixture file was the owner. This left two paths untested together.

## Decision

Allow the private operator of an eligible native loopback desk to read two values from capital STATUS. The service digest identifies the reviewed service configuration. A separate credential binding identifies the verified owner at its credential revision and includes that configuration. The client compares the service digest with the document it reviewed. The writer checks the binding again against its current owner. The grant carries that binding even when a separate principal posting is reviewed.

For prediction, require the existing controlled Manual eligibility checks, verified wallet, original account, numeric loopback transport and local recovery store. Keep the registered instrument, original task limits and normal first-write checks. This decision grants no bearer capability and leaves LIVE credentials and LIVE checks unchanged. A controlled response cannot establish LIVE authority.

## Consequences

A missing or mismatched proof invalidates the review. Dedicated principal and account-funded contracts now use the same identity rules. Legacy fixture proofs remain specific to explicit fixture configurations. The packaged simulator can demonstrate a grant, a second strategy and an acknowledged request without any personal account. This establishes no venue fill or production permission.

See [controlled execution](../controlled-execution.md) and [testing](../../TESTING.md).
