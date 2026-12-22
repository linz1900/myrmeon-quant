# ADR 0008 — Bind Paper capital approvals to one local simulator

> Historical decision. [Current cash book rules](../cash-books.md) supersede the funding, contract and profit terms below.

**English** · [简体中文](0008-paper-capital-approvals_CN.md)

**Status** — Adopted in the working tree on 2026-12-20. This record covers funded Paper Spot contracts for F03, F11 and F12. The checks below use isolated test processes. They establish no installation, publication, desktop interaction or real trading authority.

## Context and decision

The existing [Paper lifecycle](../../native/myrmeon-runtime/src/service_lifecycle.rs) requires a static allocation for installation. The existing [capital service](../../native/myrmeon-runtime/src/service/capital.rs) rejects a dynamic contract on a static book. Reusing a deployment approval for a funded contract could authorize a different use of money. Creating another writer would split the account's economic history.

Use the same Service, Economic Core, Journal, Worker tickets and Gateway leases. [Eligibility](../../native/myrmeon-runtime/src/service/capital/paper.rs) requires a local single-instrument Spot simulator with quote fees, the existing ordinary Paper writer lease, loopback service, venue, Journal and recovery database, a venue tape, separate control credentials, matching logical run and timeline, and a designated management principal. Static books, inventory, non-quote holdings, managed strategy IDs, static execution grants, prepared singles, interval services and native venue adapters are excluded. The Service checks the simulated venue's account and fee evidence before creating a capital owner. Eligibility alone conveys no grant.

## Approval and execution

1. The **existing private operator** issues a single-account grant with `myrmeon-control capital grant` and can revoke it with `capital revoke`. The [native review](../../native/myrmeon-runtime/src/credentials/capital.rs) still records and verifies the exact request in `capital-reviews.sec`. The new Paper member supplies `paper_service_sha256`, the canonical JSON digest of the original service document, in place of a live credential revision. The lane, control file and operator principal must agree. Only generation 1, zero reinvestment and tasks without additional principal are supported. The grant applies to unallocated simulated cash. Granting moves no money.
2. **Allocation** uses a separate reviewed `ALLOCATE` command. The service's configured `strategy_management.approvals_file` keeps its existing `myrmeon-mcp-approvals/1` format. New `capital_manage / capital_allocate` entries pin the complete canonical command. New `capital_use` entries pin the grant ID and generation, allocation, strategy, manifest, program and both digests. Their actions distinguish `capital_activate_contract` from `submit_single_contract`. Each approval needs a unique reference, matching service digest, principal and mode, an independent reviewer, `used=false` and unexpired authority. The operator supplies these records independently. No desktop button creates them. The Journal enforces command identity and first-generation contract use.
3. **Preflight** checks an existing book without moving money or starting a Worker. The [desktop adapter](../../desktop/bridge/funding_paper.py) retains the exact command. The service ties it to the approval, grant, financial revision and authorization generation for up to 60 seconds, bounded by contract and approval expiry. Confirmation rechecks the original inputs. Expiry, changed evidence or a writer restart requires another preflight.
4. **Activation** requires a first-generation contract with the command ID as contract ID. A continuous contract uses a null execution ID. A funded single uses that same command ID as execution ID and one always-triggered, constant positive target quantity at the best ask, with zero offset. The Service checks the exact Spot IOC proposal against the authenticated book. Native venue orders, external strategies and managed ordered Candle are excluded. Prepared singles retain their separate execution grant and two digest checks.
5. **Recovery** exposes registered contracts and decisions without restarting the Worker. Redelivery of the identical approved command returns its original receipt. A missing or expired approval can block a write. Use read-only status for reconciliation. Registration, Worker readiness, decisions and simulated fills are separate evidence.

## Verification and limits

The [process probe](../../tools/check_paper_capital.py) contains executable examples of the separate approval records. It uses a temporary operator directory and PostgreSQL cluster, native Service, Worker, Reader, Journal and simulated venue. From the repository root, with candidate binaries including the manifest validator and the test Python environment, run the following PowerShell commands. Point the two variables at local binary directories.

```powershell
python -B tools/check_paper_capital.py --bin-dir $BinDir --pg-bin $PgBin
python -B desktop/bridge/tests/check_paper_funding.py --suite managed --bin-dir $BinDir --pg-bin $PgBin
```

The first probe exercised both contract kinds, denial of agent grants and postings, stale preflight after a separate approved posting, mismatched approval and contract terms, one simulated fill per fixture, original receipt replay, restart without Worker relaunch and operator revocation. The [second probe](../../desktop/bridge/tests/check_paper_funding.py) drives the bridge commands. Neither probe clicks a desktop window.

This narrow scope leaves grant renewal, principal return, automated approval issuance, delegated capital sessions and contract replacement outside funded Paper. Revisit the decision before extending these operations or adding other products. See [desktop reviews](0007-desktop-funding-reviews.md) and [Journal evidence](0004-journal-as-economic-evidence.md).
