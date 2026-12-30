# Native fault observations and Paper Worker recovery

In the desktop trading records, expand **Fault diagnostics for the current prepared run**. This reads a snapshot for the authorized prepared lane even when a saved installation is selected below. Refresh to load later events. Compare the displayed mode, scope and logical run before attributing a fault. Records without a logical run appear separately as shared evidence. A missing selector, foreign principal or changed service configuration prevents a run-specific result. Partial means a file was unavailable, truncated, malformed, conflicted or exceeded the display bounds. Each of the four standard files contributes at most 128 KiB. The desktop shows at most 30 records per group and never uses a fault observation to authorize recovery.

Each component appends redacted JSONL near an operator-configured runtime path. The diagnostic records observations and progress. Economic responsibility belongs to the native Service/Core, Gateway, trusted venue outcomes and independent Journal. [Operations and storage](capabilities/Modes-and-operations.md)

| Source | Path base for `.faults.jsonl` |
| --- | --- |
| Service, Gateway, Reader/Worker session and Journal progress | Service `status_file` |
| Reader reconnect, gaps and Service publication | Reader `ready_file` |
| Worker checkpoint/restart | Worker `log_path` |
| Journal process and sessions | Journal `ready_file` |
| Supervisor exits and restart | Supervisor configuration |

For example, `service-status.json` maps to `service-status.faults.jsonl`. Fallback fatal output can go beside the config. Restart appends to the same file. A forced stop can leave a final record absent or incomplete. The UI skips malformed data when reading supported paths. Native observations use schema `myrmeon-fault-observation/1`. Time is Unix ns. `observed_at_ns` is the observer's time, and `occurred_at_ns` is nullable. Event identity, scope, reason code and progress may be correlated. Authentication tokens, signatures, secrets, connection strings and request bodies are excluded.

- `RECONNECTED` records restoration of a connection. `PROGRESS_CONFIRMED` records an actual step, such as a Reader write or installation of an advancing durable prefix. A Reader socket write does not alone establish strategy consumption.
- Active depth-refresh attempts are *not* source gaps: timeout, rate-limit, rejected candidate and takeover facts stay in the Reader report `refresh` object, and a successful takeover writes a real `myrmeon-raw-depth-refresh/1` maintenance row to Raw. A gap or reconnect still produces the normal `GAP`/`RECONNECTED` observation and discards any candidate; 429/418 retry timing is reflected by the reported refresh backoff.
- `JOURNAL_PROGRESS` records published, received and durable sequence observation. An approximately five-second durable stall observation is diagnostic and does not replace the normal admission contract.
- `RESTARTED` identifies actual child startup. `EXIT_OBSERVED` records the observed process exit. Neither proves trading is enabled or restored.
- `PROVEN_NOT_SENT` is scoped to its exact operation. `UNKNOWN` retains original responsibility. A venue fill observation and its independent Journal durability are separate.
- `MYRMEON_FAULT_LOG_WRITE_FAILED` is a fixed stderr reason. Native Service also reports diagnostic write failures. Existing management/installation logs, Raw files and economic Journal use their own formats.

The Service can replace its managed Paper Worker inside the same generation when its approval, lease, stop and risk checks still allow it. The replacement retains installation identity, allocation and exact checkpoint, then consumes bounded retained prior input and corresponding account views/receipts. Replay of that private strategy state cannot produce new financial effects. The Service verifies the accepted decision cursor and catches up before opening the new-input boundary. If retained input or matching state is missing, it remains fenced.

Candle online CPU has deterministic per-event publication. CPU window fits default to asynchronous publication. Set `deterministic_worker_recovery=true` for a fixed input boundary when the validated strategy supports it. Otherwise resume only from an exact checkpoint covering the old input head. `ASYNC_MODEL_PUBLICATION_SUFFIX_UNPROVEN` records inability to prove that cut. The separate CUDA build has the exact-checkpoint rule. Existing balances, funds held, order delivery and settlement remain Service/Journal responsibilities during Worker recovery. [Candle recovery](../mcp/CANDLE.md) · [Paper lifecycle](../mcp/LIFECYCLE.md)
