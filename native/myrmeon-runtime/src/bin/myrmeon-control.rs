//! Local authenticated management client. The trading service owns every effect.
use myrmeon_core::error::{EconError, Result};
use myrmeon_core::event::{ControlAction, ControlCommand};
use myrmeon_core::ids::{Digest, ScopeId};
use myrmeon_core::json::Json;
use myrmeon_platform::clock::boot_namespace;
use myrmeon_platform::ipc::{read_frame, write_frame};
use myrmeon_runtime::{
    control_client::{self, ControlClientConfig},
    jsonutil, protocol,
};
use std::collections::BTreeMap;
use std::path::Path;

#[path = "myrmeon-control/archive.rs"]
mod archive;
#[path = "myrmeon-control/transfer.rs"]
mod transfer;

// The desktop has re-read the registered account. Pin its control document
// in this process too, so an endpoint substitution cannot redirect STOP.
fn bind_account_stop(mut message: Json, config: &Json, boot: &str, expected: &Json) -> Result<Json> {
    let invalid = EconError::Unsupported("ACCOUNT_STOP_BINDING_DIFFERS");
    if config.str_field("principal")? != "private-operator"
        || config.str_field("mode")? != "LIVE"
        || expected.str_field("mode")? != "LIVE"
        || expected.str_field("scope")? != config.str_field("scope")?
        || expected.str_field("control_sha256")? != Digest::of_json(config).hex()
        || expected.str_field("account_id")?.is_empty()
        || expected.str_field("risk_domain")?.is_empty()
    {
        return Err(invalid);
    }
    message = message
        .set("account_id", Json::str(expected.str_field("account_id")?))
        .set("risk_domain", Json::str(expected.str_field("risk_domain")?));
    // A registered service may be reachable for STOP during a STATUS outage.
    // If there was a writer observation, all three fields must still match.
    if ["writer_instance_id", "boot_namespace", "writer_epoch"]
        .iter().any(|key| expected.get(key).is_some())
    {
        let writer = expected.str_field("writer_instance_id")?;
        let epoch = expected.int_field("writer_epoch")?;
        if writer.is_empty() || expected.str_field("boot_namespace")? != boot || epoch < 0 {
            return Err(invalid);
        }
        message = message
            .set("writer_instance_id", Json::str(writer))
            .set("boot_namespace", Json::str(boot))
            .set("writer_epoch", Json::int(epoch));
    }
    Ok(message)
}

// The Service remains the account authority. Keep identity-checked STOP,
// withdrawal, cancellation and status available during a pending switch.
fn requires_selected_writer(action: &str, request: Option<&Json>) -> bool {
    let field = |key: &str| request.and_then(|v| v.get(key)).and_then(Json::as_str);
    match action {
        "status" | "stop" | "strategy-status" | "strategy-view" | "strategy-review" => false,
        "capital" | "capital-scoped" | "risk" => !matches!(field("action"), Some("STATUS" | "RISK_STATUS")),
        "personal-order" => !matches!(field("operation"),
            Some("STATUS" | "ACCOUNT_ACTIVITY" | "PREVIEW" | "CANCEL" | "WITHDRAW")),
        "operator-contract" => !matches!(field("operation"), Some("STATUS" | "CANCEL" | "EMERGENCY_STOP")),
        _ => true,
    }
}

fn select_writer(action: &str, request: Option<&Json>) {
    if requires_selected_writer(action, request) {
        myrmeon_runtime::installed_selection::require_writer();
    }
}

#[test]
fn installed_writer_preserves_emergency_and_diagnostic_paths() {
    for action in ["stop", "status", "strategy-status", "strategy-review"] {
        assert!(!requires_selected_writer(action, None));
    }
    for action in ["activate-strategy", "resume-paused-strategy", "recover", "start-recovered-paper", "start-recovered-controlled", "start-recovered-live"] {
        assert!(requires_selected_writer(action, None));
    }
    for (action, operation, writer) in [
        ("operator-contract", "EMERGENCY_STOP", false),
        ("operator-contract", "CANCEL", false),
        ("operator-contract", "CLOSE_AND_STOP", true),
        ("personal-order", "WITHDRAW", false),
        ("personal-order", "ACCOUNT_ACTIVITY", false),
        ("personal-order", "SUBMIT", true),
        ("personal-order", "RESUME_ACCOUNT", true),
    ] {
        let request = Json::object().set("operation", Json::str(operation));
        assert_eq!(requires_selected_writer(action, Some(&request)), writer);
    }
    let status = Json::object().set("action", Json::str("STATUS"));
    assert!(!requires_selected_writer("capital", Some(&status)));
    assert!(requires_selected_writer("capital-scoped", None));
    assert!(requires_selected_writer("risk", Some(&Json::object().set("action", Json::str("RISK_RESUME")))));
}

