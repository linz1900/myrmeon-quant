// Private stdio bridge host. The renderer sees typed commands, each with its
// own validated payload; it can never name a method, program, path, environment,
// SQL statement or credential (tauri-architecture / tauri-security).
mod funding;

use serde::Serialize;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::Mutex;
use std::time::Duration;
use tauri::{Emitter, Manager};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;
use tauri_plugin_clipboard_manager::ClipboardExt;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

struct Bridge {
    child: Child,
    stdin: ChildStdin,
    responses: Receiver<String>,
    next_id: u64,
}

#[derive(Serialize)]
pub struct BridgeError {
    code: String,
    detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    context: Option<Value>,
}

impl BridgeError {
    fn new(code: &str, detail: impl Into<String>) -> Self {
        BridgeError {
            code: code.to_string(),
            detail: detail.into().chars().take(300).collect(),
            context: None,
        }
    }
}

impl Bridge {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, BridgeError> {
        self.next_id += 1;
        let id = self.next_id;
        let request = json!({ "id": id, "method": method, "params": params });
        let line = serde_json::to_string(&request)
            .map_err(|error| BridgeError::new("REQUEST_ENCODE_FAILED", error.to_string()))?;
        self.stdin
            .write_all(format!("{line}\n").as_bytes())
            .and_then(|_| self.stdin.flush())
            .map_err(|error| BridgeError::new("BRIDGE_UNAVAILABLE", error.to_string()))?;
        // Frames without a numeric id are adapter events (e.g. the readiness
        // announcement). They are skipped; a mismatched request id is an error.
        let mut reply: Value;
        let mut ignored = 0;
        loop {
            let raw = self
                .responses
                .recv_timeout(REQUEST_TIMEOUT)
                .map_err(|error| match error {
                    RecvTimeoutError::Timeout => BridgeError::new("BRIDGE_TIMEOUT", "no reply in time"),
                    RecvTimeoutError::Disconnected => BridgeError::new("BRIDGE_UNAVAILABLE", "bridge exited"),
                })?;
            reply = serde_json::from_str(&raw)
                .map_err(|error| BridgeError::new("BRIDGE_REPLY_INVALID", error.to_string()))?;
            match reply.get("id").and_then(Value::as_u64) {
                Some(value) if value == id => break,
                Some(_) => return Err(BridgeError::new("BRIDGE_REPLY_MISMATCH", "")),
                None => {
                    ignored += 1;
                    if ignored > 8 {
                        return Err(BridgeError::new("BRIDGE_PROTOCOL_INVALID", "too many adapter events"));
                    }
                }
            }
        }
        if reply.get("ok").and_then(Value::as_bool) == Some(true) {
            return Ok(reply.get("result").cloned().unwrap_or(Value::Null));
        }
        let error = reply.get("error").cloned().unwrap_or(Value::Null);
        let mut error = BridgeError::new(
            error.get("code").and_then(Value::as_str).unwrap_or("BRIDGE_FAULT"),
            error.get("detail").and_then(Value::as_str).unwrap_or_default(),
        );
        if let Some(context) = reply.pointer("/error/context").filter(|value| value.is_object()) {
            error.context = Some(context.clone());
        }
        Err(error)
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        // Stopping a UI bridge never sends STOP to a native lane or its supervisor.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn python_path() -> PathBuf {
    std::env::var_os("MYRMEON_DESKTOP_PYTHON")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("python"))
}

fn bridge_script() -> PathBuf {
    if let Some(configured) = std::env::var_os("MYRMEON_DESKTOP_BRIDGE") {
        return PathBuf::from(configured);
    }
    // The debug build may use its compile-time manifest directory; the release binary must
    // never embed a build-machine absolute path, so it resolves the dev-tree bridge relative
    // to the executable and current directory instead.
    #[cfg(debug_assertions)]
    {
        let dev = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../bridge/workbench_bridge.py");
        return dev.canonicalize().unwrap_or(dev);
    }
    #[cfg(not(debug_assertions))]
    {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Ok(executable) = std::env::current_exe() {
            if let Some(dir) = executable.parent() {
                candidates.push(dir.join("../../bridge/workbench_bridge.py"));
                candidates.push(dir.join("../bridge/workbench_bridge.py"));
            }
        }
        if let Ok(cwd) = std::env::current_dir() {
            candidates.push(cwd.join("../bridge/workbench_bridge.py"));
            candidates.push(cwd.join("desktop/bridge/workbench_bridge.py"));
        }
        for candidate in candidates {
            if let Ok(resolved) = candidate.canonicalize() {
                return resolved;
            }
        }
        PathBuf::from("../bridge/workbench_bridge.py")
    }
}

