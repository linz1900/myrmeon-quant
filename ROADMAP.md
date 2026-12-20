# Myrmeon roadmap

**English** · [简体中文](ROADMAP_CN.md)

The [release notes](RELEASE-NOTES.md) list Windows x64 2.3.1 as an unreleased local candidate. Priorities indicate the proposed order of work. No delivery dates or target releases are assigned.

Use [ADR 0009](docs/adr/0009-ledger-forward-recovery.md) for post-write recovery. Repeat the controlled lifecycle with tools/check_desk_funding.py and verify original receipts and balances across cold recovery. New LIVE service recovery and fault injection remain open.

## M1 · P0 · Desktop 2B Funding and Risk (UI-01, in progress)

[UI-01](defect.md) is the highest priority. G01 fixed backend funding and valuation behavior in controlled Spot tests. Desktop acceptance remains incomplete across F01–F12 and U01–U08.

### Acceptance criteria

- Users can make an initial allocation, add funds, split funds and return funds from the desktop. The interface shows the resulting balances, profit and protection status.
- After reconnecting, users can retrieve receipts and verify the outcome of each funding operation.
- Simulation and Live permissions remain separate. Simulation access grants no Live authority.
- Record passing results for all desktop acceptance cases F01–F12 and U01–U08.

### PAPER-01 · Planned · Restart an unchanged Paper strategy from the desktop

After stopping a strategy, the user should be able to choose Start strategy and confirm locally when the version, code, settings and Paper account are unchanged. Require neither Agent resubmission nor a separate manual grant. Resume only the selected strategy, preserve its Paper ledger and leave Live unchanged. See [current limitations and acceptance criteria](defect.md#paper-01).

## M2 · P1 · Per-instrument precision and quantity limits (PREC-01, pending)

[PREC-01](defect.md) retains the current eight-decimal fixed-point representation. At initial connection and whenever rules change, adapters must use exact decimal arithmetic to check each instrument’s tick size, quantity step, price range and maximum order quantity.

### Acceptance criteria

- Distinguish trailing zeros from significant decimal places. If rules are missing or a value exceeds the supported range or precision, block new orders for that instrument. Report the field, original value and supported range. Never silently truncate values or automatically change prices.
- Keep cancellations, execution reports and reconciliation available for existing orders. Increase and then decrease precision requirements for one instrument and verify that restrictions follow the new rules without affecting other compatible instruments.
- Test `1e-8`, `1e-9`, `1e-10`, `1e-12`, the maximum representable quantity and one step beyond it.

## Optional follow-up milestones

These proposals are unscheduled and do not gate the current candidate.

| Milestone | Priority | Completion criteria |
| --- | --- | --- |
| M3 · Automate critical regression tests | P2 | Run both [G01 funding scenarios](tools/check_desk_funding.py) and the late Spot FIFO fill case in one isolated run. Report each result and check recovered and replayed balances and costs against the [defect log](defect.md). |
| M4 · Check dependencies and performance | P2 | List dependency changes against the [third-party manifest](release/third-party-manifest.json). Run the [callback performance check](tools/check_callback_performance.py) on the baseline and candidate with identical inputs and environment. Save both results and their differences. |
| M5 · Rehearse the release process | P3 | Follow the [build guide](release/BUILD.md) to build, package and install the candidate. Verify the installed version against the release notes and record the commit, artifacts and verification results. |