fn restart_mode(action: &str, mode: myrmeon_core::ids::Mode) -> bool {
    use myrmeon_core::ids::Mode;
    matches!((action, mode),
        ("start-recovered-paper", Mode::Paper)
        | ("start-recovered-controlled", Mode::LiveControlled)
        | ("start-recovered-live", Mode::Live))
}

#[test]
fn recovered_control_action_pins_mode() {
    use myrmeon_core::ids::Mode;
    for (action, expected) in [
        ("start-recovered-paper", Mode::Paper),
        ("start-recovered-controlled", Mode::LiveControlled),
        ("start-recovered-live", Mode::Live),
    ] {
        for mode in [Mode::Live, Mode::LiveControlled, Mode::Paper] {
            assert_eq!(restart_mode(action, mode), expected == mode);
        }
    }
}

fn client_tag_query(action: &str, fields: [Option<&str>; 4]) -> Result<Option<Json>> {
    if fields.iter().all(Option::is_none) { return Ok(None); }
    if action != "status" || fields.iter().any(|x| x.is_none_or(|v| v.is_empty() || v.len() > 128)) {
        return Err(EconError::Unsupported("expected --action status --account --venue --product --client-order-id"));
    }
    let mut query = Json::object();
    for (key, value) in ["account", "venue", "product", "client_order_id"].into_iter().zip(fields) {
        query = query.set(key, Json::str(value.unwrap()));
    }
    Ok(Some(query))
}

#[test]
fn status_client_tag_requires_explicit_scope() {
    let mut fields = [Some("a"), Some("binance"), Some("SPOT"), Some("x-S010000001")];
    assert!(client_tag_query("status", fields).unwrap().is_some());
    assert!(client_tag_query("stop", fields).is_err());
    fields[0] = None;
    assert!(client_tag_query("status", fields).is_err());
    assert!(client_tag_query("status", [None; 4]).unwrap().is_none());
}

