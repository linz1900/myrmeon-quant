# Custom strategy inputs and contract handoff

Use the same native rules for order terms, risk checks and accounting. A custom
decision returns named decimal values. A subsequent approved rule decides how
to use those values. Code cannot obtain order authority by returning an order,
a status or a fabricated fill through this interface.

| Authoring route | Offline Replay | Private operator contract |
|---|---|---|
| Declarative graph | Native | Compose and validate a supported execution program |
| Compiled Rust | Native | Same registry entry and source digest in the execution build |
| Python callback | Explicit Replay driver or staged profile | Pin a trusted operator callback or export the supported subset to native rules |
| Standalone Rust process | Staged profile | Pin the exact executable in the private profile |

## Standalone Rust process

Build [the example](../examples/custom-strategy/process/Cargo.toml) independently. The small [SDK](../tools/research/rust-strategy/src/lib.rs) only depends on Serde and JSON. Keep a project's lock file with its sources. Build trusted code outside the workbench.

```powershell
$project = "examples/custom-strategy/process"
cargo build --locked --manifest-path "$project/Cargo.toml" --target-dir "$project/target"
$exe = "$project/target/debug/inventory-target.exe"
$stage = python -B tools/research/prepare_paper_callback.py .\research-profile $exe --language RUST_PROCESS | ConvertFrom-Json
$env:MYRMEON_PAPER_CALLBACK_ROOT = $stage.MYRMEON_PAPER_CALLBACK_ROOT
$stage.source_sha256
```

Use `RUST_PROCESS` as the language, `inventory_target` as the name, version 1 and the **executable** digest as source_sha256. Use the inputs and outputs of `custom_rules` in [run.py](../examples/custom-strategy/run.py). Changing the binary changes the digest. The linked `RUST` option still requires a registry entry. Do not enable python_worker for Rust. Only explicitly pinned execution plans use rust_worker=true. Check the returned mode_compat before reuse.

For local Replay run `myrmeon-replay --strategy-profile --config config.json --out result.json`. The native host uses the same profile contract as Paper. Start the MCP backtest service with the research profile variable to use existing backtest tasks. Neither a strategy request nor an Agent tool may select a command. Only trusted local files belong in the profile. Environment filtering alone does not isolate research code from the logged-in user.

The protocol uses one JSON line each way, up to 16 KiB per line and five seconds per response. The decision deadline can be much shorter. Return only the declared decimal outputs or null, with the same request ID. Send diagnostics outside stdout. Process memory is ephemeral. Use native STATE and SET_STATE for durable logic. A lost or malformed response invalidates that Worker session. Do not replay orders to compensate.

## Decisions and economic changes

Use `myrmeon_strategy.with_economic_events(rules)` before composing an external program to bind previous and current settled quantities, working quantity, cash reservations and quote fees. Enable `funding=True` only when the product exposes settled funding. In Python call `economic_events(frame)`. Rust has `step.changed("settled")?` and equivalent working, reserved, fees and funding keys. The first snapshot represents initial state. Multiple changes between decision ticks can coalesce. These snapshots cannot identify individual fills. Use the Journal or enable individual callbacks below.

### Individual events and restart state

Use [inventory_events.py](../examples/custom-strategy/inventory_events.py) for step/2. The portable decision-only example remains separate so it can also be exported as native rules.

Set `"events": true` on the first CUSTOM_STRATEGY action for PYTHON or RUST_PROCESS. Omit the key for existing step/1 programs. Use staged `--strategy-profile` for Replay. The direct stdio decision driver only supports v1. The program digest changes when opting in. Start a compatible checkpoint for the new program.

In step/2 a decision has a null event. For an observation, inputs are empty and event carries kind, epoch, sequence, order_id, logical time_ns, optional fill_ref and a filtered report. Count only FILL_APPLIED as a fill. Acknowledgements, transport changes, releases and terminal events may refer to the same order. These are individual Core events, not exchange wire packets. Event replies must return empty outputs. Only a later decision can supply named values to native rules.

