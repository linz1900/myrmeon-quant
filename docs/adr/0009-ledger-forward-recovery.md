# ADR 0009 — Forward recovery after LIVE principal writes

[简体中文](0009-ledger-forward-recovery_CN.md)

Adopted 2026-12-20. Service-level validation remains open.

After a new LIVE desk write, use a verified compatible build or repair forward. Keep the original Journal, checkpoint, account binding, approval and command identities. Stop writes and sending while recovery is unresolved. Compare full replay with checkpoint plus tail at the same durable prefix and repeat recovery. Reconcile cash, principal sources, inventory, pending liabilities, fees, risk state, command receipts and history against the original evidence before resuming. Recovery grants no new authority.

Do not rewrite historical events, restore an earlier balance over later events, substitute an obsolete launcher or recreate the retired configuration switch. This decision adds no new lock or second ledger. It limits downgrade options. Reconsider a rollback target only after it passes the same checks with post-write data.

The isolated Core test for T18 and T27 allocated 800 from 10,000. Revision fafa11e rejected both the resulting event stream and the final snapshot. The candidate read both. See [validation](../../VALIDATION-2.3.1.md) and [Journal evidence](0004-journal-as-economic-evidence.md).