// Explorer starts the executable without the launcher's environment. Pin the
// same saved profile for the window lifetime. Only configure the bridge child.
fn desktop_bridge() -> Result<(Command, PathBuf), String> {
    #[cfg(windows)]
    if std::env::var_os("MYRMEON_DESKTOP_ROOT").is_none()
        && std::env::var_os("MYRMEON_OPERATOR_ROOT").is_none()
    {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let program = exe.parent().and_then(|p| p.parent()).ok_or("Missing desktop directory")?;
        let script = program.join("desktop/bridge/workbench_bridge.py");
        if script.is_file() && program.join("scripts/Myrmeon.py").is_file() {
            if program.join("../operator-profile.json").exists() {
                return Err("Use the sealed operator launcher for this profile".into());
            }
            static PROFILE: std::sync::OnceLock<Result<Value, String>> = std::sync::OnceLock::new();
            let profile = PROFILE.get_or_init(|| {
                let home = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("Missing LocalAppData")?)
                    .join("Myrmeon");
                let file = home.join("desktop-entry-v1.json");
                if !file.exists() {
                    return Ok(json!({"schema":"myrmeon-desktop-entry/1","ConfigRoot":home.join("config"),
                        "DataRoot":home.join("data"),"Python":home.join("python312/Scripts/python.exe")}));
                }
                let text = std::fs::read_to_string(file).map_err(|e| e.to_string())?;
                serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| e.to_string())
            }).as_ref().map_err(Clone::clone)?;
            if profile["schema"] != "myrmeon-desktop-entry/1" {
                return Err("Unexpected desktop entry version".into());
            }
            let path = |key: &str| profile[key].as_str().map(PathBuf::from).filter(|v| v.is_absolute())
                .ok_or_else(|| format!("Missing desktop setting: {key}"));
            let config = path("ConfigRoot")?;
            let data = path("DataRoot")?;
            let python = path("Python")?;
            if !python.is_file() {
                return Err("Configure desktop Python with Start-Myrmeon-Desktop.ps1".into());
            }
            let storage = if profile["StorageConfig"].as_str().unwrap_or("").is_empty() {
                config.join("storage.json")
            } else { path("StorageConfig")? };
            let bin = program.join("bin");
            let mut cmd = Command::new(&python);
            for (key, _) in std::env::vars_os() {
                let name = key.to_string_lossy().to_ascii_uppercase();
                if name.starts_with("MYRMEON_") && name != "MYRMEON_EXCHANGE_PROXY" {
                    cmd.env_remove(key);
                }
            }
            cmd.current_dir(program)
                .env("MYRMEON_DESKTOP_ROOT", program)
                .env("MYRMEON_DESKTOP_PYTHON", python)
                .env("MYRMEON_DESKTOP_CONFIG_ROOT", &config)
                .env("MYRMEON_DATA_ROOT", data)
                .env("MYRMEON_STORAGE_CONFIG", storage)
                .env("MYRMEON_MCP_PRINCIPAL", "local-research")
                .env("MYRMEON_UI_BIN_DIR", &bin);
            for (key, file) in [
                ("DESKTOP_STATE","desktop"), ("MCP_GRANT_FILE","grants.json"),
                ("MCP_CONTROL_CONFIG","control.json"), ("MCP_RESEARCH_CATALOG","research-catalog.json"),
                ("MCP_BACKTEST_PRESETS","backtest-presets.json"), ("MCP_STATE_DIR","runtime/mcp"),
                ("MCP_STRATEGY_STATE_DIR","runtime/strategies"), ("MCP_AUDIT_LOG","runtime/logs/mcp-audit.jsonl"),
                ("UI_ORDER_CACHE_DIR","runtime/ui/order-cache"),
            ] {
                cmd.env(format!("MYRMEON_{key}"), config.join(file));
            }
            if config.join("approvals.json").is_file() {
                cmd.env("MYRMEON_MCP_APPROVAL_FILE", config.join("approvals.json"));
            }
            for (key, file) in [
                ("DESKTOP_CONTROL","myrmeon-control"), ("MCP_CONTROL_BIN","myrmeon-control"),
                ("MCP_SUPERVISOR_BIN","myrmeon-supervisor"), ("MCP_REPLAY_BIN","myrmeon-replay"),
                ("MCP_READER_BIN","myrmeon-reader"), ("MCP_COMPONENTS_BIN","examples/list_components"),
                ("MCP_VALIDATOR_BIN","examples/validate_strategy_manifest"),
            ] {
                cmd.env(format!("MYRMEON_{key}"), bin.join(format!("{file}.exe")));
            }
            return Ok((cmd,script));
        }
    }
    Ok((Command::new(python_path()), bridge_script()))
}