Python updates frame["state"] and returns {} on observations. Independent Rust uses serve_stateful and step.event(). See the inventory examples. The string starts empty and accepts up to 4096 UTF-8 bytes within the overall frame limit. The Worker checkpoints the returned state, program identity and event cursor together. Replay exposes callback_state_sha256 for comparison. Keep credentials out of state. Missing or incompatible checkpoints require recovery from verified inputs. A duplicate at the last cursor with identical contents is ignored. Conflicts or backwards delivery stop processing. Replayed inputs may call the process again after an interruption, so avoid external side effects. Interpreter globals, files and network activity have no exactly-once guarantee.

Run tools/check_custom_paper.py with --python or --rust-process and a test PostgreSQL installation. tools/check_callback_performance.py measures serial child process round trips separately from the order engine.

Use [IntentMenu](../tools/research/myrmeon_intents.py) at contract creation to expand bounded PLACE, TARGET_POSITION, REDUCE and CLOSE choices into native rules. Code zero means hold. Return decimal strings for intent, amount and price. The Rust SDK includes an intent helper. The compiled menu enforces side, quantity unit, order policy and numeric bounds. Check product restrictions in [the tests](../tools/check_strategy_intents.py). Cancel and replace are not callback actions. Manual cancellation stays on the operator path. A prediction budget and a fixed quantity are different units.

For additional data see [Custom observations](custom-observations.md). A fresh source can affect decisions without becoming an execution target.

## Paper with the same Python source

For generic IOC rules use the same CUSTOM_STRATEGY declaration as Replay.
Supply a positive order_deadline_ns to compose_strategy. Check that mode_compat
contains PAPER. Leave native_ioc and python_worker off for this route.
Programs without a deadline stay Replay-only. The private execution manifest
and prediction immediate replay projection are separate paths.

In the research Python environment prepare a dedicated Paper directory.
Set the environment variable on the parent of the Paper Worker before launch.

```powershell
$profileRoot = Join-Path $PWD "paper-callback"
$staged = python -B tools/research/prepare_paper_callback.py $profileRoot examples/custom-strategy/inventory_target.py | ConvertFrom-Json
$env:MYRMEON_PAPER_CALLBACK_ROOT = $staged.MYRMEON_PAPER_CALLBACK_ROOT
$staged.source_sha256
```

Use that digest for the PYTHON rule. The helper stages trusted source,
the callback host, SDK and interpreter reference. It preserves existing files
and refuses a different runtime in the same directory. The Paper Worker
rejects a directory containing an operator profile. Use the standard Paper
strategy installation and simulated account limits. No exchange credentials
are required. The process can access files accessible to its OS user.
Use an isolated research identity and trusted packages. A timeout or invalid
reply stops the callback session. Reconstruct state from approved registers.

For a managed Paper deployment set `MYRMEON_PAPER_CALLBACK_ROOT` on
the trading service **before** it launches its Workers. Select a controlled
Paper lane whose source binding and account match the plan. Use
`compose_strategy` and review the manifest digest. Submit the returned
request through `submit_strategy_plan` with the existing scoped approval
reference and a unique command ID. Retry the same request with the same ID.
Check active and worker_ready in `get_strategy_versions`. Closing the MCP
client does not stop a service-owned Worker. Read fills and assets with
`get_paper_strategy` and check final completion after a scoped `request_stop`.
An approved digest alone cannot install Python code. Stage it separately.

The source regressions use isolated PostgreSQL and independent processes.
Run from the checkout with paths to the native build and PostgreSQL utilities.

```powershell
python -B tools/check_strategy_matrix.py --bin-dir $NativeBin --pg-bin $PgBin --rust-process $exe --report matrix.json
python -B tools/check_profile_replay.py --bin-dir $NativeBin --rust-process $exe
python -B tools/check_managed_callback.py --bin-dir $NativeBin --pg-bin $PgBin --rust-process $exe
python -B tools/check_managed_callback.py --bin-dir $NativeBin --pg-bin $PgBin
python -B tools/check_supervised_execution.py --bin-dir $NativeBin --pg-bin $PgBin --rust-process $exe --retry-test
python -B tools/check_custom_paper.py --bin-dir $NativeBin --pg-bin $PgBin --python
python -B tools/check_custom_paper.py --bin-dir $NativeBin --pg-bin $PgBin --rust-process $exe
python -B tools/check_custom_paper.py --bin-dir $NativeBin --pg-bin $PgBin --rust-process $exe --supervised
```

