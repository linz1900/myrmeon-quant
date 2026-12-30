# ADR 0214 · Market visibility and retained order review

[ADR 0215](0215-request-dependencies.md) revises the historical evidence requirement for bounded new placements. Full reconciliation retains its original scope.

Extends [ADR 0211](0211-order-isolation.md) and [ADR 0212](0212-shared-recovery.md). A running service can have a stopped new order gate. A venue with public data can have several accounts with different grants. Neither state can be represented by one account-wide health flag.

## Decision

The [market catalog](../../tools/research/myrmeon_markets.py) projects product support, configuration, authority and readiness independently for observation, backtesting, paper and live trading. Source discovery uses the installed program and the local catalog. The desktop adds its own account observations. A research caller cannot see private aliases. Never combine grants and readiness across different accounts. No discovery operation creates an execution permission. Reference inputs are not execution venues.

A running strategy can present its current grant and a new decision independently of a sibling's missing order observation. It need not opt in to automatic restart to use an existing lease. Original identities, liabilities, spendable resources, contract bounds, applicable namespace evidence, first-write checks and STOP still apply. A cold restart still requires verified ownership and a valid recovery path. An unconfirmed client range cannot issue new IDs.

A retained prediction order cannot use a lookup failure to release funds. When a log window is too large, read bounded subranges against the same head. Only explicit absence of the log method can lead to the additional scoped check. This requires matching independent queries, verified booked executions, funded positions, complete inventory coverage and a stable review. It never declares complete history. A mismatch, ordinary timeout, unsupported evidence or an unexpected execution fails the review. Publish fixed reason codes without provider payloads. A later successful check supersedes the last retry reason. A maintenance stop remains effective until the original resume checks succeed.

## Operational boundary

Database login startup is a separately enabled, user-local action pinned to an existing loopback cluster and verified tools. It never provisions, replaces or stops the database and never invokes a trading writer. The [procedure](../lane-operations.md) remains independent of market discovery and account authorization.
