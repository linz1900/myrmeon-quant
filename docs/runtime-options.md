# Optional runtime mechanisms and defaults

## Private development change · 29 December 2026

When periodic PAPER publishing is enabled, preserve both slots and the current pointer together. Replacing the pointer while running can leave the publisher in `FAILED` and prevent new retirement batches. Preserve the Journal, both files, the pointer and diagnostics. Investigate the conflict before a verified restart. Restoring a pointer by hand cannot reset that publisher. Defaults and operator approvals are unchanged.

Myrmeon keeps three additional mechanisms disabled in new default configurations: the Journal identity index, rolling Journal prefix, and periodic economic checkpoint publishing. Users may enable supported combinations when they need the associated recovery or historical-order capabilities and accept their operating cost.

Installers, upgrade tools, examples presented as defaults, and agents should preserve this choice. Starting a strategy, enabling online learning, using research Skills, or running a benchmark is not a request to enable these mechanisms. An agent may configure them when the user asks for them, using the existing configuration and authorization workflow. An upgrade should preserve an existing explicit choice and its recovery dependencies.

This policy does not promise zero background work or a fixed latency. It keeps optional work under the user's control.

## 1. The three options

The paths below identify fields within the corresponding native configuration files; they are not a complete configuration recipe.

| Mechanism | Configuration owner and field | Default for a new configuration | Purpose and cost |
| --- | --- | --- | --- |
| Persistent identity index | Journal: `identity_index.enabled` | `false` | Stores financial identity and coverage information for supported historical lookup, conflict checks, and archival proofs. When enabled, related queries and writes participate in Journal append transactions. |
| Rolling Journal prefix | Journal: `rolling_prefix` | `false` | Maintains a verifiable continuous history anchor used by supported economic checkpoints and historical-order recovery. Adds prefix calculation, persistence, and associated verification work. |
| Periodic economic checkpoint publisher | Trading Service: `recovery.economic_checkpoint.enabled`, using the object configuration | `false` | Reads the committed Journal and publishes economic recovery images. Background replay, serialization, file writes, and verification consume CPU, memory, and storage resources. |

An omitted option also selects the disabled path in the reviewed implementation. The legacy startup-only economic-checkpoint form and periodic publishing are distinct; use the configuration reference for the installed release when updating an existing configuration.

Users may select these options for their stated benefits. They are not prerequisites for ordinary strategy evaluation or for the online-learning model-checkpoint workflow. The software should not enable them merely because a larger feature set is available.

## 2. What continues to operate

Keeping these three options disabled preserves the original Journal persistence and ACK-validation path, normal trading admission and risk checks, STOP handling, and the applicable recovery protections.

Online learning remains a strategy capability. Where configured and supported, its training, model checkpoint, optimizer state, sample cursor, asynchronous file verification, deterministic adoption, and Worker recovery remain separate from the periodic economic publisher. An economic checkpoint describes financial runtime state; a Worker checkpoint describes strategy and model state.

Research Skills, authored reports, and research memory also remain separate. They do not require these three runtime mechanisms to be enabled or a new continuously running research-storage service.

Without periodic economic publishing, supported recovery uses the original history-replay path. More retained history may require more recovery work; the disabled configuration does not establish bounded restart time or bounded long-term memory use.

## 3. Journal validation

Journal retransmission checks compare the complete event envelope whether rolling-prefix mode is enabled or disabled. This comparison runs only for duplicate events. Rolling-prefix mode separately maintains the cumulative history proof used by bounded recovery.

Do not describe the options as affecting performance alone, or claim that disabling them preserves every enhanced rolling-history check. Likewise, disabled does not mean that financial events, ACKs, or model files are left unvalidated.

Required event and proposal consistency checks remain part of the correctness requirements. A performance change must preserve them through the existing check or a demonstrated equivalent. Where an enhanced check is coupled to an optional mechanism, document that coupling accurately; this policy does not authorize weakening a correctness check or silently enabling optional background work to hide the difference.

## 4. Enabling, dependencies, and existing histories

Enable an option through the installed release's supported configuration when the user elects to use its benefits. Follow its existing schema, migration, and operating requirements; this document adds no approval service or separate authorization ceremony.

Periodic economic publishing requires the supported rolling-history proof and recovery setup. Identity coverage is additionally required when `require_identity_index` is selected and for the supported order-eviction path. Do not generalize this into a claim that every economic checkpoint always requires the identity index.

