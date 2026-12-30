//! Management/control client used by the supervisor, CLI and the MCP facade.
//! It is a management path only: never a direct order submission interface.

use crate::protocol;
use myrmeon_core::error::{EconError, Result};
use myrmeon_core::event::{ControlAction, ControlCommand};
use myrmeon_core::ids::{Mode, ScopeId};
use myrmeon_core::json::Json;
use myrmeon_platform::ipc::{handshake_client, read_frame, set_timeouts, write_frame, PeerRole};
use std::net::TcpStream;

#[derive(Debug, Clone)]
pub struct ControlClientConfig {
    pub addr: String,
    pub token: String,
    pub control_token: String,
    pub boot_file: std::path::PathBuf,
    pub mode: Mode,
    pub scope: String,
}

impl ControlClientConfig {
    pub fn load(path: &std::path::Path) -> Result<ControlClientConfig> {
        let value = crate::jsonutil::load(path)?;
        Self::from_document(&value)
    }

    pub fn from_document(value: &Json) -> Result<ControlClientConfig> {
        Ok(ControlClientConfig {
            addr: crate::jsonutil::string(&value, "control_addr")?,
            token: crate::jsonutil::string(&value, "token")?,
            control_token: crate::jsonutil::string(&value, "control_token")?,
            boot_file: std::path::PathBuf::from(crate::jsonutil::string(&value, "boot_file")?),
            mode: Mode::parse(value.str_field("mode")?)?,
            scope: crate::jsonutil::string(&value, "scope")?,
        })
    }
}

pub fn connect(config: &ControlClientConfig, boot: &str) -> Result<TcpStream> {
    let mut stream = TcpStream::connect(&config.addr)
        .map_err(|e| EconError::InvalidInput(format!("control connect: {e}")))?;
    set_timeouts(&stream, 10_000, 10_000)
        .map_err(|e| EconError::InvalidInput(format!("control socket: {e}")))?;
    handshake_client(&mut stream, PeerRole::Control, &config.token, boot, "control-client")
        .map_err(|e| EconError::InvalidInput(format!("control handshake: {e}")))?;
    Ok(stream)
}

pub fn send_with_stream(
    stream: &mut TcpStream,
    config: &ControlClientConfig,
    command: ControlCommand,
) -> Result<Json> {
    send_control_frame(stream, config, protocol::control_message(&command))
}

fn send_control_frame(stream: &mut TcpStream, config: &ControlClientConfig, message: Json) -> Result<Json> {
    let message = message.set("control_token", Json::str(&config.control_token));
    write_frame(stream, &message)
        .map_err(|e| EconError::InvalidInput(format!("control send: {e}")))?;
    read_frame(stream).map_err(|e| EconError::InvalidInput(format!("control reply: {e}")))
}

pub fn send(config: &ControlClientConfig, boot: &str, command: ControlCommand) -> Result<Json> {
    let mut stream = connect(config, boot)?;
    send_with_stream(&mut stream, config, command)
}

pub fn stop(config: &ControlClientConfig, boot: &str, reason: &str) -> Result<Json> {
    let scope = ScopeId::new(&config.scope)?;
    let command = ControlCommand::new(
        "control-client",
        format!("stop-{}", crate::jsonutil::now_ns()),
        config.mode,
        scope.clone(),
        0,
        None,
        ControlAction::Stop {
            scope,
            reason: reason.to_string(),
        },
    )?;
    send(config, boot, command)
}

pub fn status(config: &ControlClientConfig, boot: &str) -> Result<Json> {
    status_report(config, boot, false)
}

pub fn status_report(config: &ControlClientConfig, boot: &str, historical: bool) -> Result<Json> {
    status_with_client_tag(config, boot, historical, None)
}

pub fn account_refresh(config: &ControlClientConfig, boot: &str, writer: &str) -> Result<Json> {
    let command = ControlCommand::new(
        "control-client", format!("refresh-{}", crate::jsonutil::now_ns()), config.mode,
        ScopeId::new(&config.scope)?, 0, None, ControlAction::Status,
    )?;
    let message = protocol::control_message(&command).set("refresh_writer", Json::str(writer));
    send_control_frame(&mut connect(config, boot)?, config, message)
}

