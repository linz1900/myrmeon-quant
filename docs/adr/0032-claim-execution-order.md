# ADR 0032 · Claim execution order across receipt batches

Accepted for private 2.5.0 development on 26 December 2026. Extends the evidence rules in [ADR 0005](0005-fifo-execution-order.md) to verified Polymarket executions. Binance ordering rules remain unchanged.

## Decision

The [receipt verifier](../../native/myrmeon-runtime/src/polymarket/receipt.rs) establishes a finalized Polygon block and matching execution log. The [adapter](../../native/myrmeon-runtime/src/polymarket/transport.rs) retains height, block hash and block-wide log index in the optional `claim_position_v1` object. The native identity remains chain, transaction and log. Height and index are canonical unsigned decimal strings. The block hash is lowercase hexadecimal without a prefix in the Core record. Compare the numeric pair of height and log index. Enforce a consistent mapping between height and hash, require every log of a transaction to come from the same block and reject reuse of one log by separate fills. Receipt timestamps, transaction identifiers and per-page arrival order each lack a total order across batches.

The [Core](../../native/myrmeon-core/src/claim_fifo.rs) reconstructs its index from fills and position movements. The ordinary in-order decision uses an owner and instrument cursor. For a late purchase, validate every displaced lot against the source fill, including quantity, cost, fees, ownership and disposition history. Record the following lot's digest as `claim_fifo_before_v1` on a proved insertion. Replay checks that anchor independently. Existing Journal order remains immutable.

For a receipt page, compare competing witnesses before choosing a priced row. Do not settle a sale while earlier unresolved evidence can change that instrument's FIFO basis. An earlier sale or a change that would invalidate an already settled sale remains unresolved. Never recompute posted profit after the fact. Transfers and redemptions require their own evidence. Transferred fragments retain their original execution order, including within a single timestamp. New transfers cannot combine unproved inventory with proved execution history. New native redemptions carry `retain_claim_scope_v1` and preserve the original settlement fact even for zero proceeds. Replay and restore rebuild the affected owner and instrument set. Legacy unscoped burns conservatively restrict further positioned settlement when the affected book cannot be identified. Neither a payout digest nor a receipt time establishes the order of a disposal. Missing or conflicting positions cannot justify a reordering. An account-wide conflict is retained when the underlying identity is ambiguous.

## Compatibility and cost

Historical rows without a position omit the new field on serialization. Historical replay preserves the earlier ordering. It cannot prove historical FIFO from timestamps. New verified fills require position evidence. Simulated tapes cannot claim receipt authority. A synthetic controlled book with no position evidence exercises the historical path. Mixed histories require reconciliation. Upgraded readers are required for position-bearing snapshots and insertion anchors. Downgrade safety has not been qualified.

The additional indexes grow with retained fill and block identities. Inserting an earlier buy can require scanning the affected inventory. Reconsider the indexing and disposition evidence before pruning fill history, changing settlement finality or admitting another execution chain.

See the [integration record](../../../plans/2.5.0/evidence/joined.md) for the actual fixture scope and remaining gates.
