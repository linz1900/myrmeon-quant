# Myrmeon Candle online learning

**Experimental feature in 2.5.0 development.** Select a learner explicitly in the plan. Ordinary strategies need no trainer, model confirmation or learning checkpoint. For an ordinary deployment, omit both online learners. Shared host resource and Service verification delays under mixed workloads remain under evaluation. See [the isolation decision](../docs/adr/0044-experimental-learning.md).

A strategy can bind the experimental Rust components online.candle@1 and feature.lag_return@2 into a calculation plan for Backtest or Paper. The Worker updates the model from normalized market events and evaluates the existing rule IR against its published prediction. The strategy's approved execution scope, account state, order deadline, and economic checks still apply.

Lag decision material is explicitly versioned: `feature.lag_return@2` publishes bounded incremental `myrmeon-lag-decision/2` material (fixed logical-sequence leaves with a Merkle root bound to the window length, order and generation) instead of re-folding the whole window each decision. The retired `feature.lag_return@1` decision bytes remain byte-compatible as historical reference evidence, but the installed registry no longer registers `@1`: a plan that still declares `feature.lag_return@1` fails closed as an unsupported component version. New plans, probes and documentation must declare `feature.lag_return@2`.

## CPU in the release

The Windows x64 product package includes the Candle CPU implementation. The CPU feature is also supported by the retained Linux source profile. Strategies that bind online.candle use it from the same installed binaries. Strategies using other components need no Candle configuration.

## Build from source

Use the existing pinned Rust 1.100.1 MSVC toolchain and its native build utilities. The Candle build enables candle-core and candle-nn 0.11.1 with default features disabled, plus optional Serde checkpoint dependencies. Exact resolution is in native/Cargo.lock. Candle is dual licensed MIT or Apache-2.0.

```powershell
$myrBuildRoot = Join-Path $env:LOCALAPPDATA "Myrmeon/source-build"
$env:CARGO_HOME = (Join-Path $myrBuildRoot 'cargo')
$env:CARGO_TARGET_DIR = (Join-Path $myrBuildRoot 'target')
cargo build --release --manifest-path native/Cargo.toml --locked -p myrmeon-core -p myrmeon-runtime --features myrmeon-core/candle,myrmeon-runtime/candle --bins --examples
```

Choose writable directories appropriate for your machine. Cargo uses the public crates.io sparse index on the first run. Add `--offline` after the locked dependencies have been cached. A build without these features omits Candle from its executable dependency graph and discovery catalog.

For a Linux host with Rust 1.100.1 and its native C/C++ build utilities already available, put the build area on a writable volume and run the same Cargo build.

```bash
cd /path/to/myrmeon-source
export MYRMEON_CANDLE_BUILD=/path/to/myrmeon-build
export CARGO_HOME="$MYRMEON_CANDLE_BUILD/cargo-home"
export CARGO_TARGET_DIR="$MYRMEON_CANDLE_BUILD/target"
export CARGO_BUILD_BUILD_DIR="$CARGO_TARGET_DIR/build-work"
export TMPDIR="$MYRMEON_CANDLE_BUILD/tmp"
export XDG_CACHE_HOME="$MYRMEON_CANDLE_BUILD/cache"
export PYTHONPYCACHEPREFIX="$XDG_CACHE_HOME/pycache"
mkdir -p "$CARGO_HOME" "$CARGO_TARGET_DIR" "$TMPDIR" "$XDG_CACHE_HOME"
cargo +1.100.1 build --release --manifest-path native/Cargo.toml --locked -p myrmeon-core -p myrmeon-runtime --features myrmeon-core/candle,myrmeon-runtime/candle --bins --examples
python mcp/candle_probe.py --bin-dir "$CARGO_TARGET_DIR/release" --out "$MYRMEON_CANDLE_BUILD/evidence/sdk"
```

Run the same SDK fixture on Windows or Linux. The CPU component is included in both platform builds. Use an installed Python 3.12 environment with mcp/requirements.lock.txt on either host.

An optional CUDA build enables `myrmeon-core/candle-cuda,myrmeon-runtime/candle-cuda`. Building it requires an already configured compatible CUDA toolkit with nvcc, the matching C/C++ toolchain, and the NVIDIA runtime libraries. A CUDA-enabled build may then declare `"backend": "cuda"` for device 0. Backend selection is explicit and an unavailable device produces an error. The Windows test host had an RTX 5060 Laptop GPU with driver 592.27 and 8,151 MiB reported memory. CPU was verified. The toolkit was absent from PATH and CUDA_PATH, and GPU build and execution remain unverified.

## Compose and run through MCP

Point the local stdio host at the rebuilt binaries with these overrides. See [MCP configuration](README.md) for grants and [Paper lifecycle](LIFECYCLE.md) for operator approval.