The matrix runs the graph, both Rust routes and Python on Spot, USD-M and
prediction claims. It compares both fills, quantities, fee assets and amounts against Replay,
observes the open position and subsequent flat status, and checks the Journal
and remaining reservations. It derives cash from the Paper tape. A separate
Spot protection run reads the persisted group from PostgreSQL with psql.
Optionally run `tools/check_strategy_paper.py` with the same bin and PostgreSQL
paths and `--recovery-tests PATH` pointing to the
matching myrmeon-runtime library test executable. This needs free loopback
port 55436. It terminates the writers and runs the independent joint recovery
test against the isolated PostgreSQL stream and simulated venue tape.
For a synthetic one-unit purchase at 101 and sale at 105, the internal
closed-lot result of 3.895 deducts the exit fee. The entry fee of 0.101
is accounted for separately. Net cash increases by 3.794.

The managed callback test needs the MCP Python dependencies and the matching
list_components and validate_strategy_manifest binaries under the native
build's examples directory. It starts each market with synthetic authority
and no private account. It ends MCP before the first fill and reconnects to
verify the actual Paper cash balance, final checkpoint and Worker exit.

The restart probe changes the staged file before Worker startup and separately
supplies a valid artifact with incompatible step inputs. Startup validation
must block changed bytes without a retry. After readiness the test lane allows
one restart, then requires EXHAUSTED with no orders sent. This does not restore
private variables kept only inside the external process. Put recoverable
decision state in native state registers and reconcile unsettled orders.

Use the component-plan Worker for external programs. The legacy EMA engine
rejects them. Process creation and initial file verification precede readiness.
Readiness does not certify that future steps will complete within the deadline.
If financial inputs change while a decision is in flight, the Service can
reject the stale proposal with ECONOMIC_INPUT_CHANGED. Inspect the receipt,
then evaluate a fresh decision against the updated account.

## Inputs and outputs

Request `get_strategy_language` when developing a strategy. It includes the
local Rust function and strategy registries. The native research action
`rust_functions` returns the same definitions. For a scalar function use
`RUST_CALL` with ordered operands. For a full strategy, put one
`CUSTOM_STRATEGY` action in the first unconditional rule. Supply language,
name, positive version, source_sha256, 1–64 named input operands and 1–32
output names. A missing required input leaves the outputs unavailable for
that decision. Later rules read a value with
`{"kind":"STRATEGY_OUTPUT","name":"target"}`.
Use the existing STATE and SET_STATE registers for checkpointed state.

The [example](../examples/custom-strategy/README.md) reads a bid, position and
three parameters. The engine supplies only declared values and step metadata
through the callback interface. The following Python callback result requests
a numeric target. It carries no account identifier or signing material.

```python
def on_event(frame):
    values = frame["inputs"]
    return {"target": values["position"]}
```

For a runnable example use the complete [callback](../examples/custom-strategy/inventory_target.py).
The Replay driver starts the local binary with `--strategy-stdio`. Each step
includes schema, id, name, version, source_sha256, time_ns and inputs. Numeric
values use decimal strings with at most eight fractional digits. A callback
must return exactly the declared keys. Use None for an unavailable output.
The driver checks identity at every step. Repeated replays must be deterministic.

## From Python research to native rules

```python
from myrmeon_export import export_native

native_rules = export_native(source_file, python_rules)
```

The exporter parses the pinned source file without executing it. It accepts
a Decimal import, one on_event(frame) function, named decimal inputs, comparisons,
and/or/not, early conditional returns and a final output dictionary. It inlines
the selected result at each use and guards mandatory inputs. SELECT evaluates
only its chosen arm. An unknown condition or null arm yields an unavailable value.
Unsupported constructs fail the export. More complex code can use the callback route.

## Trusted operator callback