fn spawn_bridge() -> Result<Bridge, String> {
    let (mut command, script) = desktop_bridge()?;
    if !script.is_file() {
        return Err(format!("bridge script not found: {}", script.display()));
    }
    command.args(["-I", "-B"]);
    command
        .args(["-u", script.to_string_lossy().as_ref()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    // This window is a GUI process, so a console-subsystem interpreter would otherwise
    // receive a console of its own next to the desktop. The bridge writes its
    // diagnostics to the desktop log file, so the extra window only hides information.
    // The attribute keeps the flag Windows-only; other platforms spawn as before.
    // Credential entry is a separate, deliberately visible window and is not spawned here.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("cannot start bridge: {error}"))?;
    let stdout = child.stdout.take().ok_or("bridge stdout unavailable")?;
    let stdin = child.stdin.take().ok_or("bridge stdin unavailable")?;
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            match line {
                Ok(text) if !text.trim().is_empty() => {
                    if tx.send(text).is_err() {
                        break;
                    }
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
    });
    let bridge = Bridge {
        child,
        stdin,
        responses: rx,
        next_id: 0,
    };
    Ok(bridge)
}

struct BridgeState(Mutex<Option<Bridge>>);

struct ExportState(Mutex<Option<PathBuf>>);

fn with_bridge<T>(
    state: &tauri::State<'_, BridgeState>,
    method: &str,
    params: Value,
    apply: impl FnOnce(Value) -> Result<T, BridgeError>,
) -> Result<T, BridgeError> {
    let mut guard = state
        .0
        .lock()
        .map_err(|_| BridgeError::new("BRIDGE_UNAVAILABLE", "bridge state poisoned"))?;
    if guard.is_none() {
        *guard = Some(spawn_bridge().map_err(|detail| BridgeError::new("BRIDGE_UNAVAILABLE", detail))?);
    }
    let outcome = guard
        .as_mut()
        .expect("bridge present")
        .call(method, params);
    let reply = match outcome {
        Ok(reply) => reply,
        Err(error) => {
            // A timed-out or desynchronised bridge keeps a stale reply in its pipe.
            // Drop the child so the next call starts from a clean protocol state.
            if error.code.starts_with("BRIDGE_") {
                *guard = None;
            }
            return Err(error);
        }
    };
    apply(reply)
}

fn valid_capture_key(value: &str) -> bool {
    !value.is_empty() && value.len() <= 64 && value.chars().all(|c| c.is_ascii_alphanumeric())
}

fn valid_task_id(value: &str) -> bool {
    value.len() == 29
        && value.starts_with("task-")
        && value[5..].chars().all(|c| c.is_ascii_hexdigit())
}

fn valid_step(step: Option<u32>) -> Result<Option<u32>, BridgeError> {
    match step {
        None => Ok(None),
        Some(ms) if (1_000..=86_400_000).contains(&ms) => Ok(Some(ms)),
        Some(_) => Err(BridgeError::new("INVALID_INTERVAL", "1000..=86400000 ms")),
    }
}

#[tauri::command]
fn captures_list(state: tauri::State<'_, BridgeState>) -> Result<Value, BridgeError> {
    with_bridge(&state, "captures.list", json!({}), Ok)
}

#[tauri::command]
fn captures_history(
    state: tauri::State<'_, BridgeState>,
    key: String,
    channel: Option<String>,
    step_ms: Option<u32>,
) -> Result<Value, BridgeError> {
    if !valid_capture_key(&key) {
        return Err(BridgeError::new("CAPTURE_KEY_INVALID", ""));
    }
    let channel = match channel.as_deref() {
        None => "INDIVIDUAL_TRADE",
        Some("INDIVIDUAL_TRADE") | Some("TRADE") => channel.as_deref().unwrap(),
        Some(_) => return Err(BridgeError::new("TRADE_CHANNEL_REQUIRED", "")),
    };
    let step = valid_step(step_ms)?;
    let mut params = json!({ "key": key, "channel": channel });
    if let Some(step) = step {
        params["step_ms"] = json!(step);
    }
    with_bridge(&state, "captures.history", params, Ok)
}

fn valid_command_id(value: &str) -> bool {
    value.len() == 37
        && value.starts_with("desk-")
        && value[5..].chars().all(|c| c.is_ascii_hexdigit())
}

#[tauri::command]
fn research_prepare_example(state: tauri::State<'_, BridgeState>) -> Result<Value, BridgeError> {
    with_bridge(&state, "research.prepare_example", json!({}), Ok)
}

#[tauri::command]
fn research_submit(state: tauri::State<'_, BridgeState>, submit: Value) -> Result<Value, BridgeError> {
    if !submit.is_object() {
        return Err(BridgeError::new("SUBMIT_INVALID", "object required"));
    }
    let encoded = serde_json::to_vec(&submit)
        .map_err(|error| BridgeError::new("SUBMIT_INVALID", error.to_string()))?;
    if encoded.len() > 65_536 {
        return Err(BridgeError::new("SUBMIT_TOO_LARGE", ""));
    }
    with_bridge(&state, "research.submit", json!({ "submit": submit }), Ok)
}

#[tauri::command]
async fn research_cancel(
    state: tauri::State<'_, BridgeState>,
    task_id: String,
) -> Result<Value, BridgeError> {
    if !valid_task_id(&task_id) {
        return Err(BridgeError::new("TASK_ID_REQUIRED", "task-<24 hex>"));
    }
    with_bridge(&state, "research.cancel", json!({ "task_id": task_id }), Ok)
}

#[tauri::command]
fn research_activity(
    state: tauri::State<'_, BridgeState>,
    command_id: String,
) -> Result<Value, BridgeError> {
    if !valid_command_id(&command_id) {
        return Err(BridgeError::new("COMMAND_ID_INVALID", "desk-<32 hex>"));
    }
    with_bridge(&state, "research.activity", json!({ "command_id": command_id }), Ok)
}

#[tauri::command]
fn research_pending(state: tauri::State<'_, BridgeState>) -> Result<Value, BridgeError> {
    with_bridge(&state, "research.pending", json!({}), Ok)
}

#[tauri::command]
fn research_experiments(state: tauri::State<'_, BridgeState>, action: String, input: Value) -> Result<Value, BridgeError> {
    with_bridge(&state, "research.experiments", json!({"action": action, "input": input}), Ok)
}

#[tauri::command]
fn research_runs(state: tauri::State<'_, BridgeState>, strategy_id: Option<String>) -> Result<Value, BridgeError> {
    with_bridge(&state, "research.runs", json!({"strategy_id": strategy_id}), Ok)
}

#[tauri::command]
fn research_report(
    state: tauri::State<'_, BridgeState>,
    task_id: String,
    step_ms: Option<u32>,
) -> Result<Value, BridgeError> {
    if !valid_task_id(&task_id) {
        return Err(BridgeError::new("TASK_ID_REQUIRED", "task-<24 hex>"));
    }
    let step = valid_step(step_ms)?;
    let mut params = json!({ "task_id": task_id });
    if let Some(step) = step {
        params["step_ms"] = json!(step);
    }
    with_bridge(&state, "research.report", params, Ok)
}

#[tauri::command]
fn bridge_hello(state: tauri::State<'_, BridgeState>) -> Result<Value, BridgeError> {
    with_bridge(&state, "hello", json!({}), Ok)
}

#[tauri::command]
fn research_datasets(state: tauri::State<'_, BridgeState>) -> Result<Value, BridgeError> {
    with_bridge(&state, "research.datasets", json!({}), Ok)
}

#[tauri::command]
fn research_dataset_register(
    state: tauri::State<'_, BridgeState>,
    dataset_id: String,
    label: String,
    format: String,
    provenance: String,
    rules_version: String,
    binding: Value,
    content_base64: String,
) -> Result<Value, BridgeError> {
    if dataset_id.is_empty() || dataset_id.len() > 64 {
        return Err(BridgeError::new("DATASET_ID_INVALID", "1..=64 characters"));
    }
    if label.trim().is_empty() || label.len() > 160 || provenance.trim().is_empty() || rules_version.trim().is_empty() {
        return Err(BridgeError::new("DATASET_METADATA_INVALID", ""));
    }
    if !binding.is_object() {
        return Err(BridgeError::new("BINDING_INVALID", "object required"));
    }
    if content_base64.is_empty() || content_base64.len() > 750_000 {
        return Err(BridgeError::new("CONTENT_TOO_LARGE", "max 512 KiB decoded"));
    }
    with_bridge(
        &state,
        "research.dataset_register",
        json!({
            "dataset_id": dataset_id, "label": label, "format": format,
            "provenance": provenance, "rules_version": rules_version,
            "binding": binding, "content_base64": content_base64
        }),
        Ok,
    )
}

#[tauri::command]
fn research_strategies(state: tauri::State<'_, BridgeState>) -> Result<Value, BridgeError> {
    with_bridge(&state, "research.strategies", json!({}), Ok)
}

#[tauri::command]
fn research_strategy_compose(
    state: tauri::State<'_, BridgeState>,
    definition: Value,
) -> Result<Value, BridgeError> {
    if !definition.is_object() {
        return Err(BridgeError::new("STRATEGY_DEFINITION_INVALID", "object required"));
    }
    let encoded = serde_json::to_vec(&definition)
        .map_err(|error| BridgeError::new("STRATEGY_DEFINITION_INVALID", error.to_string()))?;
    if encoded.len() > 262_144 {
        return Err(BridgeError::new("STRATEGY_DEFINITION_TOO_LARGE", ""));
    }
    with_bridge(&state, "research.strategy_compose", json!({ "definition": definition }), Ok)
}

#[tauri::command]
fn research_targets(state: tauri::State<'_, BridgeState>) -> Result<Value, BridgeError> {
    with_bridge(&state, "research.targets", json!({}), Ok)
}

#[tauri::command]
fn research_target_register(
    state: tauri::State<'_, BridgeState>,
    target_id: String,
    execution_scope: Value,
    base: String,
    quote: String,
    capital: String,
    fee_bps: u32,
    prediction_settlement: Option<Value>,
) -> Result<Value, BridgeError> {
    if target_id.is_empty() || target_id.len() > 64 || !execution_scope.is_object() {
        return Err(BridgeError::new("TARGET_INVALID", "id and scope required"));
    }
    if !(0..=10_000).contains(&fee_bps) {
        return Err(BridgeError::new("TARGET_FEE_INVALID", "0..=10000"));
    }
    with_bridge(
        &state,
        "research.target_register",
        json!({"target_id": target_id, "execution_scope": execution_scope,
               "base": base, "quote": quote, "capital": capital, "fee_bps": fee_bps,
               "prediction_settlement": prediction_settlement}),
        Ok,
    )
}

#[tauri::command]
fn settings_snapshot(state: tauri::State<'_, BridgeState>) -> Result<Value, BridgeError> {
    with_bridge(&state, "settings.snapshot", json!({}), Ok)
}

#[tauri::command]
fn settings_proxy_set(state: tauri::State<'_, BridgeState>, value: String) -> Result<Value, BridgeError> {
    if !(value == "direct" || (value.starts_with("http://") && value.len() <= 264)) {
        return Err(BridgeError::new("PROXY_INVALID", "direct or http://host:port"));
    }
    with_bridge(&state, "settings.proxy_set", json!({ "value": value }), Ok)
}

#[tauri::command]
fn settings_resources(state: tauri::State<'_, BridgeState>) -> Result<Value, BridgeError> {
    with_bridge(&state, "settings.resources", json!({}), Ok)
}

#[tauri::command]
fn settings_activity(state: tauri::State<'_, BridgeState>) -> Result<Value, BridgeError> {
    with_bridge(&state, "settings.activity", json!({}), Ok)
}

#[tauri::command]
fn settings_storage(state: tauri::State<'_, BridgeState>) -> Result<Value, BridgeError> {
    with_bridge(&state, "settings.storage", json!({}), Ok)
}

#[tauri::command]
fn settings_update(state: tauri::State<'_, BridgeState>, preferences: Value) -> Result<Value, BridgeError> {
    if !preferences.is_object() {
        return Err(BridgeError::new("PREFERENCES_INVALID", "object required"));
    }
    with_bridge(&state, "settings.update", json!({ "preferences": preferences }), Ok)
}

#[tauri::command]
fn settings_preferences(state: tauri::State<'_, BridgeState>) -> Result<Value, BridgeError> {
    with_bridge(&state, "settings.preferences", json!({}), Ok)
}

#[tauri::command]
fn settings_probe(state: tauri::State<'_, BridgeState>) -> Result<Value, BridgeError> {
    with_bridge(&state, "settings.probe", json!({}), Ok)
}

#[tauri::command]
fn ai_permissions_get(state: tauri::State<'_, BridgeState>) -> Result<Value, BridgeError> {
    with_bridge(&state, "settings.ai_permissions", json!({}), Ok)
}

#[tauri::command]
fn ai_permissions_set(
    state: tauri::State<'_, BridgeState>,
    values: Value,
    expected_revision: Option<String>,
) -> Result<Value, BridgeError> {
    with_bridge(
        &state,
        "settings.ai_permissions_set",
        json!({ "values": values, "expected_revision": expected_revision }),
        Ok,
    )
}

#[tauri::command]
fn accounts_status(state: tauri::State<'_, BridgeState>) -> Result<Value, BridgeError> {
    with_bridge(&state, "accounts.status", json!({}), Ok)
}

#[tauri::command]
fn accounts_observations(state: tauri::State<'_, BridgeState>) -> Result<Value, BridgeError> {
    with_bridge(&state, "accounts.observations", json!({}), Ok)
}

#[tauri::command]
fn accounts_refresh(state: tauri::State<'_, BridgeState>, account: String) -> Result<Value, BridgeError> {
    if account.is_empty() || account.len() > 64
        || !account.chars().all(|c| c.is_ascii_alphanumeric() || "._:-".contains(c)) {
        return Err(BridgeError::new("ACCOUNT_ID_INVALID", ""));
    }
    with_bridge(&state, "accounts.refresh", json!({ "account": account }), Ok)
}

#[tauri::command]
fn accounts_setup_start(
    state: tauri::State<'_, BridgeState>,
    venue: String,
    product: String,
    account: Option<String>,
) -> Result<Value, BridgeError> {
    let allowed = matches!((venue.as_str(), product.as_str()),
        ("binance", "SPOT") | ("binance", "PERP") | ("polymarket", "PREDICTION"));
    if !allowed {
        return Err(BridgeError::new("ACCOUNT_SETUP_INVALID", "unsupported venue/product"));
    }
    if let Some(name) = account.as_deref() {
        if name.is_empty() || name.len() > 64
            || !name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_') {
            return Err(BridgeError::new("ACCOUNT_ID_INVALID", "lowercase letters, digits, - and _"));
        }
    }
    with_bridge(&state, "accounts.setup_start",
                json!({ "venue": venue, "product": product, "account": account }), Ok)
}

#[tauri::command]
fn research_reports(state: tauri::State<'_, BridgeState>) -> Result<Value, BridgeError> {
    with_bridge(&state, "research.reports", json!({}), Ok)
}

#[tauri::command]
fn research_report_md(state: tauri::State<'_, BridgeState>, id: String, sha256: Option<String>) -> Result<Value, BridgeError> {
    let valid = id.len() <= 300
        && id.ends_with(".md")
        && !id.starts_with('/')
        && !id.contains('\\')
        && id.split('/').all(|part| !part.is_empty() && part != "." && part != "..")
        && id.chars().all(|c| c.is_alphanumeric() || "._- /".contains(c));
    if !valid {
        return Err(BridgeError::new("REPORT_ID_INVALID", ""));
    }
    with_bridge(&state, "research.report_md", json!({ "id": id, "sha256": sha256 }), Ok)
}

fn report_id_valid(id: &str) -> bool {
    id.len() <= 300
        && id.ends_with(".md")
        && !id.starts_with('/')
        && !id.contains('\\')
        && id.split('/').all(|part| !part.is_empty() && part != "." && part != "..")
        && id.chars().all(|c| c.is_ascii_alphanumeric() || "._- /".contains(c))
}

#[tauri::command]
async fn research_report_export(
    app: tauri::AppHandle,
    state: tauri::State<'_, BridgeState>,
    exports: tauri::State<'_, ExportState>,
    id: String,
) -> Result<Value, BridgeError> {
    if !report_id_valid(&id) {
        return Err(BridgeError::new("REPORT_ID_INVALID", ""));
    }
    // The original document is read-only; only the backend writes a copy, and only
    // to the exact path the operator chose in the trusted native save dialog.
    let document = with_bridge(&state, "research.report_document", json!({ "id": id }), |value| {
        value
            .get("markdown")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| BridgeError::new("REPORT_REPLY_INVALID", "no document"))
    })?;
    let default_name = id.rsplit('/').next().unwrap_or("report.md").to_string();
    let (sender, receiver) = mpsc::channel();
    app.dialog()
        .file()
        .set_file_name(&default_name)
        .add_filter("Markdown", &["md"])
        .save_file(move |path| {
            let _ = sender.send(path);
        });
    let picked = match tauri::async_runtime::spawn_blocking(move || receiver.recv().ok()).await {
        Ok(value) => value.flatten(),
        Err(error) => return Err(BridgeError::new("EXPORT_DIALOG_FAILED", &error.to_string())),
    };
    let Some(picked) = picked else {
        return Ok(json!({ "saved": false }));
    };
    let mut destination = picked
        .into_path()
        .map_err(|error| BridgeError::new("EXPORT_PATH_INVALID", &error.to_string()))?;
    if destination.extension().is_none() {
        destination.set_extension("md");
    }
    let markdown = destination
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case("md"));
    if !markdown {
        return Err(BridgeError::new("EXPORT_PATH_INVALID", "choose a .md destination"));
    }
    std::fs::write(&destination, document.as_bytes())
        .map_err(|error| BridgeError::new("EXPORT_WRITE_FAILED", &error.to_string()))?;
    if let Ok(mut guard) = exports.0.lock() {
        *guard = Some(destination.clone());
    }
    Ok(json!({
        "saved": true,
        "path": destination.to_string_lossy(),
        "bytes": document.len()
    }))
}