Historical-order memory eviction has a separate option, `recovery.economic_checkpoint.eviction.enabled`, which is also disabled by default. Enabling the three options above does not automatically authorize or enable eviction. The current proved Paper class is `LOCAL_PROVEN_NOT_SENT`; ordinary filled and cancelled terminal orders are not covered by the same complete proof. Eviction removes eligible resident objects while preserving the authoritative Journal. It does not promise that all historical identity structures stop growing.

Default-off policy applies to new configurations. An existing stream with a rolling witness cannot simply be reopened as a legacy stream, and an instance with archived orders must retain the recovery and lookup dependencies needed to interpret them. Changing a setting is not a supported substitute for migration. Do not remove witnesses, snapshots, identity data, or financial history to make an incompatible configuration start; use the installed release's supported transition, or retain the current working configuration until one is available.

## 5. Performance and benchmark interpretation

Additional threads still share CPU, memory bandwidth, storage, and database resources. Identity and prefix work can also extend Journal commit processing. Ordinary order dispatch does not wait for its own Journal ACK, but sustained persistence backlog can affect later admission through backpressure.

The **all enabled** configuration in the historical comparison combined identity indexing, rolling prefix, a separate background-learning workload, and periodic economic publishing. Order eviction was excluded. New installations use the defaults in the table above.

That comparison used a publisher check interval of 50 ms and a minimum of one new event. In the reviewed source, the publisher's omitted cadence and event threshold are 10 seconds and 256 events, respectively, while the publisher itself remains disabled unless selected. A configured check interval is not a guarantee that a new snapshot is written on every check. Benchmark settings must not become shipping defaults through copy and paste.

The comparison did not include the user's preferred combination of online learning enabled with all three additional mechanisms disabled. The all-enabled measurements do not establish that combination's performance. No latency guarantee or performance benefit from the final ACK-reuse change follows from the separate single-run functional confirmation.

## 6. Retained data and cleanup

Preserve user-selected market data, strategies and model versions, research results and necessary evidence, and authoritative financial records. Financial order and fill history is trading data, not an agent's working narrative.

Diagnostic logs, redundant temporary outputs, and process transcripts can follow an appropriate user-controlled retention policy. Research Skills need not retain every intermediate narrative or duplicate artifact. Deleting diagnostic files does not switch off index maintenance, stop snapshot computation, or shrink the live Core's historical identity state.

Keep the existing storage-retention functions distinct from order eviction: `raw` and `normalized` retention concerns eligible retired market-data files, and management-receipt archive cleanup concerns management records. Neither operation is a general command to erase the economic Journal or all resident trading history.

## Implementation references

These are repository-relative references for maintainers integrating this policy. Check the configuration schema and behavior in the release being shipped.

- `native/myrmeon-runtime/src/journal.rs`: option defaults, identity transactions, ACK verification, and full duplicate-envelope checks in both modes.
- `native/myrmeon-runtime/src/economic_checkpoint.rs`: periodic publisher configuration, cadence, identity requirements, and eviction policy.
- `native/myrmeon-runtime/src/service.rs`: independent Worker file-verification thread, model-adoption gates, and economic recovery integration.
- `native/myrmeon-runtime/src/service_order_archive.rs` and `native/myrmeon-core/src/order_archive.rs`: historical lookup and proved memory eviction.
- `mcp/myrmeon_mcp_server.py`: market-data storage-retention entry points.

## Lane preparation and exchange pacing

`Myrmeon.py prepare` accepts `--price-band-bps`, `--rate-capacity` and `--rate-refill-per-second` for a newly prepared lane. The same settings can be supplied in the lane specification's `service.limits.price_band_bps` and `service.rate_*` fields. Values supplied on the command line override the corresponding specification fields only. Preparing and validating a lane does not confer Live sending authority. For an existing Live lane use the operator's normal review, STOP and authorization workflow before changing effective limits.

The price band accepts 0–10,000 integer basis points. When a valid reference is available and the check applies, zero requires the exact reference price. The allowed band remains bounded at 10,000. Venue tick size, lot size, minimum notional, funds and approved risk limits apply independently. The strategy's positive integer `order_deadline_ns` bounds dispatch from the triggering input. The Service's `order_deadline_ns` and the execution grant cap that lifetime. Venue time-in-force or venue order expiration is a separate `native_order` setting. `prepare` reports these effective local values in `sending_limits`.

