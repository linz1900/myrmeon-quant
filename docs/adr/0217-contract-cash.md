# ADR 0217 · Cash availability after a contract ends

The last sentence is superseded for new ordinary cash contracts by [ADR 0220](0220-account-funded-contracts.md).

Extends [ADR 0216](0216-expired-cash.md). The placement lifecycle controls eligibility for new orders. Settlement controls the amount available.

A successful contract-bound strategy stop records the target and original command. The owner rechecks the current identity and journals a single myrmeon-contract-ended/1 event for the matching generation. After interruption the durable revocation log can supply the pending closure. Unbound stops, account maintenance and resumable pauses do not establish contract termination. A replacement contract cannot inherit an old close request.

Expiry and early closure use the same generation marker. Once a funding grant is durably revoked, its original desk may draw settled free quote from the associated revolving allocations, including allocations never activated. Grant revocation does not restore order authority. Existing historical funding sources and their domain restrictions remain separate.

Use [shared cash](../../native/myrmeon-core/src/shared_cash.rs) for capacity and on-demand draws. Existing reservations, margin, fee exposure and unsettled amounts remain with the original book. Confirmed releases become available through the same computation. Replaying a draw uses the recorded sources. There is no second refund posting. Keep the existing allocation requirement until a separate change can preserve accounting attribution without prefunding.