| Setting | Example CPU build value |
| --- | --- |
| MYRMEON_MCP_COMPONENTS_BIN | <source-build-target>/release/examples/list_components.exe |
| MYRMEON_MCP_VALIDATOR_BIN | <source-build-target>/release/examples/validate_strategy_manifest.exe |
| MYRMEON_MCP_REPLAY_BIN | <source-build-target>/release/myrmeon-replay.exe |
| MYRMEON_MCP_CONTROL_BIN | <source-build-target>/release/myrmeon-control.exe |
| MYRMEON_MCP_STATE_DIR | <external-user-data>/mcp |

1. Call list_components and check the descriptor in components. Get source aliases, required fields, channels, and authority from list_market_sources, list_datasets, or the approved Paper Reader.
2. Use compose_strategy with an immutable version, source bindings, an execution scope, a calculation plan, and normal decision rules. Bind the learner's required sample and label ports to raw fields. Bind f1 through f8 contiguously to raw fields or declared upstream outputs. In the rule IR, read the instance through `{"kind":"COMPONENT","instance_id":"forecast"}`.
3. Submit the resulting request plus approved dataset selections with submit_backtest. Read get_task and the component_diagnostics field of read_backtest_result. It contains model version, optimizer steps, samples and visible labels, observed label delay, numeric errors, layers whose parameters changed, and training and inference timings.
4. For Paper, use the approved submit_strategy_plan workflow. After the strategy is active, get_paper_strategy with the decisions section exposes version-bound predictions and training diagnostics. Subsequent training runs at the Worker from the declared market facts.

To reproduce the controlled cases with the pinned SDK environment, provide the compiled binary directory and a new evidence directory. An optional local test Journal config adds the native Paper chain on isolated loopback accounts.

```powershell
& $sdkPython .\mcp\candle_probe.py --bin-dir (Join-Path $env:CARGO_TARGET_DIR release) --out $myrCandleOutput
```

For Paper append `--pg-config $loopbackTestJournalConfig`. The probe uses the test configuration's PostgreSQL connection and writes its own generated approvals for isolated Paper only. Its sdk results, per-case reports, process measurements, exact checked manifests, and simulation observations are under the specified evidence directory. The checked strategies use controlled inputs. Their fills measure execution and integration behavior.

| Case | Features and target | Training |
| --- | --- | --- |
| Multivariate online linear | One- and four-event price returns and book imbalance. Bid return over two future target events | One sample per fit, linear output, SGD with momentum and L2 |
| RFF plus ridge | Same three features, bid return over three future target events | Thirty-two seeded RBF Fourier features, linear L2 objective fitted by mini-batch SGD, 96-row rolling window, full model published after background fitting |
| Multilayer classifier | Same three features, whether the bid is higher on the first target event at or after 55 ms | Four-row mini-batches, two hidden layers of sizes 10 and 6, sigmoid output, BCE and resumable AdamW |

Each example has a normal IOC rule conditioned on the current prediction and empty base balance. The probe runs an EMA strategy as a separate Worker and records common cuts handled while the RFF Worker has a pending fit.

## Parameters and behavior

| Parameters | Accepted settings |
| --- | --- |
| layers, output | Each hidden layer has a positive width and a linear, relu, tanh, or sigmoid activation. Empty layers gives a linear readout. The independent output activation defaults to linear. The manifest budgets the selected model shape. |
| loss, huber_delta, l1, l2 | mse, huber, or bce. Huber uses a positive threshold. BCE requires a sigmoid output and direction labels. L1 and L2 penalties on weights are nonnegative. The L2 objective multiplies the sum of squared weights by half the configured factor. |
| optimizer, momentum, beta1, beta2, epsilon, weight_decay | SGD multiplies the previous gradient buffer by nonnegative momentum. AdamW uses betas in [0, 1), positive epsilon, and nonnegative weight decay. Its weight multiplier is one minus the product of learning rate and weight decay. Active coefficients must retain their meaning in F32. |
| learning_rate, learning_rate_decay | Nonnegative initial learning rate and inverse step decay. An explicit zero learning rate keeps the weights fixed while the optimizer consumes labels. Supply decimals as JSON strings or whole numbers. A positive scheduled rate that overflows or rounds to zero produces a numeric error. |
| initialization, seed, standardize | zero for a linear readout, xavier_uniform, or he_uniform. Seed drives deterministic initialization, RFF, and multi-epoch shuffles. Standardization fits from post-label rows, freezes for an online model, and is refit for a window version. |
| rff_features, rff_gamma | Zero dimensions disable the random Fourier projection. Positive dimensions count toward the manifest's memory and work budgets. The model draws the projection from its seed on the first accepted input and checkpoints the matrix and RNG. Nonnegative gamma sets the Gaussian scale to the square root of twice gamma. Zero gamma gives constant features. The scale and drawn coefficients must fit the F32 projection. |
| label | Value and difference predict in the bound label field's unit, including PRICE for a price or price change and QTY for a quantity or quantity change. Return predicts a fractional change from a positive baseline. Direction predicts an up indicator. Both use RATIO. Rules receive the prediction at eight decimal places. |
| horizon_events, horizon_ns | Choose either a count of later visible target events or elapsed nanoseconds on the availability clock. The time horizon uses the first eligible visible target event. |
| max_source_age_ns | Caps cached feature and label-baseline ages along with each binding's freshness_ns. The default is the current source occurrence. |
| training, batch_size, min_samples, epochs | Online gives one bounded mini-batch per trigger. Window refits a complete candidate for the selected positive epoch count. A single background fit may be pending. |
| train_every_samples, train_every_events, train_every_ns | A positive configured threshold can trigger when sufficient labeled rows are available. Time thresholds are evaluated when a market event arrives. |
| window_size, pending_limit, forgetting | The labeled and pending buffers each default to 128 entries. The declared capacities, model shape and training work must fit the manifest. Forgetting in [0, 1] exponentially weights older labels and normalizes within each fitted batch. Zero trains on the latest label only. |