fn run() -> Result<Json> {
    let mut args = std::env::args().skip(1);
    let mut options = BTreeMap::new();
    while let Some(key) = args.next() {
        if ![
            "--config",
            "--action",
            "--approval",
            "--request",
            "--strategy",
            "--expected-generation",
            "--command-id",
            "--account-stop-binding",
            "--reason",
            "--principal",
            "--capability",
            "--performance",
            "--account", "--venue", "--product", "--client-order-id",
        ]
        .contains(&key.as_str())
        {
            return Err(EconError::InvalidInput(format!("unknown argument {key}")));
        }
        let value = args
            .next()
            .ok_or_else(|| EconError::InvalidInput(format!("missing value for {key}")))?;
        if options.insert(key, value).is_some() {
            return Err(EconError::InvalidInput("duplicate argument".into()));
        }
    }
    let get = |key: &str| options.get(key).map(String::as_str);
    let account_stop = get("--account-stop-binding");
    if account_stop.is_some() || get("--reason") == Some("ACCOUNT_EMERGENCY_STOP") {
        if account_stop.is_none() || get("--action") != Some("stop")
            || get("--reason") != Some("ACCOUNT_EMERGENCY_STOP")
            || get("--command-id").is_none() || get("--config").is_none() || options.len() != 5
        {
            return Err(EconError::Unsupported("ACCOUNT_STOP_BINDING_REQUIRED"));
        }
    }
    if let Some(detail) = get("--performance") {
        if get("--action") != Some("status") || detail != "historical" {
            return Err(EconError::Unsupported("expected --action status --performance historical"));
        }
    }
    let agent = std::env::var_os("MYRMEON_AGENT_CONTROL").is_some();
    if get("--action") == Some("capital-scoped") {
        if options.len() != 3 {
            return Err(EconError::Unsupported("capital-scoped requires --capability and --request"));
        }
        let capability = get("--capability").ok_or(EconError::Unsupported("missing --capability"))?;
        let request = get("--request").ok_or(EconError::Unsupported("missing --request"))?;
        let request_path = Path::new(request);
        if std::fs::metadata(request_path).map_err(|e| EconError::InvalidInput(e.to_string()))?.len() > 2_000_000 {
            return Err(EconError::InvalidInput("capital request too large".into()));
        }
        let capability = jsonutil::load(Path::new(capability))?;
        let request = jsonutil::load(request_path)?;
        if agent && capability.str_field("mode")? == "LIVE"
            && request.str_field("action")? == "ACTIVATE_CONTRACT"
        {
            return Err(EconError::Unsupported("LIVE_PROPOSAL_REQUIRED"));
        }
        select_writer("capital-scoped", Some(&request));
        return control_client::scoped_capital(&capability, &request);
    }
    let path = Path::new(get("--config").ok_or(EconError::Unsupported("missing --config"))?);
    // Check ownership on the same document as the endpoint and control token.
    // This is a restriction on the MCP transport, never a source of authority.
    let config_doc = jsonutil::load(path)?;
    if agent
        && (matches!(get("--action"),Some("operator-contract" | "personal-order"))
            || (get("--action") != Some("status")
                && config_doc.str_field("principal").ok() == Some("private-operator")))
    {
        return Err(EconError::Unsupported("PERSONAL_CONTRACT_READ_ONLY"));
    }
    if agent && config_doc.str_field("mode")? == "LIVE"
        && !matches!(get("--action"), Some("status" | "strategy-status" | "strategy-view"))
    {
        return Err(EconError::Unsupported("LIVE_PROPOSAL_REQUIRED"));
    }
    let config = ControlClientConfig::from_document(&config_doc)?;
    let boot =
        boot_namespace(&config.boot_file).map_err(|e| EconError::InvalidInput(e.to_string()))?;
    let action = get("--action").ok_or(EconError::Unsupported("missing --action"))?;
    let command_id = get("--command-id")
        .map(str::to_owned)
        .unwrap_or_else(|| format!("control-{}", jsonutil::now_ns()));
    let scope = ScopeId::new(&config.scope)?;
    let query = client_tag_query(action, [
        get("--account"), get("--venue"), get("--product"), get("--client-order-id"),
    ])?;
    let message = match action {
        "account-refresh" => return control_client::account_refresh(&config, &boot,
            get("--command-id").ok_or(EconError::Unsupported("original writer required"))?),
        "status" => return control_client::status_with_client_tag(&config, &boot, get("--performance").is_some(), query),
        "risk" => {
            let path=Path::new(get("--request").ok_or(EconError::Unsupported("missing risk --request"))?);
            if std::fs::metadata(path).map_err(|e|EconError::InvalidInput(e.to_string()))?.len()>8192{return Err(EconError::Unsupported("risk command too large"));}
            let request=jsonutil::load(path)?;
            if !request.str_field("action")?.starts_with("RISK_"){return Err(EconError::Unsupported("risk operation required"));}
            select_writer(action, Some(&request));
            return control_client::capital(&config,&boot,"local-operator",&request);
        }
        "capital" => {
            let principal = get("--principal").ok_or(EconError::Unsupported("missing --principal"))?;
            let request = get("--request").ok_or(EconError::Unsupported("missing --request"))?;
            let request = Path::new(request);
            if std::fs::metadata(request).map_err(|e| EconError::InvalidInput(e.to_string()))?.len() > 2_000_000 {
                return Err(EconError::InvalidInput("capital request too large".into()));
            }
            let request = jsonutil::load(request)?;
            require_general_capital_action(&request)?;
            if agent && config.mode == myrmeon_core::ids::Mode::Paper
                && matches!(request.str_field("action")?, "ALLOCATE" | "PREFLIGHT" | "ACTIVATE_CONTRACT") {
                return Err(EconError::Unsupported("Paper capital requires local operator review"));
            }
            select_writer(action, Some(&request));
            return control_client::capital(&config, &boot, principal, &request);
        }
        "recover" => {
            let approval = get("--approval").map(str::to_owned);
            let command = ControlCommand::new(
                "control-client", command_id, config.mode, scope.clone(), 0, approval.clone(),
                ControlAction::RequestRecovery { scope, approval_ref: approval },
            )?;
            protocol::control_message(&command)
        }
        "start-recovered-paper" | "start-recovered-controlled" | "start-recovered-live" => {
            if !restart_mode(action, config.mode) {
                return Err(EconError::Unsupported("RESTART_MODE_MISMATCH"));
            }
            let strategy = myrmeon_core::ids::StrategyId::new(get("--strategy").ok_or(EconError::Unsupported("missing --strategy"))?)?;
            let approval = get("--approval").ok_or(EconError::Unsupported("missing --approval"))?;
            let command = ControlCommand::new("control-client", command_id, config.mode, scope.clone(), 0, None,
                ControlAction::RequestModeStart { scope, approval_ref: Some(approval.to_owned()) })?;
            protocol::control_message(&command).set("strategy", Json::str(strategy.as_str()))
        }
        "stop" => {
            let command = ControlCommand::new(
                "control-client",
                command_id,
                config.mode,
                scope.clone(),
                0,
                None,
                ControlAction::Stop {
                    scope,
                    reason: get("--reason").unwrap_or("operator stop").into(),
                },
            )?;
            let mut msg = protocol::control_message(&command);
            if let Some(expected) = account_stop {
                msg = bind_account_stop(msg, &config_doc, &boot, &Json::parse(expected)?)?;
            }
            if let Some(tag) = get("--strategy") {
                myrmeon_core::ids::StrategyId::new(tag)?;
                msg = msg.set("strategy", Json::str(tag));
            }
            if let Some(file) = get("--request") {
                if get("--strategy").is_none() {
                    return Err(EconError::InvalidInput("run binding requires a strategy".into()));
                }
                if std::fs::metadata(file).map_err(|e| EconError::InvalidInput(e.to_string()))?.len() > 16_384 {
                    return Err(EconError::InvalidInput("run binding too large".into()));
                }
                msg = msg.set("run", jsonutil::load(Path::new(file))?);
            }
            msg
        }
        "install-strategy" | "activate-strategy" | "pause-strategy" | "resume-paused-strategy" | "restore-clean-strategy" | "strategy-status" | "strategy-view" | "strategy-review" | "arm-single-execution" | "operator-contract" | "personal-order" => {
            let request = if let Some(file) = get("--request") {
                let bytes = std::fs::metadata(file)
                    .map_err(|e| EconError::InvalidInput(e.to_string()))?
                    .len();
                if bytes > 2_000_000 {
                    return Err(EconError::InvalidInput(
                        "management request too large".into(),
                    ));
                }
                jsonutil::load(Path::new(file))?
            } else {
                Json::object()
            };
            Json::object()
                .set("type", Json::str("STRATEGY_CONTROL"))
                .set("protocol", Json::str("myrmeon-strategy-control/1"))
                .set("action", Json::str(action))
                .set("mode", Json::str(config.mode.as_str()))
                .set("scope", Json::str(scope.as_str()))
                .set(
                    "principal",
                    Json::str(
                        config_doc
                            .str_field("principal")
                            .unwrap_or("control-client"),
                    ),
                )
                .set("command_id", Json::str(command_id))
                .set(
                    "strategy",
                    get("--strategy").map(Json::str).unwrap_or(Json::Null),
                )
                .set(
                    "generation",
                    get("--expected-generation")
                        .and_then(|s| s.parse::<i64>().ok())
                        .map(Json::int)
                        .unwrap_or(Json::Null),
                )
                .set(
                    "approval_ref",
                    get("--approval").map(Json::str).unwrap_or(Json::Null),
                )
                .set("request", request)
        }
        _ => return Err(EconError::InvalidInput(format!("unknown action {action}"))),
    }
    .set("control_token", Json::str(&config.control_token));
    select_writer(action, message.get("request"));
    let mut stream = control_client::connect(&config, &boot)?;
    write_frame(&mut stream, &message)
        .and_then(|()| read_frame(&mut stream))
        .map_err(|e| EconError::InvalidInput(format!("control IPC: {e}")))
}