Use `--strategy-authorization-expires-at '2026-12-27T12:00:00-05:00'` or `--strategy-authorization-expires-at '2026-12-27 12:00 PM EST'` to end sending authority for the exact reviewed Live strategy. Both examples mean 17:00 UTC. The CLI accepts an explicit numeric offset, `Z`, or the shown 12-hour spelling with `EST` (fixed UTC−05:00) or `EDT` (fixed UTC−04:00). A time without a zone is rejected. Automated callers can continue to use `--strategy-authorization-expires-at-ns` or `live_grant.expires_at_ns`, both expressed as a positive UTC Unix nanosecond integer. Prepare reports the resolved integer as `sending_limits.strategy_authorization_expires_at_ns` and writes the same value to the reviewed Service configuration. Omitting an expiry retains existing behavior. Expiry closes the strategy's sending authority, including queued work at the Gateway boundary. Existing orders and positions continue under ordinary settlement and reconciliation. Renewal requires review of the new exact configuration.

| Gateway setting | Units and defaults |
| --- | --- |
| `rate_capacity` | Maximum burst tokens per writer. Starts full. Default `50`. A capacity of `0` permits no placement or cancellation. |
| `rate_refill_per_second` | Tokens added per second using the monotonic clock, capped at capacity. Default `50`. Positive capacity requires positive refill. |

Both fields accept integers from 0 through 9,223,372,036,854,775,807. The implementation uses microtokens and saturates storage at its unsigned 64-bit ceiling, so extreme representable configuration values are not an operational budget. Each Gateway placement or cancellation draws one token from the same bucket. Strategies routed through one writer share that bucket. Separate processes or writers have independent buckets, even if they send for the same account, signer or IP. STATUS, STOP gate closure and recovery/control handling do not draw send tokens. A separate instruction to transmit a venue cancellation does draw a token. At exhaustion the Gateway immediately records `RATE_LIMITED` and proves the attempt was not sent. A throttled cancel attempt leaves the original venue order and its obligations in place. There is no wait-for-token queue or blind retry. An earlier uncertain network transmission still requires reconciliation. `500/500` in the benchmark was an isolated experiment.

When preparing a lane, check its product, account and shared egress, then budget capacity and replenishment once across all writers and other tools using the same upstream allowance. Leave room for cancellation traffic and stricter burst windows. The local bucket does not query, replace or synchronize venue counters. Use the current rules and authorized account evidence:

- **Binance Spot** tracks account unfilled-order counts across order windows separately from IP request weight. The first fill can lower the unfilled-order count. Check `exchangeInfo`, the authorized account's order-count data and venue responses. The local bucket receives no credit from a fill. [Binance Spot unfilled order rules](https://github.com/binance/binance-spot-api-docs/blob/master/faqs/order_count_decrement.md) · [Spot account API](https://developers.binance.com/en/docs/catalog/core-trading-spot-trading/api/rest-api/account)
- **Binance USD-M** lists separate short and minute order windows for new orders, alongside per-endpoint IP weights. Check the applicable operation, account rate-limit query and order-count/used-weight headers. There is no safe fixed conversion from the local bucket to every futures endpoint. [Binance USD-M trade endpoints](https://developers.binance.com/en/docs/catalog/core-trading-derivatives-trading-usd-s-m-futures/api/rest-api/trade)
- **Polymarket** documents separate order and cancel buckets keyed by the CLOB signer, with tier based on maker volume, and independent IP API limits. Check the current enforcement status, the signer tier and endpoint costs. Use the stricter limits when translating the two venue buckets into Myrmeon's shared local budget. [CLOB trading limits](https://docs.polymarket.com/api-reference/trading-rate-limits) · [Tier lookup](https://docs.polymarket.com/api-reference/account/get-rate-limit-tier) · [API limits](https://docs.polymarket.com/api-reference/rate-limits)

To enable `identity_index` or `rolling_prefix` when preparing a lane, put those fields in the optional top-level `journal` object in the lane specification. Omit it for the default behavior. Journal transport, database, token and liveness paths are still generated by preparation. Economic checkpoint and eviction eligibility remain unchanged. Preparation now checks an explicitly enabled periodic publisher before launch. Use PAPER with `service.recovery.ordinary_paper_restart=true` and `journal.rolling_prefix=true`. If `require_identity_index` is true, also set `journal.identity_index.enabled=true`. Enabling eviction requires `require_identity_index=true`. Preparation never enables these settings on your behalf.
