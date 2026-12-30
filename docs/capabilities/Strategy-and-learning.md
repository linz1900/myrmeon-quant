# Strategy composition and learning

## Pending orders in another strategy

A strategy keeps its own contract identity and approval. Its next order uses the current resource and predecessor checks shared with manual entry. A noncrossing order on a different book can proceed if its exposure is covered. A same-book sale may require the cost basis of a prior purchase. Uncertain status does not permit a second submission of the original intent. See [execution protection](../execution-protection.md).

See [custom strategies](../custom-strategies.md) for named inputs, compiled Rust
functions, standalone Rust and Python processes in Replay and Paper, and export to native rules.
[Custom observations](../custom-observations.md) supply external inputs. [Operator actions](../wind-down-design.md)
describe supervised exit and cancellation semantics.

Use EXIT_ESTIMATE for depth and fee estimates, [EXIT_SLICE](../exit-schedule.md)
for scheduled reductions and [local groups](../local-order-groups.md) for
the supported order relationships and their recovery boundaries.

An optional `first_match` list gives group priority after confirmation and limits the plan to a single attempt per session. See [interval series](../interval-series.md).

The optional [interval research graph](../interval.md) supports fixed-time, multi-source replay and read-only shadow decisions. Look for the separate interval capability before use. With the matching development binaries, use run_interval_backtest on registered sources and read_interval_result for evidence. Only an explicit execution block creates a simulated account in that tool. A separate [loopback Paper harness](../interval.md#controlled-paper) exercises one fixed-share FAK attempt with a pinned Service, two Readers, a Worker, a local venue and a Journal. It has no MCP deployment entry.

Use `list_components` and `get_strategy_language` with `research`. Exact capability, ports, units, algorithms, backend and state versions are in the installed registry. Use `compose_strategy` with `research` plus `data`, passing a strategy ID/version, exact execution scope, all source bindings, triggers, program and a new or saved component plan. A research strategy can have no components, or combine several markets and components. A financially executable action targets the one declared instrument. [Capabilities](../../CAPABILITIES.md) · [Schemas](../command-reference.md)

## Registered components in the CPU distribution

| Component/version | Parameters, inputs and outputs |
| --- | --- |
| `raw_field@1` | Required `field` from the known typed fields. Optional `depth` is a positive u32 with default 1, constrained by source availability. Exposes the declared visible price, quantity, ratio or rate. A missing value remains unavailable. Can bind `in` explicitly to a source field. |
| `spread@1` | Bid and ask price ports on a book or quote. `ask - bid` in PRICE, no scalar parameters. |
| `spread_ratio@1` | Same price ports. `(ask - bid) / ((ask + bid) / 2)` in RATIO. Nonpositive denominator is invalid. |
| `ema.standard@1` | One typed PRICE `in`. Required positive integer `period`. First sample seeds it and `alpha=2/(period+1)`. Subsequent outputs blend with checked fixed-point arithmetic. |
| `legacy_n_ema@1` | Required positive integer `period` despite the generic descriptor's empty parameter object. One PRICE input. Preserves `prev + (price-prev)/period` with legacy integer semantics. |
| `funding_rate@1` | Typed `PERP_FUNDING` input. Emits the observed RATE for the bound source. No scalar tuning and no cash effect. |
| `feature.lag_return@2` | PRICE input, normally a typed field. Integer `lag` defaults to 1, minimum 1, constrained by declared state budget. Fractional change against the lagged positive price, RATIO, available after the needed observations. |
| `online.direction_probability@1` | Trade price or recorded observation close. No tunable parameters. Counts up/non-up transitions with a Beta(1,1) prior per condition. First prediction after three prices, RATIO. |
| `online.candle@1` | Native supervised F32 model with typed `sample`, `label` and one through eight contiguous feature ports `f1`–`f8`. Features may use visible raw values or upstream outputs. Prediction units and defaults follow below. |
| `online.candle@2` | Managed Paper learning with asynchronous model adoption and separate computation and economic admission boundaries. Check the compiled registry and the lane's exact recovery policy before installing. |
| `rolling@1` | Bounded rolling operators on supported typed inputs. [Rolling examples](../research-rolling.md) |

`feature.lag_return@2` publishes bounded incremental `myrmeon-lag-decision/2` decision material: fixed logical-sequence leaves with a Merkle root bound to the window length, order and generation, so a decision does not re-fold the whole window. The old `feature.lag_return@1` decision bytes remain available as historical reference evidence, but `@1` is no longer registered: a plan still declaring `feature.lag_return@1` fails closed (unsupported component version). Declare `feature.lag_return@2` in new plans.

Bind component `in` using `{"port":"in","source":{"kind":"SOURCE_FIELD","alias":"book","field":"best_bid"}}`. For a two-window comparison, make two `ema.standard@1` instances for that binding, with `period` 5 and 20, and use `COMPONENT` references in a `COMPARE`. Use upstream ports and correctly directed edges for chains. Registry descriptor and code validate channel, port, unit, depth, state and work. Zero plan max bounds mean fallback 64 nodes and depth 8. Resource limits can set positive integer `max_state_bytes`, `max_memory_bytes`, `max_event_work`, and `max_actions` 1–16. Economic Core accepts at most 8 actions per proposal. Inspect the manifest validation and recorded actual installation budget.

`myrmeon-strategy-ir/1` supports expressions `ALWAYS`, `COMPARE`, `AND`, `OR` and `NOT` and comparisons `LT`, `LE`, `EQ`, `GE` and `GT`. Operands include `RAW_FIELD`, `COMPONENT`, `LAST_PRICE`, `BEST_BID`, `BEST_ASK`, `POSITION`, `CASH_FREE`, `BASE_FREE`, `CONST`, `STATE` and `CALC`. Use decimal strings for fixed-point thresholds. `CALC` accepts `ADD`, `SUB`, `MUL`, `DIV`, `MIN` and `MAX` with left/right operands. Arithmetic is checked. Missing, stale and invalid values evaluate to UNKNOWN. Triggered rules act only on TRUE. State registers have an initial fixed-point value. `SET_STATE` commits each decision's new value after its reads. Other actions include `NO_ORDER`, `BUY_IOC` with cash basis points, `SELL_ALL_IOC`, `TARGET_POSITION_IOC` with signed desired quantity, and prediction-only `BUY_FAK_BUDGET` with pUSD caps. Order actions use limit price offset bps. Permissions, capital, venue grids and risk apply independently. [Execution parameters](../research-parameters.md)

For a basic rule without components, call `get_strategy_language` and copy `empty_plan` and `example_rule`. Bind the correct alias and use `compose_strategy`. Keep the plan and call `validate_strategy_manifest {"request":…}`. The validation digest identifies the complete request. A `READY` output has a usable numeric value. Warmup, unavailable data and INVALID are distinguishable. Reuse the exact version and plan to compare modes. To add a new primitive, implement and register a reviewed Rust component, then rebuild the candidate.

## Venue-native orders

Use `PLACE_NATIVE` in a component strategy to submit orders managed by the venue. Composition pins the rule program and declares the native execution capability. Supply `order_deadline_ns` for the initial dispatch and obtain the lane's existing strategy execution grant. Accepted orders can outlive that deadline and the Worker. A lane STOP closes the sending gate. Resting orders retain their reservations and can still fill at the venue. Check the lane's retained orders and their settled disposition before assuming a position is closed.

```json
{
  "kind": "PLACE_NATIVE",
  "side": "SELL",
  "quantity": {"kind": "CONST", "value": "0.01"},
  "native_order": {"order_type": "STOP_LOSS", "trigger_price": "58000"}
}
```

On Binance Spot this example places a market stop against allocated inventory. The fill can be below the trigger price. For `STOP_LOSS_LIMIT`, include a `price` operand and specify `time_in_force`, such as `GTC`. A falling market can skip that limit and leave the order open after activation. Use a rule condition that detects when protection is needed. Every newly eligible decision can place another order if it passes inventory and risk checks.

The action needs a `quantity` operand for an order sized in base units or shares. For a Polymarket FAK or FOK buy, supply a `total_pusd` operand for collateral including fees. For a Binance Spot `MARKET` buy sized in quote currency, set `native_order.quote_order_qty` to the decimal principal and omit `quantity`. The Core reserves a configured quote fee allowance in addition to the principal. Eligible Binance Spot orders sized in base units may specify a decimal `quote_notional_limit` for a venue-enforced principal cap. For orders with a fixed execution limit, supply a `price` operand. For orders without a fixed price, the latest visible execution cut supplies the risk valuation. Use `reduce_only` on a USD-M order that must reduce an existing position.

| Venue | Order types and execution constraints |
| --- | --- |
| Binance Spot | `LIMIT` with GTC, IOC or FOK, `LIMIT_MAKER`, `MARKET`, `STOP_LOSS`, `STOP_LOSS_LIMIT`, `TAKE_PROFIT` and `TAKE_PROFIT_LIMIT`. Eligible forms support stop prices, trailing deltas, icebergs, self-trade prevention, pegged prices and quote caps. Eligible limit orders support SOR. OCO shares one reservation between the two legs. OTO and OTOCO support same-side legs with prefunded working and pending obligations. |
| Binance USD-M | `LIMIT`, `MARKET`, `STOP`, `STOP_MARKET`, `TAKE_PROFIT`, `TAKE_PROFIT_MARKET` and `TRAILING_STOP_MARKET`. Opening `MARKET` and opening `price_match` require an approved visible-book estimate. Native market stops and take-profits may request `close_position` with approved whole-side authority. The native account must match the lane's configured `position_mode`. In `HEDGE`, set `native_order.position_side` to `LONG` or `SHORT`. Myrmeon holds, settles and restores each side independently and evaluates gross exposure. |
| Polymarket CLOB | `GTC` and `GTD` for resting share-sized orders. Use `post_only` with either and Unix-second `expiration` with `GTD`. `FAK` and `FOK` buys use collateral budgets, and sells are share-sized. |

The operator configures USD-M execution policy under `domain.perp_execution_policies`, with the exact `strategy`, `instrument`, and `authority_ref`. Set `opening_risk` to `VISIBLE_BOOK_ESTIMATE` for estimated openings. The default retains hard-limit admission. The estimate uses visible consumed depth for a market order and the exchange-defined book level for `price_match`. It supplies initial risk, margin and fee reservation. Signed working-price evidence changes the reservation for the remaining quantity. Realized fills settle at the reported price, which can exceed the estimate. Unfunded or over-limit exposure restricts additional risk.

For whole-side protection, the operator may include `LONG` or `SHORT` in `close_position_sides` when the grant covers that account side at trigger time. Use `native_order.close_position: true` on the reducing `STOP_MARKET` or `TAKE_PROFIT_MARKET` and omit `quantity`. One-way positions are scoped by the side they reduce. The venue chooses the triggered order quantity. The lane retains responsibility through terminal settlement even if the Worker stops or its dispatch window expires. Triggered quantity discrepancies require account reconciliation.

The venue checks symbol filters and account qualifications. Backtest and simulated Paper do not reproduce venue activation, queueing or whole-side triggers. Deployment still refuses mixed-side OTO/OTOCO, OPO/OPOCO, Spot quote-target sells and unbounded Spot buy debit.

For operator steps and mode boundaries, use [Native lane procedures](../lane-operations.md#native-execution-and-live). Each newly eligible trigger can produce another order. A risk limit or short dispatch deadline is not a total order count.

## Experimental online learning

Built-in online learning is an **Experimental** feature in 2.5.0 development. To keep it off, use a plan without `online.direction_probability` or `online.candle`. Check the exact plan and component versions before activation. Including Candle in the binary does not schedule training. Ordinary EMA and rolling statistics have no model to adopt. Existing mode and permission limits still apply. A changed plan requires a new review.

The direction estimator uses local counters. Candle v2 has one background fit at a time per selected learner inside the strategy Worker. Its window mode refits preprocessing, parameters and optimizer on the frozen rows. Online mode carries state forward across continuous inputs. A gap discards pending work. A retained confirmed model does not make the interrupted stream ready. The MCP `list_components` result includes `experimental_components` for available online learners. See [the operating limits](../adr/0044-experimental-learning.md).

For Python and external Rust strategies using `with_economic_events`, a skipped input preserves the previous snapshot. A successful idle response consumes it. If restore reports `CALLBACK_BASELINE_INCOMPLETE`, use a verified earlier economic snapshot and replay the source history. Do not replace unknown fees or positions with zero. These snapshot changes are separate from ordered fill notifications.

## Candle model options

The user ZIP registers CPU. The build-time `candle-cuda` feature enables a separate source profile, with CUDA device 0 when available. Default/configured values below are specific to `online.candle@1`. Supply integer counts and decimal strings for continuous coefficients. The native F32 operation and resource bounds can be stricter than a numeric field's outer range.

| Group | Option defaults, units and constraints |
| --- | --- |
| Structure | `layers=[]` for a linear readout. Each hidden layer needs a positive integer `width` and defaults to `relu`. Activations `linear`, `relu`, `tanh` or `sigmoid`. The scalar `output` defaults to `linear`. `backend=cpu`. |
| Objective | `loss=mse`, or `huber` with positive `huber_delta=1`, or `bce` requiring direction labels with sigmoid output. `l1=0` and `l2=0` nonnegative. L2 uses half the coefficient times squared weights. |
| Optimizer | `optimizer=sgd`, `momentum=0` or `adamw` with `beta1=0.9`, `beta2=0.999` in [0,1), `epsilon=1e-8` positive and `weight_decay=0` nonnegative. Momentum applies to SGD. Decoupled decay applies to AdamW and uses `1-rate*decay`. Invalid F32/decay products are rejected. |
| Schedule and initialization | `learning_rate=0.01`, `learning_rate_decay=0`, both nonnegative, with inverse-step decay. Zero learning rate intentionally consumes labels without weight movement. `initialization=xavier_uniform`, alternative `he_uniform` or `zero` for a linear readout. `seed=1` with nonnegative signed-integer range. |
| Projection and normalization | `rff_features=0` disables random Fourier features. Positive dimensions require sufficient work/state budget. `rff_gamma=1` is nonnegative and supplies Gaussian scale `sqrt(2*gamma)`. `standardize=true`. Online fits scaling from mature labels and freezes it. Window training refits. |
| Label and horizon | `label=return`, or `value`/`difference` in the bound field unit, or `direction` as a ratio. Returns require positive baseline. `horizon_events=1` positive counts later target occurrences. Alternatively `horizon_ns` positive uses first visible target at/after elapsed ns. `max_source_age_ns=0` defaults to current source occurrence, with binding freshness also applied. |
| Cadence and capacity | `training=online` or `window`, `batch_size=1`, `min_samples=batch_size`, `window_size=128`, `pending_limit=128`, `epochs=1` and `forgetting=1` in [0,1]. Online uses one epoch, with min ≤ batch ≤ window. Event horizon must fit pending capacity. At least one of `train_every_samples`, `train_every_events` or `train_every_ns` must be positive. Default is one batch of produced label samples when there is no explicit event/time threshold. Time is evaluated on observed events. |
| Recovery | `deterministic_worker_recovery` is an explicit CPU Paper opt-in. Window models may have one candidate fit pending. Restore the exact schema, manifest, model and queue/cursor, or use authorized rewarm. |

For a simple component try `{"backend":"cpu","label":"direction","horizon_events":2,"output":"sigmoid","loss":"bce","min_samples":4,"batch_size":4}` with the declared typed sample, label and feature bindings. Inspect matured labels, sample cursor, training steps, prediction unit, state digest and loss. Keep label availability causal. The Worker can be running while learning pauses. An invalid numeric state remains visible and may render the run incomplete or refused. A replay accepting `COMPONENT_INVALID` does so explicitly and retains evidence of the first invalid calculation. [Candle recipes and recovery](../../mcp/CANDLE.md)

## Adaptive decisions

Use the existing component manifest and compose_strategy. All operands read the same decision input and the previous committed state. Use a SET_STATE rule to write the next state. A simple update action is

```json
{"kind":"SET_STATE","name":"line","value":{"kind":"ADAPTIVE_EMA","register":"line","input":{"kind":"BEST_BID"},"period":{"kind":"STATE","name":"period","initial":"10"},"max_period":50}}
```

Declare a separate SET_STATE writer for period. A volatility comparison can choose the next period. Use whole sample counts between 1 and max_period (at most 10000). An unseeded EMA starts at its first valid input. Subsequent updates add twice the difference divided by period plus one, truncating the increment toward zero. Reuse the same EMA operand for this step's comparison, or read the previous line with STATE. For fixed time grids see [interval calculations](../interval.md).

Combine COMPARE and CALC for entry conditions. TARGET_POSITION_IOC sizes the difference from projected inventory. Polymarket native buys require BUY_FAK_BUDGET with a total_pusd operand, for example a fraction of CASH_FREE. Account, market and order checks still apply. ECONOMIC fields are scoped to the strategy. POSITION_AVG_ENTRY_PRICE and POSITION_COST_BASIS use recorded cost. REALIZED_PNL, CASH_RESERVED, PROJECTED_POSITION, PENDING_NET_QUANTITY, OPEN_ORDER_QUANTITY, UNREALIZED_PNL and EXECUTION_SCOPE_EQUITY expose additional ledger and mark information. Missing cost or valuation stays unknown. Scope equity is unsuitable as a total across instruments.

For local exits declare one ALWAYS rule with PROTECT_POSITION_IOC, absolute stop and take price operands and price_offset_bps from 0 to 9999. Use CALC on POSITION_AVG_ENTRY_PRICE for relative levels. Long positions exit against bids and shorts against asks. Stops latch across checkpoints until flat. Take-profit levels are evaluated again on each trigger. Pending exposure blocks another exit. This requires a running strategy, valid quotes and authorization. Fills and prices are never guaranteed.

For a venue conditional order, PLACE_NATIVE_BOUND takes the same fields as PLACE_NATIVE plus dynamic_term with field, value operand and positive decimal string min and max. The template must specify the selected trigger_price, activation_price or callback_rate within bounds. Only one parameter can change at submission. A resting order keeps its terms. Do not combine this action with local protection. Single-execution contracts remain fixed.

For fixed-instrument Workers see [Journal-backed protective legs](../local-order-groups.md).
The service defaults to OUO for eligible STOP and TAKE actions. OCO retires
the opposite leg after a fill. Use the separate operator
[handoff during Close and stop](../wind-down-design.md#declaring-an-exit)
to request cancellation of eligible resting exits before an approved local
reduction. A cancellation request alone releases no inventory.

For a continuous IOC-only variant, compose with native_ioc=true, an exact supported venue and explicit order_deadline_ns. This pins the program digest for LIVE_CONTROLLED and LIVE. Separate authorization remains required. Omit native_ioc for ordinary simulation. Native conditional orders cannot be simulated by pretending they are immediate orders. Test changes on synthetic data before use. A changed program needs its own review.
