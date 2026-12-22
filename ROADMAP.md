# Myrmeon roadmap

**English** · [简体中文](ROADMAP_CN.md)

**2.4.0** · Position transfers preserve lot costs and fees. The desktop distinguishes contract activity from unconfirmed orders and suppresses console windows for native status queries. Polymarket diagnostics now classify ambiguous replies without retrying the order.

**Worker integration** · Implemented in the candidate. Controlled execution is covered separately from user-operated live acceptance and upgrade.

**Candidate follow-up** · Emergency dispatch, idle probes and shared account status are implemented. Pending work includes combined outage validation, user desktop acceptance, local service registration and post-upgrade verification.

**2026-12-21** · Local database diagnostics and account strategy totals are implemented in candidate source. Real Polymarket read access passed. Local handoff, authenticated service recovery and the full execution lifecycle remain open. [Validation](VALIDATION-2.3.1.md)

## 2026-12-21 · Owner risk controls · Unreleased candidate

[ADR-0011](docs/adr/0011-owner-loss-controls.md) Owner controls have targeted coverage. UI-01 remains open. [ADR-0012](docs/adr/0012-desk-cancellation.md) Simulated writers cover cancellation across Grant renewal. Next checks cover disposal of positions filled after expiry, uncertain commands and interrupted first openings.


The public baseline is 2.3.1. Priorities do not imply delivery dates.

Use [ADR 0009](docs/adr/0009-ledger-forward-recovery.md) for post-write recovery. Repeat the controlled lifecycle with tools/check_desk_funding.py and verify original receipts and balances across cold recovery. New LIVE service recovery and fault injection remain open.

## M1 · P0 · Desktop 2B Funding and Risk (UI-01, in progress)

UI-01 is the highest priority. G01 fixed backend funding and valuation behavior in controlled Spot tests. Desktop acceptance remains incomplete across F01–F12 and U01–U08.

### Acceptance criteria

- Users can make an initial allocation, add funds, split funds and return funds from the desktop. The interface shows the resulting balances, profit and protection status.
- After reconnecting, users can retrieve receipts and verify the outcome of each funding operation.
- Simulation and Live permissions remain separate. Simulation access grants no Live authority.
- Record passing results for all desktop acceptance cases F01–F12 and U01–U08.

### PAPER-01 · Planned · Restart an unchanged Paper strategy from the desktop

After stopping a strategy, the user should be able to choose Start strategy and confirm locally when the version, code, settings and Paper account are unchanged. Require neither Agent resubmission nor a separate manual grant. Resume only the selected strategy, preserve its Paper ledger and leave Live unchanged. See current limitations and acceptance criteria.

### POLY-01 · Principal support in source, service and contract integration open

Verify service restart. Design continuous contract funding with separate approval for trading. See POLY-01.

## M2 · P1 · Per-instrument precision and quantity limits (PREC-01, implemented in candidate, live rule transitions unverified)

PREC-01 retains the current eight-decimal fixed-point representation. At initial connection and whenever rules change, adapters must use exact decimal arithmetic to check each instrument’s tick size, quantity step, price range and maximum order quantity.

### Acceptance criteria

- Distinguish trailing zeros from significant decimal places. If rules are missing or a value exceeds the supported range or precision, block new orders for that instrument. Report the field, original value and supported range. Never silently truncate values or automatically change prices.
- Keep cancellations, execution reports and reconciliation available for existing orders. Increase and then decrease precision requirements for one instrument and verify that restrictions follow the new rules without affecting other compatible instruments.
- Test `1e-8`, `1e-9`, `1e-10`, `1e-12`, the maximum representable quantity and one step beyond it.

## Optional follow-up milestones

These proposals are unscheduled and do not gate the current candidate.

| Milestone | Priority | Completion criteria |
| --- | --- | --- |
| M3 · Automate critical regression tests | P2 | Run both [G01 funding scenarios](tools/check_desk_funding.py) and the late Spot FIFO fill case in one isolated run. Report each result and check recovered and replayed balances and costs against the defect log. |
| M4 · Check dependencies and performance | P2 | List dependency changes against the [third-party manifest](release/third-party-manifest.json). Run the [callback performance check](tools/check_callback_performance.py) on the baseline and candidate with identical inputs and environment. Save both results and their differences. |
| M5 · Rehearse the release process | P3 | Follow the [build guide](release/BUILD.md) to build, package and install the candidate. Verify the installed version against the release notes and record the commit, artifacts and verification results. |

Polymarket transaction hash order may differ from chain order. Cross-order FIFO and loss commitments still need comparison across continuous processing and recovery. Missing replies, interrupted first openings and prior-account handover require fault injection.

## Archive an unused Polymarket service · unreleased

Open work includes the full local wizard and new opening on a disposable profile. [ADR-0013](docs/adr/0013-polymarket-handoff.md)