Compose with python_worker=true at the top level, an explicit order_deadline_ns,
the first unconditional PYTHON action and supported native actions. For a
compatible generic IOC program also set native_ioc=true. Keep the full
source_sha256. Use Import Strategy and select the matching source file in
the desktop. The desktop stages the file by digest. On confirmation it pins
the packaged helpers and direct interpreter in a callback profile. Sealed
profiles use their configured interpreter. Worker checks the file and starts
a persistent interpreter that calls on_event(frame) for each eligible step.
The approved native program consumes the results and applies normal deadlines.
A broken callback, invalid output or timeout stops the callback session.
The five-second communication timeout never extends an order deadline.

Install and verify dependencies separately. A script with a top-level loop
needs an adapter to expose on_event. Keep durable state in STATE and SET_STATE.
Python globals disappear at restart. The Windows Live callback uses the
restricted launcher. Review imports and dependencies as well as strategy code.

Run the converted program on the same frozen data. Compare intents, fills and
ledger before composing an execution contract. The [synthetic builder](../examples/custom-strategy/contract.py)
uses the target as a signal and a separate capped budget for a prediction buy.
The budget does not guarantee a fixed number of shares. The example requests a
sale of free inventory at the current bid under its declared conditions.

## Adding a Rust implementation

In the source checkout, follow
`native/myrmeon-core/src/strategy/custom/inventory_target.rs` for a strategy or
`strategy/rust_extension/relative_change.rs` for a scalar. Register a versioned
definition in the corresponding static registry. Rebuild the validators, Replay
and Worker with the same code. Use the catalog's digest of the exact source bytes.
Do not paste a library path or executable code into a contract. A changed
implementation needs a new version, verification and review.

## Credentials and approval

Use the desktop Accounts page to bind an account once. The operator
selects the account when preparing a [manual contract](manual-live.md). Review
pins the executable rules, account revision, market, financial limits, expiry
and any [wind-down policy](wind-down-design.md). Confirmation uses the existing
native authorization and launch flow. Signing stays in the venue adapter.
A strategy never needs an exchange key file. Changing the approved inputs or
implementation requires a new review.

A source digest identifies bytes. It cannot sandbox code or capture imported
dependencies. Research Python runs with its research process privileges.
Operator callbacks require [the restricted Windows launcher](python-worker-isolation.md).
Linked Rust runs in the native process. Standalone Rust runs in a child process.
Both routes require trusted, reviewed code. Keep the research
identity separate from the operator's protected program and credential storage.

## Budget orders and delayed fills

The [contract example](../examples/custom-strategy/contract.py) tracks a
single entry attempt for a continuous positive signal. An acknowledged budget
order can leave observed inventory at zero while funds are reserved. Check
reserved cash and remember the attempt until the signal clears. This policy
also suppresses immediate retries after rejection. Other strategies must define
their own retry semantics and reconcile unknown orders before acting again.

Use `tools/check_prediction_recovery.py --bin-dir <bin> --pg-bin <postgres-bin>`
with the same Windows interpreter settings as the supervised test, pg8000,
eth-account, the MCP SDK and compiled validation examples. This isolated test
uses synthetic CLOB and chain responses for the graph, Rust and Python. It
checks a budget buy followed by a sale, process loss before acknowledgement,
and partial execution with a lost response. Finality here confirms the trade.
Prediction outcome resolution and redemption are separate events.

## Recovering a user-defined PAPER strategy

Use a managed local shared Spot workspace with a supervised pause, a BACKTEST/PAPER component manifest, an order deadline, no calculation instances and no native program digest. Choose the implementation and review its state transitions **before** validating the strategy. A disconnected Worker cannot opt itself into recovery.

**Trust boundary.** The PAPER Python host runs trusted code with the user's permissions. It is not a sandbox. The same trust requirement applies to a standalone Rust executable. Review both the program and its dependencies. The only persistent callback state should be the supplied state string. Do not depend on globals, random values, system time or files. Never send requests, write external state or route an order from an observation. A process can die after computing a response. An external side effect cannot be rolled back or proven unique by this protocol.

### Stage one of the two examples

From the extracted package root, select a writable private directory outside the package. The commands use a new directory for each demonstration. Use the same prepared Python environment for staging and running the supervised lane.

```powershell
$work = Join-Path (Split-Path -Parent $PWD.Path) ("paper-score-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $work | Out-Null
$tools = Join-Path $PWD.Path 'tools/research'
$prepare = Join-Path $tools 'prepare_paper_callback.py'
$rules = Join-Path $tools 'execution_score.json'
$profile = Join-Path $work 'callback'
```