fn require_general_capital_action(request: &Json) -> Result<()> {
    if matches!(request.str_field("action")?, "AUTHORIZE" | "REVOKE" | "EXIT_PRINCIPAL" | "EXIT_POSITION" | "EXTEND_GRANT") {
        return Err(EconError::Unsupported("use the matching local capital operator command"));
    }
    Ok(())
}

#[test]
fn general_capital_excludes_local_operator_actions() {
    for action in ["AUTHORIZE", "REVOKE", "EXIT_PRINCIPAL", "EXIT_POSITION", "EXTEND_GRANT"] {
        assert!(require_general_capital_action(&Json::object().set("action", Json::str(action))).is_err());
    }
    assert!(require_general_capital_action(&Json::object().set("action", Json::str("STATUS"))).is_ok());
}

#[test]
fn account_stop_pins_control_and_observed_writer() {
    let config = Json::object()
        .set("principal", Json::str("private-operator"))
        .set("mode", Json::str("LIVE"))
        .set("scope", Json::str("test-pair"));
    let expected = Json::object()
        .set("scope", Json::str("test-pair"))
        .set("mode", Json::str("LIVE"))
        .set("account_id", Json::str("demo"))
        .set("risk_domain", Json::str("original"))
        .set("control_sha256", Json::str(Digest::of_json(&config).hex()));
    let bind = |binding: &Json| bind_account_stop(Json::object(), &config, "boot", binding);
    let offline = bind(&expected).unwrap();
    assert_eq!(offline.str_field("risk_domain").unwrap(), "original");
    assert_eq!(offline.str_field("account_id").unwrap(), "demo");
    assert!(offline.get("writer_instance_id").is_none());
    for field in ["mode", "scope", "control_sha256", "writer_instance_id", "boot_namespace"] {
        assert!(bind(&expected.clone().set(field, Json::str("wrong"))).is_err());
    }
    let replaced = config.clone().set("control_addr", Json::str("other"));
    assert!(bind_account_stop(Json::object(), &replaced, "boot", &expected).is_err());
    let observed = expected
        .set("writer_instance_id", Json::str("writer"))
        .set("boot_namespace", Json::str("boot"))
        .set("writer_epoch", Json::int(7));
    let message = bind(&observed).unwrap();
    assert_eq!(message.str_field("writer_instance_id").unwrap(), "writer");
    assert_eq!(message.int_field("writer_epoch").unwrap(), 7);
    assert_eq!(message.str_field("boot_namespace").unwrap(), "boot");
    assert!(bind(&observed.set("boot_namespace", Json::str("other"))).is_err());
}