pub fn status_with_client_tag(
    config: &ControlClientConfig, boot: &str, historical: bool, query: Option<Json>,
) -> Result<Json> {
    let command = ControlCommand::new(
        "control-client",
        format!("status-{}", crate::jsonutil::now_ns()),
        config.mode,
        ScopeId::new(&config.scope)?,
        0,
        None,
        ControlAction::Status,
    )?;
    let mut message = protocol::control_message(&command);
    if let Some(query) = query {
        message = message.set("client_tag_query", query);
    }
    if historical {
        message = message.set("performance", Json::str("historical"));
    }
    send_control_frame(&mut connect(config, boot)?, config, message)
}

pub fn capital(config: &ControlClientConfig, boot: &str, principal: &str, request: &Json) -> Result<Json> {
    let mut stream = connect(config, boot)?;
    let message = protocol::message("CAPITAL_CONTROL")
        .set("control_token", Json::str(&config.control_token))
        .set("principal", Json::str(principal))
        .set("scope", Json::str(&config.scope)).set("mode", Json::str(config.mode.as_str()))
        .set("request", request.clone());
    write_frame(&mut stream, &message)
        .map_err(|e| EconError::InvalidInput(format!("capital control send: {e}")))?;
    read_frame(&mut stream)
        .map_err(|e| EconError::InvalidInput(format!("capital control reply: {e}")))
}

/// The restricted client uses a separate credential and never loads operator control tokens.
pub fn scoped_capital(capability: &Json, request: &Json) -> Result<Json> {
    use crate::credentials::capital_access::{CLIENT_SCHEMA, ROLE};
    let invalid = || EconError::InvalidInput("CAPITAL_CAPABILITY_CONFIGURATION_INVALID".into());
    if capability.str_field("schema") != Ok(CLIENT_SCHEMA) {
        return Err(invalid());
    }
    let addr = capability.str_field("control_addr")?.parse::<std::net::SocketAddr>().map_err(|_| invalid())?;
    if !addr.ip().is_loopback() {
        return Err(invalid());
    }
    let mut stream = TcpStream::connect(addr).map_err(|e| EconError::InvalidInput(format!("capital connect: {e}")))?;
    set_timeouts(&stream, 10_000, 10_000).map_err(|e| EconError::InvalidInput(format!("capital socket: {e}")))?;
    let hello = Json::object().set("type", Json::str("HELLO")).set("role", Json::str(ROLE))
        .set("token", Json::str(capability.str_field("token")?))
        .set("boot_namespace", Json::str(capability.str_field("boot_namespace")?))
        .set("logical_session", Json::str("capital-agent")).set("pid", Json::int(std::process::id() as i64));
    write_frame(&mut stream, &hello).map_err(|e| EconError::InvalidInput(format!("capital handshake send: {e}")))?;
    if read_frame(&mut stream).ok().and_then(|reply| reply.str_field("type").ok().map(str::to_owned)).as_deref() != Some("WELCOME") {
        return Err(EconError::InvalidInput("CAPITAL_CAPABILITY_REJECTED".into()));
    }
    let message = protocol::message("CAPITAL_CONTROL")
        .set("scope", Json::str(capability.str_field("scope")?)).set("mode", Json::str(capability.str_field("mode")?))
        .set("request", request.clone());
    write_frame(&mut stream, &message).map_err(|e| EconError::InvalidInput(format!("capital control send: {e}")))?;
    read_frame(&mut stream).map_err(|e| EconError::InvalidInput(format!("capital control reply: {e}")))
}

/// Request recovery with a trusted approval reference.
///
/// The client only refuses an empty reference early (a management command without an
/// approval is never sent); the authoritative verification against the service-configured
/// trusted approval store happens inside the Trading Service, which also binds the
/// approval to this lane's scope/tag, mode, risk domain, stream and one-shot use.
pub fn recover(config: &ControlClientConfig, boot: &str, approval_ref: &str) -> Result<Json> {
    if approval_ref.trim().is_empty() {
        return Err(EconError::InvalidInput(
            "RECOVERY_APPROVAL_REQUIRED: approval_ref must name an entry in the trusted approval store"
                .into(),
        ));
    }
    let scope = ScopeId::new(&config.scope)?;
    let command = ControlCommand::new(
        "control-client",
        format!("recover-{}", crate::jsonutil::now_ns()),
        config.mode,
        scope.clone(),
        0,
        Some(approval_ref.to_string()),
        ControlAction::RequestRecovery {
            scope,
            approval_ref: Some(approval_ref.to_string()),
        },
    )?;
    send(config, boot, command)
}