For [Python](../tools/research/execution_score.py), stage the source file and its [state description](../tools/research/execution_score.json).

```powershell
$language = 'PYTHON'
$programFile = Join-Path $tools 'execution_score.py'
```

For [standalone Rust](../tools/research/rust-strategy/examples/execution_score.rs), build the example from the packaged [SDK](../tools/research/rust-strategy/src/lib.rs). This uses a writable copy, a provisioned Rust toolchain and locally cached dependencies. Keep the [SDK lockfile](../tools/research/rust-strategy/Cargo.lock) in the writable copy. The frozen build uses its exact versions and checksums. Stop if dependencies are unavailable or the build fails.

```powershell
$language = 'RUST_PROCESS'
$sdk = Join-Path $work 'rust-strategy'
Copy-Item -LiteralPath (Join-Path $tools 'rust-strategy') -Destination $sdk -Recurse
$manifest = Join-Path $sdk 'Cargo.toml'
$target = Join-Path $work 'target'
cargo build --frozen --manifest-path $manifest --target-dir $target --example execution_score
if ($LASTEXITCODE) { throw 'Cannot build execution_score' }
$programFile = Join-Path $target 'debug/examples/execution_score.exe'
```

For either choice, [stage the reviewed callback](../tools/research/prepare_paper_callback.py) and build its first unconditional rule.

```powershell
$stage = python -X utf8 -B $prepare $profile $programFile --language $language --replay $rules | ConvertFrom-Json
if ($LASTEXITCODE -or !$stage.paper_replay) { throw 'PAPER profile was not staged' }
$env:MYRMEON_PAPER_CALLBACK_ROOT = $stage.MYRMEON_PAPER_CALLBACK_ROOT
$scoreRule = @{
    id = 'execution_score'
    when = @{kind = 'ALWAYS'}
    action = @{
        kind = 'CUSTOM_STRATEGY'
        language = $language
        name = 'execution_score'
        version = 2
        events = $true
        source_sha256 = $stage.source_sha256
        paper_replay = $stage.paper_replay
        inputs = @{bid = @{kind = 'BEST_BID'}}
        outputs = @('count')
    }
}
$scoreRule | ConvertTo-Json -Depth 32
```

Place this rule first in the program's rules array. Keep the full nested declaration when serializing. Later rules may compare the STRATEGY_OUTPUT named count with a decimal score and apply their own market conditions. Use the environment containing MYRMEON_PAPER_CALLBACK_ROOT when starting the Service and Workers. Perform ordinary validation, installation and supervised PAPER approval. Staging alone cannot start a Worker or authorize a send.

### Define your own deterministic state

Use your own name, version, inputs and outputs with the event-enabled strategy-step/2 SDK. Keep the Rust name and version in serve_stateful consistent with the action. Review a reducer document with schema myrmeon-paper-reducer/1 and an ordered array named registers. Include one to sixteen registers, with at least one FILL_APPLIED transition. Each register maps event names to an operation and a value.

| Key | Meaning |
| --- | --- |
| Event name | ORDER_INSTALLED, TRANSPORT_INSTALLED, ORDER_SENT, ORDER_ACKNOWLEDGED, FILL_APPLIED, ORDER_TERMINAL or RESERVATION_RELEASED |
| op | sum adds to the register, set replaces it, min and max compare with its current value |
| value | A canonical decimal string or an available report field named price, qty, fee, gross_quote, filled_qty or released |

State starts empty. All registers have initial numeric value zero. The first matching event produces a comma-separated string of all register values in declaration order. Use canonical decimals with up to eight fractional places, no trailing fractional zeros and no exponent. Unmatched observations leave state unchanged and still advance the cursor. Each observation must return empty outputs. A decision may read the state and produce the declared outputs but must preserve the state. The declaration is limited to 8,192 bytes after staging and canonical serialization. The same checkpoint, event history and message bounds apply as for the fill-history contract below.

