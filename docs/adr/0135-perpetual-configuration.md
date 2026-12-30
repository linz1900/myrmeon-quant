# ADR 0135 · One margin policy for linear perpetuals

28 December 2026 · Accepted for private development

## Context

Replay previously ignored a domain-only margin policy. The Service honored it. At 20% initial margin a position requiring 20 USDT could pass a backtest with only 10 USDT. The fixed linear model measures quantity in base units. A discarded contract multiplier could also misstate exposure.

## Decision

Both runtime loaders use the [same reader](../../native/myrmeon-runtime/src/perp_config.rs) for `perp` and `domain.perp`. Accept either and allow exact duplicates. Reject disagreements, malformed blocks and policies for other products. With both absent, preserve the former defaults of 1,000 initial and 500 maintenance basis points. The existing strict rate decoder remains authoritative.

Use one policy across fixed native books. Refuse overrides per book, rates outside the policy and explicit `contract_size`, `contract_multiplier` or `multiplier` fields in the execution configuration. The present Replay path supports one perpetual instrument. Its assumptions report the base quantity unit and an effective multiplier of one. This describes the normalized quantity convention. Ingestion may retain native contract data independently. Converting arbitrary lot units requires a separate validated definition.

## Consequences

Older configurations with ignored economics may now fail or produce different simulations. Review those inputs and rerun affected research. Do not rewrite old reports. Durable ledgers continue to decode stored rates through the existing snapshot path. No authority or margin policy is imported from a research report.

[Regression evidence](../../../plans/2.5.0/evidence/engine/perpetual-mode-comparison.md) covers a collateral boundary, rejected configurations and independent mode runs.
