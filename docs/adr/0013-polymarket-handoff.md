# ADR-0013 · Archive an unused Polymarket service

Candidate only. No installation or publication.

Only the local wallet wizard can retire a reviewed legacy Polymarket opening. The same wallet gets a new credential revision with trading disabled. An independent new opening, Grant, allocation and strategy contract each need confirmation.

The operator must stop the old service, retain a consistent offline backup and confirm no previous orders, fees, redemptions or unsettled obligations. The wizard checks the registered service digest, credential revision, local reconciliation and zero order counters. It then reads wallet authority, matching collateral and complete empty open-order and position lists. Any failed check leaves the registration intact. A snapshot cannot prove all historical obligations have settled.

A new configuration folder alone cannot release the wallet binding. Reuse the existing account, funds and catalogue locks. Keep network reads outside the catalogue lock. Commit the retired registration and fresh slot in one protected catalogue replacement. The old revision cannot load or authorize the new opening. Other accounts keep their rows. A legacy v1 review file stays untouched. After explicit archival, new reviews use a separate v2 file if v1 exists. Existing v2 records remain authoritative. No ledger, cash or approvals move.

Isolated credential tests passed 40 with one ignored. Coverage includes an occupied writer, unavailable observations, nonempty orders or positions, retention of the other account, old revision rejection and an independently approved new lease. The wizard has not been run against a real account.