#[tauri::command]
fn research_report_copy(
    app: tauri::AppHandle,
    state: tauri::State<'_, BridgeState>,
    id: String,
) -> Result<Value, BridgeError> {
    if !report_id_valid(&id) {
        return Err(BridgeError::new("REPORT_ID_INVALID", ""));
    }
    let document = with_bridge(&state, "research.report_md", json!({ "id": id }), |value| {
        value
            .get("markdown")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| BridgeError::new("REPORT_REPLY_INVALID", "no document"))
    })?;
    app.clipboard()
        .write_text(document)
        .map_err(|error| BridgeError::new("CLIPBOARD_WRITE_FAILED", &error.to_string()))?;
    Ok(json!({ "copied": true }))
}

#[tauri::command]
fn research_export_reveal(
    app: tauri::AppHandle,
    exports: tauri::State<'_, ExportState>,
) -> Result<Value, BridgeError> {
    let path = exports
        .0
        .lock()
        .ok()
        .and_then(|guard| guard.clone())
        .ok_or_else(|| BridgeError::new("EXPORT_NOT_SAVED", ""))?;
    let markdown = path
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case("md"));
    if !path.is_file() || !markdown {
        return Err(BridgeError::new("EXPORT_PATH_INVALID", ""));
    }
    let folder = path.parent().map(|parent| parent.to_path_buf()).unwrap_or_else(|| path.clone());
    app.opener()
        .reveal_item_in_dir(&path)
        .map_err(|error| BridgeError::new("EXPORT_REVEAL_FAILED", &error.to_string()))?;
    Ok(json!({ "opened": true, "folder": folder.to_string_lossy() }))
}

