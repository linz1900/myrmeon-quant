# ADR 0224 · Preserve one desktop review through confirmation

Accepted for development on 2026-12-31. Extends [ADR 0222](0222-controlled-desk-owner.md) and [ADR 0223](0223-idle-contract-review.md).

## Observation

An idle Worker can advance the journal between the private desktop STATUS, the service preflight and the user's confirmation. Comparing each revision for equality in the desktop client prevented a valid review from reaching the writer. The earlier controlled test sent the final commands through a control client and could not detect that failure.

## Decision

The writer may include `idle_from_revision` alongside the private capital projection and in the desktop contract preflight. It describes only a continuous span ending at the reported revision. The field stays outside the cash object. Each review leg requires exact equality or proof of coverage from the writer for that leg. The client keeps the original reviewed amounts, command, preflight challenge, expiry and grant. It uses the span start for a stable command identity and compares the fresh cash and book facts at the original review revision. The writer rechecks its own history when applying the command. This does not relax a posting or an initial transfer.

The desktop may select a registered controlled private desk with an existing grant. Its own service digest, local control configuration, boot directory, registered account and credential revision must agree. Bind the reviewed environment again on confirmation. Use the same writer for the order list. The route cannot open a LIVE service, turn on a grant or make a transfer. A missing confirmation reply is queried under the original command.

## Verification

Require a packaged native window to select the controlled account, import a contract, review it and confirm after verified empty decisions. Observe the second strategy's order at the synthetic peer and in the window. Repeat with an intervening order and require no second strategy activation. See [testing](../../TESTING.md).
