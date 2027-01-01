# Paper strategy lifecycle

The operator runs PostgreSQL Journal, the simulated venue, Reader and Trading Service independently of any MCP connection. The Trading Service starts a sibling compiled `myrmeon-strategy-worker`, owns the one-use Worker session credential and verifies the Worker’s installed manifest, state schema and readiness. The MCP host owns its stdio process. A historical `myrmeon-replay` child runs independently of the client. Its report and durable task survive a client disconnect.

## Current AI Paper flow

For a prepared local Paper service, see [start, shutdown, pause and resume](README.md#tools-added-for-251). Resume uses the approval references required by the operator workflow. The delegation for initial submission described below applies only to that submission path.

For an AI connected through MCP, the only Paper authorization switch is **Desktop → Settings → AI 权限 → 允许管理 Paper 策略**. With `paper` enabled (which automatically enables `research`), call `submit_strategy_plan` with the composed request and a stable `command_id`; **omit `approval_ref`**. The MCP authorization layer derives a short-lived PAPER-only delegation from the exact current lane files and generation, lets the existing `approve-paper` path issue the exact native approval and `deadline_authorization`, and submits in the same call. Then use `get_task` and `get_strategy_versions` / `get_paper_strategy`; `request_paper_activation` accepts just `task_id` and `command_id` and reuses the approval handle issued for that installation. `request_stop` stops only the PAPER lane.

No manual `--delegate-paper-hours`, `approval_ref`, `approvals.json` editing or `deadline_authorization` construction is needed from the user or AI. The native validator, policy, STOP gate, strategy scope, allocation, deadline and Service confirmation still run unchanged. Replacement of an existing version still follows the operator's local approval path; closing `paper` rejects new MCP calls immediately without stopping an already running strategy. The sections below describe the lower-level operator/legacy protocol and remain useful for native diagnostics, not as a prerequisite for the settings switch.

## Configure one Paper lane

For a Python CUSTOM_STRATEGY, stage the pinned source in its dedicated
Paper directory and set MYRMEON_PAPER_CALLBACK_ROOT on the trading service
before launch. The Worker inherits the setting. The MCP client never needs
to remain connected to evaluate a signal. See the [managed Python
example](../docs/custom-strategies.md#paper-with-the-same-python-source)
for the synthetic deployment and reconnection test.

Configure `strategy_management` on the Service with `principal`, an array of allowed `managed_strategies`, and an operator-owned `approvals_file`. Provision each strategy’s risk-domain membership, instrument, permitted data bindings and initial allocation through existing native configuration. Set `principal` on the matching `myrmeon-control` config. Point the MCP process at that control config and the external approvals store. Keep authority files in the operator's directory and give the MCP principal the appropriate scoped access.

The approvals document uses schema `myrmeon-mcp-approvals/1`. An approval entry binds the following fields.

| Field | Bound value |
| --- | --- |
| `approval_ref`, `approved_by`, `expires_at_ns` | An externally issued reference, external approver identity and Unix-nanosecond expiry |
| `action`, `scope`, `mode`, `principal` | `submit_strategy_plan`, `deploy`, `PAPER`, and the management principal |
| `digest`, `risk_domain`, `lane_scope` | Native `validation_digest` of the complete request, assigned domain and connected execution lane |
| `deadline_authorization` | `myrmeon-strategy-execution-authorization/1` with `authorization_ref`, `strategy_id`, `strategy_version`, `manifest_digest`, `max_order_deadline_ns` and current `auth_generation` |
| `replaces_validation_digest`, `releases_stop_command_id` | For replacement, the trusted Service supplies the previous validation digest and the latest scoped STOP for the operator review |
| creator_attribution | Optional description on the trusted Parent approval. Use display_name and, when available, stable_ref for the recorded creator. |

The execution authorization and the validated manifest must agree on identity and generation. The approved maximum bounds the requested strategy-specific order deadline. The Service revalidates the complete strategy artifact using the same compiled validator as research. It verifies data permissions and existing capital ownership before writing the durable installation.

The trusted Service stores the optional creator label, approving principal and source with the exact installed strategy version, manifest digest and installation ID. The workbench displays it as Parent attribution and shows the management submitting principal separately. A version installed without the optional label has no recorded creator. The tool request cannot supply or override this attribution.

## First Paper installation: complete operator approval

The following complete JSON is from a successful isolated first installation. Its references, expiry, digests, identity and generation belong to that run. For a new installation, the authorized operator adds a fresh entry to the configured approvals file, preserving existing entries.

```json
{
  "schema": "myrmeon-mcp-approvals/1",
  "approvals": [
    {
      "approval_ref": "trial-paper2-approval-01",
      "approved_by": "windows-operator:trial",
      "expires_at_ns": 1796942584553384192,
      "action": "submit_strategy_plan",
      "scope": "deploy",
      "mode": "PAPER",
      "principal": "trial-research",
      "digest": "60cbd8b84bf25291a7bd76183008c311c0b3bccf430256a95fe49e892f89db0a",
      "risk_domain": "lane-996370e541584b9490e1",
      "lane_scope": "binance-spot-BTCUSDT",
      "deadline_authorization": {
        "schema": "myrmeon-strategy-execution-authorization/1",
        "authorization_ref": "trial-deadline-auth-01",
        "strategy_id": "trial-paper-v1",
        "strategy_version": "v1",
        "manifest_digest": "a38e9e602a8804e822b940a707dce35af44a16a508e11534008610eb03951db0",
        "max_order_deadline_ns": 2000000000,
        "auth_generation": 1
      }
    }
  ]
}
```

1. Call `compose_strategy` and keep its exact `request` and `validation`. Set the approval's outer `digest` to `validation.validation_digest`. For the nested `manifest_digest`, take the `sha256` of the entry named `manifest` in `validation.digests.values`.
2. Copy the composed strategy ID and version into **deadline_authorization**. Supply the operator-approved maximum order lifetime in nanoseconds and the current lane's `control.auth_generation`. A missing-string error for `strategy_id` can originate inside this nested approval, even when the request already contains the ID.
3. Bind the actual management principal, risk domain and lane scope. Set a fresh unique approval reference, the external approver identity and a future Unix-nanosecond expiry. Keep the deadline authorization reference distinct from the installation approval reference.
4. Call `submit_strategy_plan` with `{"command_id":"YOUR-STABLE-INSTALL-ID","approval_ref":"YOUR-APPROVAL-REF","request": ...}`, substituting the complete returned request object. The SDK structured result contains `task.task_id`. Poll `get_task` using that ID. In its structured result read `task.state` and `deployment`; its text content is a separate flat summary.

### Native control request

For direct native control, the executable takes the generated install document as `--request`, the external reference as `--approval`, and the document's exact `lifecycle_command_id` as `--command-id`. MCP writes the complete document under the principal state directory at `lifecycle/<task_id>.install.json`. Its top-level fields in the tested installation were:

`activate_on_worker_ready`, `approval_ref_sha256_prefix`, `artifact`, `artifact_digest`, `authorization_ref_sha256_prefix`, `component_versions`, `control_protocol`, `data_authorization`, `declared_order_deadline_ns`, `execution_authorization`, `expected_auth_generation`, `lifecycle_command_id`, `manifest_digest`, `no_inherited_positions`, `plan_digest`, `production_execution`, `request_sha256`, `schema`, `state_schema_version`, `strategy_id`, `strategy_version`, `validation_digest`.

The Windows ZIP includes the machine-readable envelope schema in `interfaces/paper-install-request.schema.json` and a complete synthetic Paper example in `interfaces/paper-install-request.example.json`. Both describe the MCP-generated file. The compiled validator and the connected Service check the artifact, approval, generation and economic permissions. The sample's digests and command ID are bound to its original test.

From the extracted package root, with an operator-approved generated request and its corresponding reference:

```powershell
$install = Get-Content -Raw -LiteralPath $requestFile | ConvertFrom-Json
& .\bin\myrmeon-control.exe --config $controlConfig --action install-strategy --request $requestFile --approval $approvalRef --command-id $install.lifecycle_command_id
```

The `artifact` field holds the entire composed request. The outer control message (including the token and approval reference) is assembled by the executable. Preserve the generated identity and authorization bindings. A fresh installation through MCP constructs these fields automatically.

## Install, observe, replace

1. Obtain an externally approved grant for the exact result of `validate_strategy_manifest`. Submit `submit_strategy_plan` with the same `request`, `approval_ref` and a stable `command_id`.
2. Query `get_strategy_versions` to read the actual Worker session and durable version. `INSTALLED` indicates a durable artifact. `WORKER_READY` indicates that a matching Worker completed startup. `ACTIVE` requires a current ready session, a matching generation and an open native gate. If the initial wait ended before Worker readiness, submit `request_paper_activation` with the existing `task_id`, installation approval and a new command identity.
3. Query `get_paper_strategy` with the strategy ID and a section from the advertised schema. Assets and positions come from the native strategy ledger. Spot rows identify inventory lots. Perpetual rows retain the instrument, signed quantity, margin, entry price and realized profit or loss. Fills include native fee records and order identity. Query the `decisions` section with a `strategy_version` for Worker events, component observations, adaptive state and admission receipts as available. Follow its byte cursor for subsequent rows. Query `status` for lane-level control state.
4. Stop the specific strategy using `request_stop`. Retain its `command_id` and durable receipt. Existing positions, fills and outstanding order responsibility stay in the native economic state. Other strategies continue independently when their gates are open.
5. Compose and backtest the next version. Request a separate local replacement approval that reads the prior digest and scoped STOP from the Service. A pending native order, a stale generation, an unavailable restore or a closed parent/lane gate restricts progression. The new installation can resume only its exact strategy scope.
6. After an MCP disconnect, start a new server with the same principal, state directory and trusted control configuration. `get_task` combines durable task history with an authoritative current session query. It reports `UNVERIFIED` for an installed version whose current state cannot be established.

Protect and restore the durable Paper registry alongside the lane checkpoint and revocation files. Failed or missing economic restore leaves the native gates in their protected state. Live venue/send approval uses the separate operator-controlled deployment boundary. The local lifecycle product supports simulated Paper mode.



## Reproduce the operator-to-agent workflow

Run the following command from the source repository (or an extracted source archive) with the locked MCP SDK and a local test PostgreSQL configuration. Choose a new output directory. The probe runs the included executable programs and records the binary hashes with its results.

```powershell
& $myrPython .\mcp\product_probe.py --bin-dir "$myrProgram/bin" --pg-config $isolatedJournalConfig --out $newVerificationDirectory
```

The SDK client observes the Reader, replays two strategy versions against its actual archived events, and adjusts an EMA window and component graph using the first version's fills. A loopback delivery peer forwards one genuine Gateway order, reports its as-yet-unconfirmed outcome, and delays the native venue response. The probe compares the Core's UNKNOWN order and reservations with the venue's separately persisted tape. It tests scoped STOP, blocked replacement, late settlement, a fresh replacement grant, and global STOP across economic recovery. The public receipt is `results.json`. The other run files include local operator configuration and should remain with the operator.

[Install](../INSTALL.md) · [Capabilities](../CAPABILITIES.md)

For a first simulated Paper install under an active operator delegation, call `submit_strategy_plan` with the composed request and a durable command ID. The product resolves the lane generation, issues the exact short-lived approval and submits it in the same call. Reuse the command ID on retry and verify Worker readiness and activation. A new simulated lane can receive delegation through local `prepare --delegate-paper-hours HOURS` after the operator agrees the duration. The grant binds the prepared lane, principal, strategy list, allocations, deadline and original generation.

For a lane without delegation, send the exact composed request to local `approve-paper --lane DIR --input -` on stdin and let the operator confirm the native review. Carry the returned approval into `submit_strategy_plan` yourself. An opted-in operator can add delegation through `approve-paper --delegate-paper-hours HOURS` when the lane has no existing delegation. Ending delegation prevents new receipts. Existing receipts still follow their expiry and native STOP gates.

For a changed strategy version or parameter, compose a new version using its installed strategy ID. Read the current version and obtain authorization to stop that strategy when required. The local `approve-paper --release-strategy-stop` review automatically resolves the old validation digest and exact latest scoped STOP from the Service. The operator explicitly confirms replacement and release. Check the accepted native state and pending order responsibility before reporting activation. Work with the same lane and records after reconnecting.