#[tauri::command]
fn lanes_list(state: tauri::State<'_, BridgeState>) -> Result<Value, BridgeError> {
    with_bridge(&state, "lanes.list", json!({}), Ok)
}

fn valid_lane_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.as_bytes()[0].is_ascii_alphanumeric()
        && id.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

fn valid_strategy_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.as_bytes()[0].is_ascii_alphanumeric()
        && id.chars().all(|c| c.is_ascii_alphanumeric() || "._:-".contains(c))
}

const LANE_SECTIONS: [&str; 9] = [
    "assets", "positions", "orders", "fills", "fees", "risk", "performance", "exceptions", "decisions",
];

#[tauri::command]
fn lanes_strategy(
    state: tauri::State<'_, BridgeState>,
    lane_id: String,
    strategy_id: String,
    section: String,
    offset: u32,
) -> Result<Value, BridgeError> {
    if !valid_lane_id(&lane_id) || !valid_strategy_id(&strategy_id) || !LANE_SECTIONS.contains(&section.as_str()) {
        return Err(BridgeError::new("LANE_REQUEST_INVALID", ""));
    }
    with_bridge(&state, "lanes.strategy", json!({
        "lane_id": lane_id, "strategy_id": strategy_id, "section": section, "offset": offset,
    }), Ok)
}

#[tauri::command]
fn lanes_installations(state: tauri::State<'_, BridgeState>, lane_id: String) -> Result<Value, BridgeError> {
    if !valid_lane_id(&lane_id) {
        return Err(BridgeError::new("LANE_REQUEST_INVALID", ""));
    }
    with_bridge(&state, "lanes.installations", json!({ "lane_id": lane_id }), Ok)
}

#[tauri::command]
async fn lanes_history(install_id: String, section: String, offset: u64) -> Result<Value, BridgeError> {
    if !valid_strategy_id(&install_id) || !LANE_SECTIONS.contains(&section.as_str()) {
        return Err(BridgeError::new("LANE_REQUEST_INVALID", ""));
    }
    // Historical replay can take longer than the workbench's status and settings calls.
    tauri::async_runtime::spawn_blocking(move || {
        let mut bridge = spawn_bridge().map_err(|detail| BridgeError::new("BRIDGE_UNAVAILABLE", detail))?;
        bridge.call("lanes.history", json!({
            "install_id": install_id, "section": section, "offset": offset,
        }))
    })
    .await
    .map_err(|error| BridgeError::new("HISTORY_QUERY_FAILED", error.to_string()))?
}

fn valid_approval_ref(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && value.as_bytes()[0].is_ascii_alphanumeric()
        && value.chars().all(|c| c.is_ascii_alphanumeric() || "._:-".contains(c))
}

#[tauri::command]
fn paper_approvals(state: tauri::State<'_, BridgeState>, lane_id: String) -> Result<Value, BridgeError> {
    if !valid_lane_id(&lane_id) {
        return Err(BridgeError::new("LANE_REQUEST_INVALID", ""));
    }
    with_bridge(&state, "paper.approvals", json!({ "lane_id": lane_id }), Ok)
}

#[tauri::command]
fn paper_start(state: tauri::State<'_, BridgeState>, lane_id: String) -> Result<Value, BridgeError> {
    if !valid_lane_id(&lane_id) {
        return Err(BridgeError::new("LANE_REQUEST_INVALID", ""));
    }
    with_bridge(&state, "paper.start", json!({ "lane_id": lane_id }), Ok)
}

#[tauri::command]
fn paper_stop(
    state: tauri::State<'_, BridgeState>,
    lane_id: String,
    command_id: Option<String>,
    reason: Option<String>,
) -> Result<Value, BridgeError> {
    if !valid_lane_id(&lane_id) || command_id.as_deref().is_some_and(|id| !valid_command_id(id)) {
        return Err(BridgeError::new("LANE_REQUEST_INVALID", ""));
    }
    with_bridge(&state, "paper.stop", json!({
        "lane_id": lane_id, "command_id": command_id, "reason": reason,
    }), Ok)
}

#[tauri::command]
fn paper_shutdown(state: tauri::State<'_, BridgeState>, lane_id: String) -> Result<Value, BridgeError> {
    if !valid_lane_id(&lane_id) {
        return Err(BridgeError::new("LANE_REQUEST_INVALID", ""));
    }
    with_bridge(&state, "paper.shutdown", json!({ "lane_id": lane_id }), Ok)
}