Discovery reports an instance-dependent output unit for the model. Installation resolves it from the bound label and transform, then checks downstream component ports against that unit. Worker values and Replay traces report the resolved unit even during warmup. Version 2 checkpoints store it. Version 1 checkpoints with verified non-delta inputs can restore the original numeric model and acquire the resolved unit. Rebuild models that could have learned from sparse book edits using the recorded source history.

The sampling event freezes features before the future label exists. A label first enters fitting when its declared source makes it visible strictly after the sample. The store retains source cursors, pending samples, mature rows, active model weights and optimizer, RNG, times, standardization, the fixed RFF transform, and the frozen input of any pending window fit. Relative labels use the original fixed-point source values before conversion to Candle F32. Prediction conversion checks range, then rounds ties to even for the rule operand.

A duplicate occurrence does not train again. Dependent gaps invalidate queued labels and suppress signals under the existing Worker quality gate. A new generation prevents labels from spanning the old generation. A blocked or invalid value contributes UNKNOWN to the rule expression. The state envelope binds the plan, manifest, schema, accepted decision cursor and payload digest. Restore uses the existing Worker recovery contract and can resume an interrupted background job from its frozen input. The checkpoint writer coalesces immutable snapshots and durably replaces the previous file on a background thread. The Worker still exports the engine snapshot at receipt and periodic boundaries; outer hex encoding, checksums and file framing are performed by the background writer. Small private-state files use the sealed JSON envelope. Larger files use the versioned MYRMEON-WORKER-STATE/2 local container, with bounded JSON metadata and raw engine-state bytes (up to 256 MiB). This does not change IPC JSON limits or model resource budgets, and is not a separate binary tensor format. Component checkpoints now include per-source observation times; older component-state/2 snapshots cannot prove equivalent restore and must be retained for explicit trusted-input rebuild or a validated migration. Do not clear accepted cursors or overwrite the last readable checkpoint to bypass recovery checks.

Paper serves the latest published model while a window fit runs independently. A completed fit becomes visible on a later eligible market event. Publication timing in Paper depends on actual completion. Backtest joins the same background job at the next eligible event, giving a deterministic publication point for replay. The finite-epoch RFF fit approximates the ridge optimum. The release provides a single scalar output, CPU validation, the optional CUDA build definition, and the existing local Backtest and Paper paths.

## Targeted verification

```powershell
cargo test --release --manifest-path native/Cargo.toml --locked --offline -p myrmeon-core --features candle --lib candle_learning
$env:MYRMEON_CANDLE_TEST_EVIDENCE = $myrCandleEvidence
cargo test --release --manifest-path native/Cargo.toml --locked --offline -p myrmeon-runtime --features candle --test mc_worker_e2e real_worker_restores_candle_trainer_and_ignores_replayed_market_occurrences
```

[Candle upstream](https://github.com/huggingface/candle)

[Strategies and learning](../docs/capabilities/Strategy-and-learning.md) · [Capabilities](../CAPABILITIES.md)

### Checkpoint preparation and learning threads (Round8 candidate)

The normal Worker checkpoint path freezes one owned component/engine image at an
ordered input boundary. The existing bounded Writer selects the image and renders
its full checkpoint, encodes and seals it, and writes it durably. Frozen Candle
images share immutable parameter, optimizer, projection and training-job data;
mutable sample windows are still copied at freeze time. Rolling/Lag checkpoint
rows are frozen as typed values before background encoding. Small components
retain their existing small snapshot path. Recovery/catch-up proof may still
render a synchronous checkpoint. No extra per-event executor/IPC hop is added.

Window training prepares the inference network and model digest in its existing
background thread before publication. Online training still has its original
synchronous behavior, and deterministic Window mode still waits at its defined
publication boundary. These are explicit outstanding execution/recovery tasks,
not claims of nonblocking training. Current per-receipt freeze requests remain
because managed replay history is bounded; dropping them without preserving the
recoverable suffix is not safe. Ordinary inference and component ordering remain
synchronous. Memory estimates include additional frozen-image coexistence; a
previously tight manifest may need explicit review of its authorized resource
limits. No automatic limit relaxation is performed.
