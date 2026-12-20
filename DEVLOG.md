# Development log

**English** · [简体中文](DEVLOG_CN.md)

Entries are in reverse chronological order. See the [defect register](defect.md) for reproduction steps and regression coverage.

## 2026-12-20 · Engineering documentation and delivery

[Architecture](https://github.com/linz1900/myrmeon-quant/blob/main/ARCHITECTURE.md) · [Decisions](https://github.com/linz1900/myrmeon-quant/blob/main/docs/adr/README.md) · [Roadmap](https://github.com/linz1900/myrmeon-quant/blob/main/ROADMAP.md) · [Testing](https://github.com/linz1900/myrmeon-quant/blob/main/TESTING.md) · [Validation](https://github.com/linz1900/myrmeon-quant/blob/main/VALIDATION-2.3.1.md)

- Documented six design decisions in English and Chinese. Instrument validation (PREC-01) and the desktop Funding and Risk workflow (UI-01) remain open.
- The local Windows candidate was built at `8cf1359`. All nine native binaries matched and all eight clean-environment smoke checks passed. Commit `26814ac` added the precision issue. The repair branch was fast-forwarded into main. No GitHub Release was published.

## 2026-12-20 · 2.3.1 candidate · Controlled spot funding

- `73cd83f` added simulated trades, replay and reinvestment with account and strategy loss limits enabled.
- `4450b53` added process scenarios for statistics and account protection using loopback services, an isolated database and synthetic balances.
- `29c17a1` checked current risk evidence and refreshed valuation after journal confirmation released cash. Daily losses, drawdown, cancellation evidence and outstanding obligations still apply.
- 371 Core, 249 selected Runtime and 49 gateway/replay tests passed. Thirteen were ignored and 408 other Runtime tests were filtered out. Seven process scenarios passed. Real venues and perpetual funding rotation were outside scope.

## 2026-12-20 · Earlier changes

- `df450ac` and `101d05c` handled out-of-order spot fills and conflicts with settled sales.
- By `b742d90`, manual trading and strategies shared the account ledger. Omit the dedicated pool switch from new configurations. See [account upgrades](docs/live-account-upgrades.md) for historical approvals and rollback.
- `beb395a` published all twelve spot latency runs and their measurement boundaries on both home pages.