#[tauri::command]
fn paper_strategy_stop(
    state: tauri::State<'_, BridgeState>,
    lane_id: String,
    strategy_id: String,
    command_id: Option<String>,
    reason: Option<String>,
) -> Result<Value, BridgeError> {
    if !valid_lane_id(&lane_id) || !valid_strategy_id(&strategy_id)
        || command_id.as_deref().is_some_and(|id| !valid_command_id(id))
    {
        return Err(BridgeError::new("LANE_REQUEST_INVALID", ""));
    }
    with_bridge(&state, "paper.strategy_stop", json!({
        "lane_id": lane_id, "strategy_id": strategy_id, "command_id": command_id, "reason": reason,
    }), Ok)
}

#[tauri::command]
async fn paper_install(
    lane_id: String,
    approval_ref: String,
    request: Value,
    command_id: Option<String>,
) -> Result<Value, BridgeError> {
    if !valid_lane_id(&lane_id) || !valid_approval_ref(&approval_ref)
        || command_id.as_deref().is_some_and(|id| !valid_command_id(id))
    {
        return Err(BridgeError::new("LANE_REQUEST_INVALID", ""));
    }
    tauri::async_runtime::spawn_blocking(move || {
        let mut bridge = spawn_bridge().map_err(|detail| BridgeError::new("BRIDGE_UNAVAILABLE", detail))?;
        bridge.call("paper.install", json!({
            "lane_id": lane_id, "approval_ref": approval_ref, "request": request, "command_id": command_id,
        }))
    })
    .await
    .map_err(|error| BridgeError::new("PAPER_INSTALL_FAILED", error.to_string()))?
}

#[tauri::command]
async fn paper_activate(
    lane_id: String,
    task_id: String,
    approval_ref: String,
    command_id: Option<String>,
) -> Result<Value, BridgeError> {
    if !valid_lane_id(&lane_id) || !valid_task_id(&task_id) || !valid_approval_ref(&approval_ref)
        || command_id.as_deref().is_some_and(|id| !valid_command_id(id))
    {
        return Err(BridgeError::new("LANE_REQUEST_INVALID", ""));
    }
    tauri::async_runtime::spawn_blocking(move || {
        let mut bridge = spawn_bridge().map_err(|detail| BridgeError::new("BRIDGE_UNAVAILABLE", detail))?;
        bridge.call("paper.activate", json!({
            "lane_id": lane_id, "task_id": task_id, "approval_ref": approval_ref, "command_id": command_id,
        }))
    })
    .await
    .map_err(|error| BridgeError::new("PAPER_ACTIVATE_FAILED", error.to_string()))?
}

#[tauri::command]
async fn lanes_versions(lane_id: String, strategy_id: String) -> Result<Value, BridgeError> {
    if !valid_lane_id(&lane_id) || !valid_strategy_id(&strategy_id) {
        return Err(BridgeError::new("LANE_REQUEST_INVALID", ""));
    }
    tauri::async_runtime::spawn_blocking(move || {
        let mut bridge = spawn_bridge().map_err(|detail| BridgeError::new("BRIDGE_UNAVAILABLE", detail))?;
        bridge.call("lanes.versions", json!({ "lane_id": lane_id, "strategy_id": strategy_id }))
    })
    .await
    .map_err(|error| BridgeError::new("LANE_VERSIONS_FAILED", error.to_string()))?
}

#[tauri::command]
async fn lanes_live_history(lane_id: String, section: String, offset: u64) -> Result<Value, BridgeError> {
    if !valid_lane_id(&lane_id) || !LANE_SECTIONS.contains(&section.as_str()) {
        return Err(BridgeError::new("LANE_REQUEST_INVALID", ""));
    }
    tauri::async_runtime::spawn_blocking(move || {
        let mut bridge = spawn_bridge().map_err(|detail| BridgeError::new("BRIDGE_UNAVAILABLE", detail))?;
        bridge.call("lanes.live_history", json!({
            "lane_id": lane_id, "section": section, "offset": offset,
        }))
    })
    .await
    .map_err(|error| BridgeError::new("LIVE_HISTORY_QUERY_FAILED", error.to_string()))?
}

// These commands belong to the private desktop bridge. They are never MCP tools.
#[tauri::command]
async fn manual_strategy_import(app: tauri::AppHandle, language: String, digest: String) -> Result<Value, BridgeError> {
    if digest.len()!=64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(BridgeError::new("CONTRACT_INVALID", "Invalid SHA-256"));
    }
    let ext=match language.as_str() {
        "PYTHON"=>"py", "RUST_PROCESS"=>"exe",
        _=>return Err(BridgeError::new("CONTRACT_INVALID","Unknown external strategy")),
    };
    let (tx,rx)=mpsc::channel();
    app.dialog().file().add_filter("Strategy", &[ext]).pick_file(move |path| { let _=tx.send(path); });
    tauri::async_runtime::spawn_blocking(move || {
        let Some(picked)=rx.recv().map_err(|_|BridgeError::new("DIALOG_FAILED","Selection failed"))?
            else { return Ok(json!({"imported":false})); };
        let source=picked.into_path().map_err(|_|BridgeError::new("CONTRACT_INVALID","Expected a local file"))?;
        let mut bridge=spawn_bridge().map_err(|detail|BridgeError::new("BRIDGE_UNAVAILABLE",detail))?;
        bridge.call("manual_live.import",json!({"language":language,"digest":digest,"source":source}))
    }).await.map_err(|e| BridgeError::new("OPERATOR_FAILED", e.to_string()))?
}

#[tauri::command]
async fn manual_live_contract(request: Option<Value>) -> Result<Value, BridgeError> {
    let (method, params) = match request {
        None => ("manual_live.submitted", json!({})),
        Some(v) if v.is_object() && v.to_string().len() <= 1024 &&
            matches!(v["operation"].as_str(), Some("ACCOUNT_TRADING" | "BOOK_STATUS" | "PUBLIC_TICKET_MARKET" | "RESUME_ACCOUNT" | "RESUME_OWNER" | "STOP_STRATEGY" | "WITHDRAW" | "HISTORY" | "STATUS" | "REDUCE_ONLY" | "CANCEL" | "CLOSE_AND_STOP" | "EMERGENCY_STOP")) =>
            ("manual_live.manage", v),
        _ => return Err(BridgeError::new("CONTRACT_INVALID", "Invalid manual operation")),
    };
    tauri::async_runtime::spawn_blocking(move || {
        let mut bridge = spawn_bridge().map_err(|detail| BridgeError::new("BRIDGE_UNAVAILABLE", detail))?;
        bridge.call(method, params)
    }).await.map_err(|e| BridgeError::new("OPERATOR_FAILED", e.to_string()))?
}