fn main() {
    let action = std::env::args().nth(1);
    if action.as_deref() == Some("verify-spot-transfer") {
        use std::io::Read;
        let check = || -> Result<Json> {
            let mut args = std::env::args().skip(2);
            let invalid = || EconError::Unsupported("expected three parent digests");
            let mut pin = || Digest::parse_hex(&args.next().ok_or_else(invalid)?);
            let (original, purchase, moved) = (pin()?, pin()?, pin()?);
            if args.next().is_some() { return Err(invalid()); }
            let mut data = Vec::new();
            std::io::stdin().lock().take((1 << 20) + 1).read_to_end(&mut data).map_err(|_| invalid())?;
            transfer::verify(&data, original, purchase, moved)
        };
        match check() {
            Ok(report) => println!("{}", report.canonical_string()),
            Err(_) => {
                eprintln!("TRANSFER_ORIGIN_UNVERIFIED: retain original evidence");
                std::process::exit(2);
            }
        }
        return;
    }
    if matches!(action.as_deref(), Some("verify-closed-copy" | "rebuild-closed-copy" | "verify-closed-archive" | "export-closed-comparison" | "recheck-closed-archive" | "repair-closed-archive")) {
        use std::io::Read;
        let repair = action.as_deref() == Some("repair-closed-archive");
        let later_capture = repair || action.as_deref() == Some("recheck-closed-archive");
        // This branch has no Service config, credential provider or socket.
        let check = || -> Result<Json> {
            let mut args = std::env::args().skip(2);
            let invalid = || EconError::Unsupported("expected one original copy digest");
            let pin = Digest::parse_hex(&args.next().ok_or_else(invalid)?)?;
            let root = if later_capture || matches!(action.as_deref(), Some("verify-closed-archive" | "export-closed-comparison")) {
                Some(args.next().ok_or_else(invalid)?)
            } else { None };
            let later = if later_capture {
                Some((Digest::parse_hex(&args.next().ok_or_else(invalid)?)?, args.next().ok_or_else(invalid)?))
            } else { None };
            if args.next().is_some() { return Err(invalid()); }
            let mut data = Vec::new();
            std::io::stdin().lock().take(myrmeon_core::migration::CLOSED_COPY_LIMIT + 1)
                .read_to_end(&mut data).map_err(|_| invalid())?;
            if let Some(directory) = root {
                let directory = Path::new(&directory);
                if let Some((observed, second)) = later {
                    return archive::recheck(&data, pin, directory, observed, Path::new(&second), repair);
                }
                let (report, comparison) = archive::inspect(&data, pin, directory)?;
                if action.as_deref() == Some("export-closed-comparison") {
                    let bytes = comparison.report().canonical_bytes();
                    if bytes.len() as u64 > myrmeon_core::migration::CLOSED_COPY_LIMIT { return Err(invalid()); }
                    return Ok(comparison.report().clone());
                }
                Ok(report)
            } else if action.as_deref() == Some("rebuild-closed-copy") {
                myrmeon_core::migration::rebuild_closed_copy(&data, pin)
            } else {
                myrmeon_core::migration::verify_closed_copy(&data, pin)
            }
        };
        match check() {
            Ok(report) if repair || action.as_deref() == Some("export-closed-comparison") => {
                use std::io::Write;
                if std::io::stdout().lock().write_all(&report.canonical_bytes()).is_err() {
                    std::process::exit(2);
                }
            }
            Ok(report) => println!("{}", report.canonical_string()),
            Err(_) => {
                if later_capture {
                    eprintln!("FORWARD_REPAIR_REQUIRED: retain both captures");
                } else {
                    eprintln!("CLOSED_COPY_UNVERIFIED: retain originals for forward review");
                }
                std::process::exit(2);
            }
        }
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("capital") {
        myrmeon_runtime::installed_selection::require_writer();
        let arguments: Vec<_> = std::env::args().skip(2).collect();
        let result = match arguments.as_slice() {
            [action] => myrmeon_runtime::credentials::capital_operator_command(action, std::io::stdin().lock()),
            _ => Err(EconError::Unsupported("capital grant|revoke|extend|exit-principal|exit-position|delegate reads a reviewed JSON request from stdin")),
        };
        match result {
            Ok(reply) => println!("{}", reply.canonical_string()),
            Err(error) => { eprintln!("{error}"); std::process::exit(2); }
        }
        return;
    }
    let mut args = std::env::args().skip(1);
    if let Some(action) = args.next().filter(|a| matches!(a.as_str(), "identity-lookup" | "identity-verify" | "historical-order")) {
        let run = || -> Result<Json> {
            let config = args.next().ok_or(EconError::Unsupported("local Journal configuration required"))?;
            let stream = args.next().ok_or(EconError::Unsupported("domain stream required"))?;
            let config = myrmeon_runtime::journal::JournalConfig::load(Path::new(&config))?;
            myrmeon_runtime::journal::inspect_identity(&config, &stream, &action, &args.collect::<Vec<_>>())
        };
        match run() {
            Ok(result) => println!("{}", result.canonical_string()),
            Err(error) => { eprintln!("{error}"); std::process::exit(2); }
        }
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("validate-lane") {
        let run = || -> Result<Json> {
            let mut args = std::env::args().skip(2);
            let file = args.next().ok_or(EconError::Unsupported("validate-lane requires a Service config path"))?;
            let lane = myrmeon_runtime::service::ServiceConfig::load(Path::new(&file))?;
            let mut bindings = Vec::new();
            if let Some(reader) = args.next() {
                let reader = myrmeon_runtime::reader::ReaderConfig::load(Path::new(&reader))?;
                if args.next().is_some() || reader.service_addr != lane.bind || reader.boot_file != lane.boot_file
                    || reader.timeline != lane.timeline || reader.token != lane.token {
                    return Err(EconError::Unsupported("READER_LANE_BINDING_MISMATCH"));
                }
                bindings = myrmeon_runtime::reader::declared_bindings(&reader)?;
            }
            Ok(Json::object().set("mode", Json::str(lane.mode.as_str()))
                .set("scope", Json::str(lane.scope.as_str()))
                .set("venue", Json::str(&lane.venue_name)).set("product", Json::str(lane.product.as_str()))
                .set("perp_position_mode", if lane.product == myrmeon_core::ids::Product::Perpetual {
                    Json::str(if lane.perp_hedge_mode { "HEDGE" } else { "ONE_WAY" })
                } else { Json::Null })
                .set("perp_execution_policies", Json::array(lane.perp_execution_policies.iter()
                    .map(myrmeon_core::perp_execution::PerpExecutionPolicy::to_json).collect()))
                .set("instrument", Json::str(&lane.instrument))
                .set("reader_bindings", Json::array(bindings.iter().map(|binding| binding.to_json()).collect()))
                .set("market_sources", Json::array(lane.market_sources.iter().map(|source| source.to_json()).collect())))
        };
        match run() { Ok(view) => println!("{}", view.canonical_string()), Err(error) => {eprintln!("{error}"); std::process::exit(2);} }
        return;
    }
    let inspection_mode = match std::env::args().nth(1).as_deref() {
        Some("inspect-live-worker") => Some(myrmeon_core::ids::Mode::Live),
        Some("inspect-controlled-worker") => Some(myrmeon_core::ids::Mode::LiveControlled),
        _ => None,
    };
    if let Some(mode) = inspection_mode {
        let run = || -> Result<Json> {
            let mut args = std::env::args().skip(2);
            let file = args.next().ok_or(EconError::Unsupported("inspect-live-worker requires a Worker config path"))?;
            if args.next().is_some() { return Err(EconError::Unsupported("unexpected Worker config argument")); }
            let w = myrmeon_runtime::worker::WorkerConfig::load(Path::new(&file))?;
            if w.mode != mode || !w.manifest.mode_compat.iter().any(|m| m == mode.as_str())
                || (mode == myrmeon_core::ids::Mode::Live && w.manifest.order_deadline_ns.is_none())
                || w.manifest.strategy_id.as_str() != w.strategy_id {
                return Err(EconError::Unsupported("explicit native execution mode and matching manifest required"));
            }
            w.manifest.verify()?;
            w.program.verify(&w.manifest)?;
            Ok(Json::object().set("strategy_id",Json::str(&w.strategy_id)).set("strategy_version",Json::str(&w.manifest.strategy_version))
                .set("manifest_digest",Json::str(w.manifest.digest().hex())).set("program_digest",Json::str(w.program.digest().hex()))
                .set("venue",Json::str(&w.venue)).set("product",Json::str(w.product.as_str())).set("instrument",Json::str(&w.instrument))
                .set("source_bindings", Json::array(w.source_bindings.iter().map(|binding| binding.to_json()).collect()))
                .set("order_deadline_ns",w.manifest.order_deadline_ns.map(Json::int).unwrap_or(Json::Null)))
        };
        match run() { Ok(view)=>println!("{}",view.canonical_string()), Err(error)=>{eprintln!("{error}");std::process::exit(2)} }
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("credentials") {
        let mut args = std::env::args().skip(2);
        let action = args.next().unwrap_or_default();
        if matches!(action.as_str(), "apply" | "verify" | "authorize-live" | "observe" | "setup-window") {
            myrmeon_runtime::installed_selection::require_writer();
        }
        if action == "observe" {
            let arguments: Vec<_> = args.collect();
            let result = match arguments.as_slice() {
                [account] => myrmeon_runtime::credentials::observe_account(account, None),
                [account, flag, path] if flag == "--config" =>
                    myrmeon_runtime::credentials::observe_account(account, Some(std::path::Path::new(path))),
                _ => Err(EconError::Unsupported("credentials observe ACCOUNT [--config SERVICE]")),
            };
            match result {
                Ok(receipt) => println!("{}", receipt.canonical_string()),
                Err(error) => { eprintln!("{error}"); std::process::exit(2); }
            }
            return;
        }
        if action == "observations" {
            let arguments: Vec<_> = args.collect();
            let result = match arguments.as_slice() {
                [] => myrmeon_runtime::credentials::account_observations(None),
                [account] => myrmeon_runtime::credentials::account_observations(Some(account)),
                _ => Err(EconError::Unsupported("credentials observations [ACCOUNT]")),
            };
            match result {
                Ok(receipt) => println!("{}", receipt.canonical_string()),
                Err(error) => { eprintln!("{error}"); std::process::exit(2); }
            }
            return;
        }
        if action == "fees" {
            let arguments: Vec<_> = args.collect();
            let invalid = || EconError::Unsupported("BINANCE_FEE_UNAVAILABLE");
            let result = match arguments.as_slice() {
                [account, revision, symbol] => revision.parse::<i64>().map_err(|_| invalid())
                    .and_then(|revision| myrmeon_runtime::credentials::read_fees(account, revision, symbol)),
                _ => Err(invalid()),
            };
            match result {
                Ok(receipt) => println!("{}", receipt.canonical_string()),
                Err(error) => { eprintln!("{error}"); std::process::exit(2); }
            }
            return;
        }
        if action == "read" {
            let arguments: Vec<_> = args.collect();
            let result = match arguments.as_slice() {
                [account] => myrmeon_runtime::credentials::read_account(account),
                [account, flag, path] if flag == "--config" =>
                    myrmeon_runtime::credentials::read_account_configured(account, std::path::Path::new(path)),
                _ => Err(EconError::Unsupported("credentials read ACCOUNT [--config SERVICE]")),
            };
            match result {
                Ok(receipt) => println!("{}", receipt.canonical_string()),
                Err(error) => { eprintln!("{error}"); std::process::exit(2); }
            }
            return;
        }
        if action != "setup" && action != "setup-window" && args.next().is_some() {
            eprintln!("INVALID_CREDENTIAL_ARGUMENTS");
            std::process::exit(2);
        }
        if action == "setup" || (cfg!(windows) && action == "setup-window") {
            let mut prefill: Option<myrmeon_runtime::credentials::setup::Prefill> = None;
            if action == "setup" || action == "setup-window" {
                let mut venue = None;
                let mut product = None;
                let mut account = None;
                while let Some(flag) = args.next() {
                    let value = match args.next() {
                        Some(value) => value,
                        None => { eprintln!("setup-window flags require a value"); std::process::exit(2); }
                    };
                    match flag.as_str() {
                        "--venue" => venue = Some(value),
                        "--product" => product = Some(value),
                        "--account" => account = Some(value),
                        _ => { eprintln!("unknown setup-window flag"); std::process::exit(2); }
                    }
                }
                if let (Some(venue), Some(product)) = (venue.as_deref(), product.as_deref()) {
                    prefill = myrmeon_runtime::credentials::setup::Prefill::new(
                        venue, product, account.as_deref());
                    if prefill.is_none() {
                        eprintln!("unsupported venue/product");
                        std::process::exit(2);
                    }
                } else if account.is_some() {
                    eprintln!("--account requires --venue and --product");
                    std::process::exit(2);
                }
            }
            let result = if action == "setup" {
                myrmeon_runtime::credentials::setup::launch_with(prefill)
            } else {
                myrmeon_runtime::credentials::setup::window_with(prefill)
            };
            if let Err(error) = result { eprintln!("{error}"); std::process::exit(2); }
            return;
        }
        match myrmeon_runtime::credentials::operator_command(&action, std::io::stdin().lock()) {
            Ok(reply) => println!("{}", reply.canonical_string()),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(2);
            }
        }
        return;
    }

    let history_view = std::env::args().nth(1).as_deref() == Some("history-live-view");
    if history_view || std::env::args().nth(1).as_deref() == Some("history-live") {
        let arguments: Vec<_> = std::env::args().skip(2).collect();
        let result = match arguments.as_slice() {
            [lane, section, offset, limit, extra @ ..] if extra.is_empty() || (!history_view && extra.len() == 1) => match (offset.parse(), limit.parse()) {
                (Ok(offset), Ok(limit)) if history_view => myrmeon_runtime::history::read_live_view(
                    std::path::Path::new(lane), section, offset, limit),
                (Ok(offset), Ok(limit)) => myrmeon_runtime::history::read_live_contract(
                    std::path::Path::new(lane), section, offset, limit, extra.first().map(String::as_str)),
                _ => Err(EconError::InvalidInput("HISTORY_PAGE_INVALID".into())),
            },
            _ if history_view => Err(EconError::InvalidInput(
                "usage: myrmeon-control history-live-view ABSOLUTE_LANE SECTION OFFSET LIMIT".into())),
            _ => Err(EconError::InvalidInput(
                "usage: myrmeon-control history-live ABSOLUTE_LANE SECTION OFFSET LIMIT [CONTRACT]".into())),
        };
        match result {
            Ok(reply) => println!("{}", reply.canonical_string()),
            Err(error) => { eprintln!("{error}"); std::process::exit(2); }
        }
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("history") {
        let arguments: Vec<_> = std::env::args().skip(2).collect();
        let result = match arguments.as_slice() {
            [lane, installation, section, offset, limit] => {
                match (offset.parse(), limit.parse()) {
                    (Ok(offset), Ok(limit)) => myrmeon_runtime::history::read(
                        std::path::Path::new(lane), installation, section, offset, limit),
                    _ => Err(EconError::InvalidInput("HISTORY_PAGE_INVALID".into())),
                }
            }
            _ => Err(EconError::InvalidInput(
                "usage: myrmeon-control history ABSOLUTE_LANE INSTALL_ID SECTION OFFSET LIMIT".into())),
        };
        match result {
            Ok(reply) => println!("{}", reply.canonical_string()),
            Err(error) => { eprintln!("{error}"); std::process::exit(2); }
        }
        return;
    }
    if myrmeon_runtime::cli::print_info(env!("CARGO_BIN_NAME"), "history ABSOLUTE_LANE INSTALL_ID SECTION OFFSET LIMIT | validate-lane SERVICE [READER] | inspect-live-worker WORKER | credentials setup | credentials status | credentials read ACCOUNT [--config SERVICE] | credentials fees ACCOUNT REVISION SYMBOL | capital grant|revoke|extend|delegate | --config FILE --action ACTION | --action capital-scoped --capability FILE --request FILE") {
        return;
    }
    if std::env::args().len()==1 { eprintln!("usage: myrmeon-control --config FILE --action status|stop|recover|strategy-status|install-strategy|activate-strategy|pause-strategy|resume-paused-strategy|restore-clean-strategy|strategy-view|strategy-review");std::process::exit(2);}
    match run() {
        Ok(reply) => println!("{}", reply.canonical_string()),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    }
}
