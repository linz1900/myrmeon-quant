# ADR 0131 · Retain sources and map fields

28 December 2026 · Accepted for private local imports · Extends [ADR 0129](0129-local-market-capabilities.md)

## Problem

A new provider can change file structure without changing the underlying market. Mapping every file immediately into the fields of one strategy loses information. A book event can carry quantities, order counts and several clocks even when today's calculation needs only the spread. Requiring one file encoding would also duplicate work across vendors.

## Decision

Retain exact originals by content before parsing. Retain mapping bytes independently. Preserve case, decimal text, blank values, nulls, absence, order and extra fields in the original. The [inspector](../../tools/research/myrmeon_source_archive.py) inventories leaf paths with explicit counts. A source can be indexed for research without executable terms.

Agents can propose a declarative [mapping](../../tools/research/myrmeon_quote_map.py). It contains field paths, units and identity. It cannot execute code. Reapply it deterministically and preserve the input, mapping, output and receipt hashes. Unknown fields remain available. Unknown semantics, malformed snapshots and incomplete sequences cannot yield a partial executable tape. The [packet example](../../tools/research/myrmeon_quote_packets.py) uses bounded raw or compressed frames. Its checksums detect damage. They do not establish who sent a packet.

The [index](../../tools/research/myrmeon_data_catalog.py) stores field metadata and visibility per receipt. The operator can hide and restore one registration using its revision. Multiple registrations can share original bytes. Research tools search active fields and verify originals before projecting values. The desktop manages the register. Backtest selection uses a separately validated catalog. No saved strategy, grant or account follows from retaining data.

A listing is defined once independently of its sources. The same venue can receive different books from different providers. A single source can serve multiple venues. An eligible third-party tape and a first-party tape undergo identical replay and simulation checks. An observation-only binding never provides executable depth.

## Trade-offs and review

Retaining all bytes costs storage. An index can lag a crash between archival and registration. No automatic eviction or index reconstruction is claimed. For large Bar CSV files the [offline converter](../../tools/research/myrmeon_datasets.py) stages the full output on private temporary storage. Validate the preceding bar again at each boundary and expose rows only after a final source digest check. The caller retains the original. This path does not populate the Agent index or provide a live stream. [ADR 0132](0132-large-bar-datasets.md) adds separate, explicit registration for large Bar CSV files. [Typed research tables](../../tools/research/myrmeon_datasets.py) now cover trades, bars and incremental books. The [native validator](../../native/myrmeon-runtime/src/local_depth/market_table.rs) checks row identity, time and type invariants. Add correction handling, anchored book reconstruction and end-to-end execution tests before advertising these projections for trading. Revisit the design for retention policy, large archives and live readers. See the [private comparisons](../../../plans/2.5.0/evidence/engine/platform.md).

## References

Raw retention follows the separation described in [Databricks data layers](https://docs.databricks.com/gcp/en/lakehouse/medallion). [Databento's MBP-10 definition](https://databento.com/docs/schemas/mbp-10) illustrates depth, counts and timing. [NautilusTrader adapters](https://nautilustrader.io/docs/latest/concepts/adapters/) and [TradingView symbol search](https://www.tradingview.com/support/solutions/43000746682-symbol-search-find-any-symbol-on-tradingview/) informed the division between provider definitions and user selection. None of those products is a dependency.