#[tauri::command]
async fn manual_live_review(intent: Value, account: Option<String>, language: String) -> Result<Value, BridgeError> {
    if !intent.is_object() || intent.to_string().len() > 500_000 {
        return Err(BridgeError::new("CONTRACT_INVALID", "Expected contract JSON under 500 KB"));
    }
    tauri::async_runtime::spawn_blocking(move || {
        let mut bridge = spawn_bridge().map_err(|detail| BridgeError::new("BRIDGE_UNAVAILABLE", detail))?;
        bridge.call("manual_live.review", json!({"intent": intent, "account": account, "language": language}))
    }).await.map_err(|e| BridgeError::new("OPERATOR_FAILED", e.to_string()))?
}

#[tauri::command]
async fn contract_inbox(operation: String, proposal_id: Option<String>) -> Result<Value, BridgeError> {
    match (operation.as_str(), proposal_id.as_deref()) {
        ("list", None) => {},
        ("archive" | "read", Some(key)) if key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()) => {},
        _ => return Err(BridgeError::new("INVALID_PROPOSAL", "Invalid inbox request")),
    }
    tauri::async_runtime::spawn_blocking(move || {
        let mut bridge = spawn_bridge().map_err(|detail| BridgeError::new("BRIDGE_UNAVAILABLE", detail))?;
        bridge.call("manual_live.inbox", json!({"operation":operation,"proposal_id":proposal_id}))
    }).await.map_err(|e| BridgeError::new("INBOX_FAILED", e.to_string()))?
}

#[tauri::command]
async fn manual_live_confirm(id: String, review_sha256: String) -> Result<Value, BridgeError> {
    if id.len() != 32 || !id.chars().all(|c| c.is_ascii_hexdigit()) ||
        review_sha256.len() != 64 || !review_sha256.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(BridgeError::new("CONTRACT_INVALID", "Invalid reviewed contract identity"));
    }
    tauri::async_runtime::spawn_blocking(move || {
        let mut bridge = spawn_bridge().map_err(|detail| BridgeError::new("BRIDGE_UNAVAILABLE", detail))?;
        bridge.call("manual_live.confirm", json!({"id": id, "review_sha256": review_sha256}))
    }).await.map_err(|e| BridgeError::new("OPERATOR_FAILED", e.to_string()))?
}

#[tauri::command]
async fn funding_view(request: Value, pool: tauri::State<'_, funding::FundingBridges>) -> Result<Value, BridgeError> {
    funding::Command::View.run(request, pool).await
}

#[tauri::command]
async fn funding_preview(request: Value, pool: tauri::State<'_, funding::FundingBridges>) -> Result<Value, BridgeError> {
    funding::Command::Preview.run(request, pool).await
}

#[tauri::command]
async fn funding_confirm(request: Value, pool: tauri::State<'_, funding::FundingBridges>) -> Result<Value, BridgeError> {
    funding::Command::Confirm.run(request, pool).await
}

#[tauri::command]
async fn funding_status(request: Value, pool: tauri::State<'_, funding::FundingBridges>) -> Result<Value, BridgeError> {
    funding::Command::Status.run(request, pool).await
}

#[tauri::command]
async fn personal_accounts() -> Result<Value, BridgeError> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut bridge = spawn_bridge().map_err(|detail| BridgeError::new("BRIDGE_UNAVAILABLE", detail))?;
        bridge.call("personal.accounts", json!({}))
    }).await.map_err(|e| BridgeError::new("OPERATOR_FAILED", e.to_string()))?
}

#[tauri::command]
async fn personal_activity(account: String, cursor: Option<String>, limit: Option<u32>) -> Result<Value, BridgeError> {
    if account.is_empty() || account.len() > 64
        || !account.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_') {
        return Err(BridgeError::new("ACCOUNT_ID_INVALID", "lowercase letters, digits, - and _"));
    }
    if cursor.as_ref().is_some_and(|value| value.is_empty() || value.len() > 100) {
        return Err(BridgeError::new("ACTIVITY_CURSOR_INVALID", "Invalid activity cursor"));
    }
    if limit.is_some_and(|value| !(1..=50).contains(&value)) {
        return Err(BridgeError::new("ACTIVITY_LIMIT_INVALID", "Activity limit must be 1..50"));
    }
    tauri::async_runtime::spawn_blocking(move || {
        let mut bridge = spawn_bridge().map_err(|detail| BridgeError::new("BRIDGE_UNAVAILABLE", detail))?;
        let mut params = json!({"account": account});
        if let Some(cursor) = cursor { params["cursor"] = json!(cursor); }
        if let Some(limit) = limit { params["limit"] = json!(limit); }
        bridge.call("personal.activity", params)
    }).await.map_err(|e| BridgeError::new("OPERATOR_FAILED", e.to_string()))?
}

const WORKBENCH_OPEN_SCHEMA: &str = "myrmeon-workbench-open/1";
const WORKBENCH_OPEN_FILE: &str = "open-request.json";
const WORKBENCH_OPEN_EVENT: &str = "myrmeon:open-workbench";
const WORKBENCH_PAGES: [&str; 8] = [
    "home", "strategies", "backtest", "paper", "live", "proposals", "orders", "settings",
];

#[derive(Default)]
struct WorkbenchOpenState {
    pending: Mutex<Option<Value>>,
    last_request_id: Mutex<Option<String>>,
}

// The official launcher sets MYRMEON_DESKTOP_STATE.  When the user opens the EXE
// directly, reuse the profile saved by that launcher, just as desktop_bridge does.
fn desktop_state_dir() -> Option<PathBuf> {
    if let Some(value) = std::env::var_os("MYRMEON_DESKTOP_STATE") {
        if !value.is_empty() {
            return Some(PathBuf::from(value));
        }
    }
    if let Some(value) = std::env::var_os("MYRMEON_DESKTOP_CONFIG_ROOT") {
        if !value.is_empty() {
            return Some(PathBuf::from(value).join("desktop"));
        }
    }
    #[cfg(windows)]
    {
        let home = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Myrmeon");
        if let Ok(text) = std::fs::read_to_string(home.join("desktop-entry-v1.json")) {
            if let Ok(profile) = serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) {
                if let Some(config) = profile.get("ConfigRoot").and_then(Value::as_str) {
                    return Some(PathBuf::from(config).join("desktop"));
                }
            }
        }
        return Some(home.join("desktop"));
    }
    #[cfg(not(windows))]
    None
}

fn read_workbench_open(state_dir: &Path) -> Option<Value> {
    let raw = std::fs::read_to_string(state_dir.join(WORKBENCH_OPEN_FILE)).ok()?;
    let document: Value = serde_json::from_str(&raw).ok()?;
    if document.get("schema")?.as_str()? != WORKBENCH_OPEN_SCHEMA {
        return None;
    }
    let page = document.get("page")?.as_str()?;
    if !WORKBENCH_PAGES.contains(&page) {
        return None;
    }
    let focus = document.get("focus")?.as_bool()?;
    let request_id = document.get("request_id")?.as_str()?;
    if request_id.is_empty()
        || request_id.len() > 128
        || !request_id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return None;
    }
    Some(json!({"request_id": request_id, "page": page, "focus": focus}))
}