The examples add two points per fill and three per terminal, accumulate executed quantity and retain the last fill price. Three fills of 0.2, 0.2 and 0.6 units with a final price of 102 and two terminals produce the state `12,1,102`. The output named count is the score, 12. For another strategy, change the code and reducer together. A fee reported in an observation is distinct from an account settlement. Do not apply a second posting or invent a separate callback when the account receives a later confirmation.

### What the Service verifies

The approved program binds the complete declaration and original source or executable digest. Python also binds the interpreter executable, profile, reviewed host and SDK. The full Rust executable digest covers the linked SDK implementation. Rebuilding the executable, changing the runtime or editing the declaration can change the contract. Retain the original bytes and profile for an existing pause. Revalidate a changed strategy separately.

During a verified pause the Service accounts for fills and fees and independently computes the expected callback state for the owned observations. The restored Worker starts from the verified checkpoint and must reproduce each step with its actual program. The Service verifies the resulting checkpoint and cursor before activation. Incomplete history, missing fields, overflow, incompatible state, a changed reviewed head or a callback failure blocks continuation. Omission of the declaration leaves a new external event program ineligible. A matching display name gives no rights. Preserve the original checkpoint and reconcile the failure instead of rerunning an ambiguous callback.

The first fresh decision still requires current Worker and Gateway authorization, the right session and generation, an executable book and passing risk checks. If the first decision is NO_ORDER, the first actual write rechecks the approvals and current safety conditions. STOP, revocation or expiry can still prevent that write.

## Recovering reviewed PAPER fill history

An approved shared Spot pause with pending orders can restore an event-driven component plan using the reviewed `paused_fills` version 1 contract. Choose one implementation before composing and installing the strategy. Run the commands from the root of an extracted package in the research Python environment. Choose a writable parent directory. Each example uses a fresh profile beside the package. Staging code does not activate a strategy or authorize sending.

```powershell
$profileDir = Join-Path (Split-Path -Parent $PWD.Path) 'paper-count-py'
$stage = python -X utf8 -B tools/research/prepare_paper_callback.py $profileDir tools/research/paused_fill_count.py | ConvertFrom-Json
$language = 'PYTHON'
```

For the isolated Rust process, use the Worker from the same distribution.

```powershell
$profileDir = Join-Path (Split-Path -Parent $PWD.Path) 'paper-count-rs'
$stage = python -X utf8 -B tools/research/prepare_paper_callback.py $profileDir bin/myrmeon-strategy-worker.exe --language RUST_PROCESS | ConvertFrom-Json
$language = 'RUST_PROCESS'
```

Use the returned root in the parent environment of both Service and Worker. The following builds the first always-on rule of the strategy program. Later rules can compare the `STRATEGY_OUTPUT` named `count` with a decimal value.

```powershell
$env:MYRMEON_PAPER_CALLBACK_ROOT = $stage.MYRMEON_PAPER_CALLBACK_ROOT
$counter = @{
    id = 'fill_counter'
    when = @{kind = 'ALWAYS'}
    action = @{
        kind = 'CUSTOM_STRATEGY'
        name = 'paused_fills'
        version = 1
        language = $language
        events = $true
        source_sha256 = $stage.source_sha256
        inputs = @{bid = @{kind = 'BEST_BID'}}
        outputs = @('count')
    }
}
```

Use a trusted local PAPER workspace. Keep the original profile, Worker version, approved program, book, contract generation, Journal and checkpoint together. A changed executable has a different digest. A matching callback name alone is insufficient. The contract requires a BACKTEST/PAPER manifest with an order deadline, a component plan without calculation instances and no native program digest. Each distinct applied fill advances the count once. A terminal observation records its position. The callback cannot post fees or place an order during catch-up. The state is limited to 4,096 bytes. The recovery projection is bounded to 64 observations and 65,536 bytes in total across eligible owners.

Use the existing supervised pause and resume controls. The Service must prove the pause and subsequent settlement, merge overlap observed by the original owner and check the restored checkpoint. If the verified economic head changes after the recovery candidate is prepared, continuation stays blocked. Preserve the original Worker and Gateway reviews through the next decision and first write. An unexpected disconnect, changed history, unsupported callback or uncertain completion leaves continuation blocked. The Rust implementation runs as a separate process. No build of a developer example is needed. See [callback isolation](python-worker-isolation.md).