fn accept_workbench_open(app: &tauri::AppHandle, request: Value) {
    let Some(request_id) = request.get("request_id").and_then(Value::as_str).map(str::to_owned) else {
        return;
    };
    {
        let state = app.state::<WorkbenchOpenState>();
        let mut last = match state.last_request_id.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if last.as_deref() == Some(request_id.as_str()) {
            return;
        }
        *last = Some(request_id);
        let mut pending = match state.pending.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        *pending = Some(request.clone());
    }
    let focus = request.get("focus").and_then(Value::as_bool).unwrap_or(false);
    let app_handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        if let Some(window) = app_handle.get_webview_window("main") {
            let _ = window.show();
            let _ = window.unminimize();
            if focus {
                let _ = window.set_focus();
            }
        }
        // Kept pending until the renderer acknowledges it, so a start-up event that
        // arrives before listen() is registered cannot be lost.
        let _ = app_handle.emit(WORKBENCH_OPEN_EVENT, request);
    });
}

#[tauri::command]
fn pending_workbench_open(state: tauri::State<'_, WorkbenchOpenState>) -> Option<Value> {
    state.pending.lock().ok().and_then(|pending| pending.clone())
}

#[tauri::command]
fn ack_workbench_open(
    app: tauri::AppHandle,
    state: tauri::State<'_, WorkbenchOpenState>,
    request_id: String,
) {
    let mut focus_requested = None;
    {
        let mut pending = match state.pending.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if pending.as_ref().and_then(|value| value.get("request_id")).and_then(Value::as_str)
            == Some(request_id.as_str())
        {
            focus_requested = pending.as_ref().and_then(|value| value.get("focus")).and_then(Value::as_bool);
            *pending = None;
        }
    }
    if let Some(state_dir) = desktop_state_dir() {
        let path = state_dir.join(WORKBENCH_OPEN_FILE);
        let document = std::fs::read_to_string(&path).ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
        let same_request = document.as_ref()
            .and_then(|value| value.get("request_id")).and_then(Value::as_str)
            == Some(request_id.as_str());
        if same_request {
            if focus_requested.is_none() {
                focus_requested = document.as_ref().and_then(|value| value.get("focus")).and_then(Value::as_bool);
            }
            let _ = std::fs::remove_file(path);
        }
    }
    // This runs after the WebView has loaded and applied the route. A first
    // show/unminimize from setup can race the initial paint on a background launch,
    // so the acknowledgement is the reliable point to reveal the window. Only an
    // explicit focus request asks Windows for foreground activation.
    if let Some(focus) = focus_requested {
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.show();
            let _ = window.unminimize();
            if focus {
                let _ = window.set_focus();
            }
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        // Official OS-level single-instance guard. It must be the first plugin: a
        // second launch is handed to this process before another window, WebView or
        // bridge can be created. A plain icon click also brings the existing window
        // forward; if MCP queued an open request, consume it immediately here.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(state_dir) = desktop_state_dir() {
                if let Some(request) = read_workbench_open(&state_dir) {
                    accept_workbench_open(app, request);
                }
            }
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .setup(|app| {
            // Tauri already supplies ICON_SMALL. Windows uses ICON_BIG for the
            // taskbar. Load the shared icon from this executable, not the CWD.
            #[cfg(windows)]
            if let Some(main) = app.get_webview_window("main") {
                use windows_sys::Win32::{
                    System::LibraryLoader::GetModuleHandleW,
                    UI::WindowsAndMessaging::{ICON_BIG, LoadIconW, SendMessageW, WM_SETICON},
                };
                let hwnd = main.hwnd()?.0;
                let resource = tauri::utils::platform::WINDOWS_APP_ICON_RESOURCE_ID;
                // SAFETY: setup runs on the UI thread with a live HWND. The
                // resource ID is a MAKEINTRESOURCE value. LoadIconW returns a
                // shared handle valid for the module lifetime. Do not destroy it.
                unsafe {
                    let module = GetModuleHandleW(std::ptr::null());
                    if !module.is_null() {
                        let icon = LoadIconW(module, resource as usize as *const u16);
                        if !icon.is_null() {
                            SendMessageW(hwnd, WM_SETICON, ICON_BIG as usize, icon as isize);
                        } else {
                            log::warn!("Could not load the Windows taskbar icon");
                        }
                    }
                }
            }
            if cfg!(debug_assertions) {
                app.handle().plugin(
                    tauri_plugin_log::Builder::default()
                        .level(log::LevelFilter::Info)
                        .build(),
                )?;
            }
            app.manage(funding::FundingBridges::new());
            app.manage(BridgeState(Mutex::new(None)));
            app.manage(ExportState(Mutex::new(None)));
            app.manage(WorkbenchOpenState::default());
            if let Some(state_dir) = desktop_state_dir() {
                if let Some(request) = read_workbench_open(&state_dir) {
                    accept_workbench_open(app.handle(), request);
                }
                let watcher = app.handle().clone();
                std::thread::spawn(move || loop {
                    std::thread::sleep(Duration::from_millis(250));
                    if let Some(request) = read_workbench_open(&state_dir) {
                        accept_workbench_open(&watcher, request);
                    }
                });
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            captures_list,
            captures_history,
            research_runs,
            research_experiments,
            research_report,
            research_reports,
            research_report_md,
            research_report_export,
            research_report_copy,
            research_export_reveal,
            lanes_list,
            lanes_strategy,
            lanes_installations,
            lanes_history,
            lanes_versions,
            lanes_live_history,
            paper_approvals,
            paper_start,
            paper_stop,
            paper_shutdown,
            paper_strategy_stop,
            paper_install,
            paper_activate,
            research_prepare_example,
            research_submit,
            research_cancel,
            research_activity,
            research_pending,
            bridge_hello,
            research_datasets,
            research_dataset_register,
            research_strategies,
            research_strategy_compose,
            research_targets,
            research_target_register,
            settings_snapshot,
            settings_proxy_set,
            settings_resources,
            settings_activity,
            settings_storage,
            settings_update,
            settings_preferences,
            settings_probe,
            ai_permissions_get,
            ai_permissions_set,
            accounts_status,
            accounts_observations,
            accounts_refresh,
            accounts_setup_start,
            manual_live_contract,
            contract_inbox,
            funding_view,
            funding_preview,
            funding_confirm,
            funding_status,
            personal_accounts,
            personal_activity,
            manual_strategy_import,
            manual_live_review,
            manual_live_confirm,
            pending_workbench_open,
            ack_workbench_open
        ])
        .run(tauri::generate_context!())
        .expect("error while running Myrmeon desktop");
}
