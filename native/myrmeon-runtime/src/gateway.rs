//! Gateway actual writer: the only place that puts an approved order on the wire.
//!
//! The Gateway owns no economic state: it converts a one-shot claim into actual-writer
//! `TransportFact`s and the Trading Service installs those facts in its single Economic
//! Core turn. This revision implements the V2.1 directive §16 gateway requirements:
//!
//! * **Strategy-tag STOP** (not one global stopped bool). A STOP is a `StopRecord` scoped
//!   by *target* (whole writer lane **or one real strategy tag**), by *logical session*,
//!   by *auth generation* and by *writer capability* (the authenticated venue connection
//!   epoch reported by the transport). `stop_strategy(A)` closes only strategy A: strategy
//!   B on the same account keeps trading, already-sent requests keep their facts, and
//!   `UNKNOWN`/fill reports continue to install into the Core. Orders that were already
//!   handed to the venue before STOP are never "un-sent" by it.
//! * **No business lock across the network write.** The lane gate mutex is held only for
//!   the non-blocking final-admission decision (mode, one-shot claim, effective STOP,
//!   deadline, auth generation, token bucket). The potentially blocking
//!   `VenueTransport::send_order` runs on the writer thread with no gate mutex held, so a
//!   slow/hung venue write can never delay `stop`, `resume`, status reads or another
//!   writer lane. The STOP linearisation point is that final claim: every order dequeued
//!   *after* STOP observes the stop record and is proved locally-not-sent.
//! * **Background facts/latency logging.** `WRITER_STARTED`/`HANDED_OFF`/
//!   `POSSIBLY_SENT`/`PROVEN_NOT_SENT` are still delivered to the Service sink in strictly
//!   increasing `writer_sequence` order, but the append-only fact log and the latency
//!   sample log are produced by an independent logger thread through an unbounded,
//!   non-blocking channel. Fact logging performs no writer file I/O. The log backlog
//!   (`log_backlog()`), written/failed/not-queued counters are observable and no fact is
//!   silently dropped.
//! * **Final-write-boundary checks preserved**: one-shot claim, deadline, auth generation,
//!   per-(account, endpoint) token bucket; `PROVEN_NOT_SENT` with the stable
//!   `stop-closed`/`deadline`/`auth-generation`/`rate-limit` wire digests for locally
//!   not sent attempts; `HANDED_OFF` for a returned write; `POSSIBLY_SENT` when the write
//!   may have failed after handoff (never `PROVEN_NOT_SENT`).
//! * **Early-report-safe and rejected-keeps-facts**: `WRITER_STARTED` is enqueued to the
//!   Service after the first positive header write and before the body, so a venue report that races the local return is
//!   processed after the writer-start install; the post-write outcome fact still installs
//!   on top of a terminal state (the Core keeps transport facts on terminal orders).
//!
//! # Service integration (replaces `GatewayGate` / `GatewayOrder` / `spawn_gateway`)
//!
//! ```ignore
//! // 1. Assembly (once, next to `connect_venue`). `venue_transport` is produced by
//! //    `adapter::VenueAdapter::transport()`. The writer capability defaults to the
//! //    transport's capability (endpoint + authenticated venue session); set
//! //    `config.logical_session` to the service lane's epoch-qualified session identity.
//! let mut gw_config = gateway::service_writer_config(
//!     format!("gw-{}-e{epoch}", std::process::id()),
//!     config.mode,
//!     config.account.clone(),
//!     config.venue_addr.clone(),
//!     config.rate_capacity,
//!     config.rate_refill_per_second,
//!     core.auth_generation(),
//!     management_stopped,
//!     &config.status_file,
//! );
//! gw_config.logical_session = format!("trading-service-{epoch}");
//! // gw_config.writer_capability stays empty -> adopted from the venue transport.
//! let gateway = gateway::GatewayWriter::spawn(
//!     gw_config,
//!     venue_transport,
//!     authority.clone(),
//!     Box::new({
//!         let tx = tx.clone();
//!         move |event: gateway::GatewayEvent| match event {
//!             gateway::GatewayEvent::Fact(fact) => { let _ = tx.send(Event::GatewayFact(fact)); }
//!             gateway::GatewayEvent::RefusedCancelOpen(proof) => {
//!                 let _ = tx.send(Event::RefusedCancelOpen(proof));
//!             }
//!             gateway::GatewayEvent::TransportError(detail) => {
//!                 let _ = tx.send(Event::GatewayError(detail));
//!             }
//!         }
//!     }),
//! );
//!
//! // 2. Lane-wide STOP (existing `handle_stop` call site). `stop()` keeps the trusted
//! //    in-process signature; the validated control-plane form rejects stale authority.
//! gateway.stop();
//! //    Strategy-tag STOP (STOP A must not stop B on the same account):
//! let authority = gateway.authority(&command.command_id);
//! gateway.stop_with_authority(
//!     gateway::StopTarget::strategy(&strategy_id),
//!     &authority,
//!     reason,
//! )?;
//!
//! // 3. Recovery: publish the new generation first, then reopen.
//! gateway.set_auth_generation(core.auth_generation());
//! gateway.resume();                    // clears every stop record for this lane
//! gateway.resume_strategy(&strategy_id); // or reopen one strategy only
//!
//! // 4. Order handoff (in `handle_proposal`): replaces `gateway_tx.try_send(queued)`.
//! if !runtime.gateway.submit(order.clone(), queued_mono_ns) {
//!     runtime.backpressure = true;
//! }
//!
//! // 5. Status: `gateway.sent_count()`, `gateway.is_stopped()`,
//! //    `gateway.is_strategy_stopped(&strategy)`, `gateway.stop_scope_json()`,
//! //    `gateway.claimed_count()`, `gateway.in_flight_count()`,
//! //    `gateway.log_backlog()` / `log_written()` / `log_failures()`.
//! // 6. Shutdown (end of `run`): `runtime.gateway.shutdown();` (drains the log queue).
//! ```
//!
//! The writer thread is the only sender of `TransportFact`s. Facts are delivered in
//! strictly increasing `writer_sequence` order, which is what the Core requires.

use crate::market_publication::MarketTicket;
use crate::protocol;
use myrmeon_core::cancel::CancelIntent;
use myrmeon_core::error::{EconError, Result};
use myrmeon_core::event::{ApprovedOrderRef, TransportFact, TransportKind};
use myrmeon_core::ids::{Digest, InstrumentId, LogicalOrderId, Mode, RiskDomainId, SendAttemptId, StrategyId};
use myrmeon_core::json::Json;
use myrmeon_core::risk::TokenBucket;
use myrmeon_core::time::{AuthorityClock, AuthorityClockHandle, MonoTime};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

#[cfg(all(test, feature = "paper-fee-fixtures"))]
#[path = "gateway_paper_capacity.rs"]
pub(crate) mod paper_capacity;

#[cfg(all(test, feature = "paper-fee-fixtures"))]
pub(crate) static PAPER_ZERO_FIRST: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
use std::sync::{mpsc, Arc, Mutex};
use std::thread;

/// Writer identifier prefix used by the Trading Service (`gw-<pid>`).
pub const WRITER_ID_PREFIX: &str = "gw";

// ---------------------------------------------------------------------------------------
// STOP model: strategy tag / logical session / auth generation / writer capability
// ---------------------------------------------------------------------------------------

/// Why the writer proved that a logical order was never handed to the venue.
///
/// These reasons are *locally-not-sent*: no wire bytes exist for the order. They are the
/// only way the gateway may emit `PROVEN_NOT_SENT`; an order that was actually written is
/// never "unsent" afterwards, even if the exchange rejects it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotSentReason {
    /// A lane-wide or strategy-tag STOP record blocked the attempt before the claim.
    StopClosed,
    /// Reusing a trusted decision key with different content quarantines its owner.
    DecisionIdentityConflict,
    /// The final-write-boundary deadline check failed.
    DeadlineExpired,
    /// The Parent's absolute authorization for this installed strategy has expired.
    StrategyAuthorizationExpired,
    RiskRestricted,
    /// The Core's authorization generation advanced after this order was approved.
    StaleAuthGeneration,
    /// The per-(account, endpoint) token bucket refused the attempt.
    RateLimited,
    /// The order belongs to another execution mode (never claimed by this writer).
    ModeMismatch,
    /// The logical order was already claimed by an earlier dequeue (one-shot).
    DuplicateClaim,
    /// The exact simulated execution book was not written on this venue connection.
    MarketNotWritten,
    #[cfg(feature = "interval")]
    IntervalBookInvalidated,
}

impl NotSentReason {
    pub fn as_str(self) -> &'static str {
        match self {
            NotSentReason::StopClosed => "STOP_CLOSED",
            NotSentReason::DecisionIdentityConflict => "DECISION_IDENTITY_CONFLICT",
            NotSentReason::DeadlineExpired => "DEADLINE_EXPIRED",
            NotSentReason::RiskRestricted => "RISK_RESTRICTED",
            NotSentReason::StrategyAuthorizationExpired => "STRATEGY_AUTHORIZATION_EXPIRED",
            NotSentReason::StaleAuthGeneration => "STALE_AUTH_GENERATION",
            NotSentReason::RateLimited => "RATE_LIMITED",
            NotSentReason::ModeMismatch => "MODE_MISMATCH",
            NotSentReason::DuplicateClaim => "DUPLICATE_CLAIM",
            NotSentReason::MarketNotWritten => "MARKET_NOT_WRITTEN",
            #[cfg(feature = "interval")]
            NotSentReason::IntervalBookInvalidated => "INTERVAL_BOOK_INVALIDATED",
        }
    }

    /// Wire digest carried by the locally-not-sent transport fact. Stable values are
    /// part of the evidence contract (`deadline` and `rate-limit` are unchanged from
    /// the original `service.rs` writer, `stop-closed` from the task-3 gateway).
    pub fn wire_digest(self) -> Digest {
        Digest::of(
            match self {
                NotSentReason::StopClosed => b"stop-closed".as_slice(),
                NotSentReason::DecisionIdentityConflict => b"decision-identity-conflict".as_slice(),
                NotSentReason::DeadlineExpired => b"deadline".as_slice(),
                NotSentReason::RiskRestricted => b"risk-restricted".as_slice(),
                NotSentReason::StrategyAuthorizationExpired => b"strategy-authorization-expired".as_slice(),
                NotSentReason::StaleAuthGeneration => b"auth-generation".as_slice(),
                NotSentReason::RateLimited => b"rate-limit".as_slice(),
                NotSentReason::ModeMismatch => b"mode-mismatch".as_slice(),
                NotSentReason::DuplicateClaim => b"duplicate-claim".as_slice(),
                NotSentReason::MarketNotWritten => b"market-not-written".as_slice(),
                #[cfg(feature = "interval")]
                NotSentReason::IntervalBookInvalidated => b"interval-book-invalidated".as_slice(),
            },
        )
    }
}

/// What a management STOP closes.
///
/// A STOP is never a bare global boolean: it is a record with a target, and a per-strategy
/// target closes exactly one real strategy tag. Strategies that share the same account
/// (and therefore the same writer lane) keep trading.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum StopTarget {
    /// The whole writer lane (all strategies served by this writer).
    Lane,
    /// Exactly one real strategy tag (`StrategyId::as_str` of the approved order).
    Strategy(String),
}

impl StopTarget {
    pub fn strategy(strategy: &StrategyId) -> StopTarget {
        StopTarget::Strategy(strategy.as_str().to_string())
    }

    pub fn strategy_tag(tag: impl Into<String>) -> StopTarget {
        StopTarget::Strategy(tag.into())
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            StopTarget::Lane => "LANE",
            StopTarget::Strategy(_) => "STRATEGY",
        }
    }

    pub fn strategy_hex(&self) -> Option<&str> {
        match self {
            StopTarget::Lane => None,
            StopTarget::Strategy(tag) => Some(tag.as_str()),
        }
    }

    /// True when this target closes orders of `order_strategy`.
    pub fn matches(&self, order_strategy: &StrategyId) -> bool {
        match self {
            StopTarget::Lane => true,
            StopTarget::Strategy(tag) => tag == order_strategy.as_str(),
        }
    }

    pub fn to_json(&self) -> Json {
        Json::object()
            .set("target", Json::str(self.as_str()))
            .set(
                "strategy_tag",
                match self.strategy_hex() {
                    Some(tag) => Json::str(tag.to_string()),
                    None => Json::Null,
                },
            )
    }
}

/// Authority context carried by a management STOP/resume command.
///
/// A STOP is accepted only from the live writer session, for the auth generation the Core
/// is currently authorizing, and addressed to this writer's capability (the authenticated
/// venue connection epoch). A stale, foreign or superseded STOP is rejected *without*
/// changing any gate state, so an old command can never close a lane that was re-authorized
/// by a later generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriterAuthority {
    pub logical_session: String,
    pub auth_generation: u64,
    pub writer_capability: String,
    pub command_id: String,
}

impl WriterAuthority {
    pub fn new(
        logical_session: impl Into<String>,
        auth_generation: u64,
        writer_capability: impl Into<String>,
        command_id: impl Into<String>,
    ) -> WriterAuthority {
        WriterAuthority {
            logical_session: logical_session.into(),
            auth_generation,
            writer_capability: writer_capability.into(),
            command_id: command_id.into(),
        }
    }

    pub fn to_json(&self) -> Json {
        Json::object()
            .set("logical_session", Json::str(self.logical_session.clone()))
            .set("auth_generation", Json::int(self.auth_generation as i64))
            .set(
                "writer_capability",
                Json::str(self.writer_capability.clone()),
            )
            .set("command_id", Json::str(self.command_id.clone()))
    }
}

/// One recorded stop, part of the gateway's observable gate state (status/evidence).
///
/// The record is *scoped*: it blocks only orders whose strategy tag matches the target,
/// processed by this logical session/writer capability. A lane-wide `resume()` (approved
/// recovery) clears the records; a generation bump alone never opens the gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopRecord {
    pub target: StopTarget,
    pub logical_session: String,
    pub auth_generation: u64,
    pub writer_capability: String,
    pub reason: String,
    pub command_id: String,
    pub mono_ns: i64,
}

impl StopRecord {
    pub fn to_json(&self) -> Json {
        let mut value = Json::object()
            .set("schema", Json::str("myrmeon-gateway-stop/1"))
            .set("logical_session", Json::str(self.logical_session.clone()))
            .set("auth_generation", Json::int(self.auth_generation as i64))
            .set(
                "writer_capability",
                Json::str(self.writer_capability.clone()),
            )
            .set("reason", Json::str(self.reason.clone()))
            .set("command_id", Json::str(self.command_id.clone()))
            .set("mono_ns", Json::int(self.mono_ns));
        let target = self.target.to_json();
        value = value
            .set("target", target.get("target").cloned().unwrap_or(Json::Null))
            .set(
                "strategy_tag",
                target.get("strategy_tag").cloned().unwrap_or(Json::Null),
            );
        value
    }

    /// A record only ever belongs to the lane it was inserted for (defensive re-check so a
    /// stale/copy-mutated record can never block a different session or capability).
    pub fn blocks(&self, order: &ApprovedOrderRef, lane: &LaneIdentity) -> bool {
        self.logical_session == lane.logical_session
            && self.writer_capability == lane.writer_capability
            && self.target.matches(&order.strategy_instance)
    }
}

/// Typed rejection of a STOP/resume that does not carry this writer's authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopRejected {
    WriterCapabilityMismatch { expected: String, observed: String },
    SessionMismatch { expected: String, observed: String },
    StaleAuthGeneration { current: u64, observed: u64 },
    EmptyStrategyTag,
    /// The control command did not present the permission required for this operation.
    PermissionDenied { expected: String, observed: String },
    /// The control command named a different risk domain than this writer serves.
    RiskDomainMismatch { expected: String, observed: String },
    /// This writer lane has no configured risk-domain identity: scoped control is refused.
    RiskDomainNotConfigured,
    /// The strategy tag is not authorized to trade through this lane (fail closed).
    UnauthorizedStrategy { tag: String },
}

impl StopRejected {
    pub fn as_str(&self) -> &'static str {
        match self {
            StopRejected::WriterCapabilityMismatch { .. } => "WRITER_CAPABILITY_MISMATCH",
            StopRejected::SessionMismatch { .. } => "SESSION_MISMATCH",
            StopRejected::StaleAuthGeneration { .. } => "STALE_AUTH_GENERATION",
            StopRejected::EmptyStrategyTag => "EMPTY_STRATEGY_TAG",
            StopRejected::PermissionDenied { .. } => "PERMISSION_DENIED",
            StopRejected::RiskDomainMismatch { .. } => "RISK_DOMAIN_MISMATCH",
            StopRejected::RiskDomainNotConfigured => "RISK_DOMAIN_NOT_CONFIGURED",
            StopRejected::UnauthorizedStrategy { .. } => "UNAUTHORIZED_STRATEGY",
        }
    }

    pub fn to_json(&self) -> Json {
        let value = Json::object().set("code", Json::str(self.as_str()));
        match self {
            StopRejected::WriterCapabilityMismatch { expected, observed } => value
                .set("expected", Json::str(expected.clone()))
                .set("observed", Json::str(observed.clone())),
            StopRejected::SessionMismatch { expected, observed } => value
                .set("expected", Json::str(expected.clone()))
                .set("observed", Json::str(observed.clone())),
            StopRejected::StaleAuthGeneration { current, observed } => value
                .set("expected", Json::int(*current as i64))
                .set("observed", Json::int(*observed as i64)),
            StopRejected::EmptyStrategyTag => value,
            StopRejected::PermissionDenied { expected, observed } => value
                .set("expected", Json::str(expected.clone()))
                .set("observed", Json::str(observed.clone())),
            StopRejected::RiskDomainMismatch { expected, observed } => value
                .set("expected", Json::str(expected.clone()))
                .set("observed", Json::str(observed.clone())),
            StopRejected::RiskDomainNotConfigured => value,
            StopRejected::UnauthorizedStrategy { tag } => {
                value.set("strategy_tag", Json::str(tag.clone()))
            }
        }
    }
}

impl std::fmt::Display for StopRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StopRejected::WriterCapabilityMismatch { expected, observed } => write!(
                f,
                "writer capability mismatch: expected {expected}, got {observed}"
            ),
            StopRejected::SessionMismatch { expected, observed } => {
                write!(f, "logical session mismatch: expected {expected}, got {observed}")
            }
            StopRejected::StaleAuthGeneration { current, observed } => write!(
                f,
                "stale STOP authority: current auth generation {current}, observed {observed}"
            ),
            StopRejected::EmptyStrategyTag => f.write_str("empty strategy tag"),
            StopRejected::PermissionDenied { expected, observed } => write!(
                f,
                "control permission denied: expected {expected}, observed {observed}"
            ),
            StopRejected::RiskDomainMismatch { expected, observed } => write!(
                f,
                "risk domain mismatch: expected {expected}, observed {observed}"
            ),
            StopRejected::RiskDomainNotConfigured => {
                f.write_str("writer lane has no configured risk-domain identity")
            }
            StopRejected::UnauthorizedStrategy { tag } => {
                write!(f, "strategy {tag} is not authorized to trade through this lane")
            }
        }
    }
}

/// Identity of the writer lane a stop record belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LaneIdentity {
    logical_session: String,
    writer_capability: String,
}

// ---------------------------------------------------------------------------------------
// I06: control-plane contract (strategy tag + authenticated session + generation +
// target risk domain + permission) -> durable strategy-scoped revocation
// ---------------------------------------------------------------------------------------

/// Durable schema of one strategy revocation record.
pub const STRATEGY_REVOCATION_SCHEMA: &str = "myrmeon-strategy-revocation/1";

/// Permission a control command must present for a scoped writer operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlPermission {
    StopStrategy,
    StopLane,
}

impl ControlPermission {
    pub fn as_str(self) -> &'static str {
        match self {
            ControlPermission::StopStrategy => "STOP_STRATEGY",
            ControlPermission::StopLane => "STOP_LANE",
        }
    }

    pub fn parse(text: &str) -> std::result::Result<ControlPermission, StopRejected> {
        match text {
            "STOP_STRATEGY" => Ok(ControlPermission::StopStrategy),
            "STOP_LANE" => Ok(ControlPermission::StopLane),
            other => Err(StopRejected::PermissionDenied {
                expected: "STOP_STRATEGY|STOP_LANE".into(),
                observed: other.to_string(),
            }),
        }
    }
}

/// Control-plane-facing strategy STOP request.
///
/// The trusted control plane authenticates the session, checks the operator permission
/// and resolves the *real* target risk domain before this structure is built. The Gateway
/// then maps `(strategy_tag, authenticated_session, auth_generation, target_risk_domain,
/// permission)` to an exactly-one-strategy STOP and refuses anything stale, foreign,
/// mis-scoped or unauthorized without touching gate state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrategyStopRequest {
    pub command_id: String,
    pub strategy_tag: String,
    pub authenticated_session: String,
    pub auth_generation: u64,
    pub writer_capability: String,
    pub target_risk_domain: RiskDomainId,
    pub permission: ControlPermission,
    pub reason: String,
}

impl StrategyStopRequest {
    pub fn to_json(&self) -> Json {
        Json::object()
            .set("command_id", Json::str(self.command_id.clone()))
            .set("strategy_tag", Json::str(self.strategy_tag.clone()))
            .set(
                "authenticated_session",
                Json::str(self.authenticated_session.clone()),
            )
            .set("auth_generation", Json::int(self.auth_generation as i64))
            .set(
                "writer_capability",
                Json::str(self.writer_capability.clone()),
            )
            .set(
                "target_risk_domain",
                Json::str(self.target_risk_domain.as_str()),
            )
            .set("permission", Json::str(self.permission.as_str()))
            .set("reason", Json::str(self.reason.clone()))
    }

    pub fn from_json(value: &Json) -> Result<StrategyStopRequest> {
        Ok(StrategyStopRequest {
            command_id: value.str_field("command_id")?.to_string(),
            strategy_tag: value.str_field("strategy_tag")?.to_string(),
            authenticated_session: value.str_field("authenticated_session")?.to_string(),
            auth_generation: value.int_field("auth_generation")? as u64,
            writer_capability: value.str_field("writer_capability")?.to_string(),
            target_risk_domain: RiskDomainId::new(value.str_field("target_risk_domain")?)?,
            permission: ControlPermission::parse(value.str_field("permission")?)
                .map_err(|rejected| EconError::InvalidInput(rejected.to_string()))?,
            reason: value.str_field("reason")?.to_string(),
        })
    }
}

/// Durable revocation record produced by a validated strategy STOP.
///
/// The control plane must persist this record (fsync + read-back) **after** the in-memory
/// send gate is closed and **before** the management ACK is emitted. On restart the record
/// is re-installed on the new writer session/generation/capability using
/// [`GatewayWriter::install_durable_revocations`]; the strategy stays revoked while the
/// rest of the account keeps trading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrategyRevocation {
    pub command_id: String,
    pub strategy_tag: String,
    /// Service-owned capital contract and command fingerprints. Legacy records
    /// still close the gate but cannot identify a particular capital contract.
    pub capital_stop: Option<(Digest, Digest)>,
    pub risk_domain: RiskDomainId,
    pub authenticated_session: String,
    pub auth_generation: u64,
    pub writer_capability: String,
    pub writer_id: String,
    pub reason: String,
    pub mono_ns: i64,
}

impl StrategyRevocation {
    pub fn to_json(&self) -> Json {
        let mut row = Json::object();
        if let Some((target, command)) = self.capital_stop {
            row = row.set("capital_stop", Json::object()
                .set("target_digest", Json::str(target.hex()))
                .set("command_digest", Json::str(command.hex())));
        }
        row.set("schema", Json::str(STRATEGY_REVOCATION_SCHEMA))
            .set("command_id", Json::str(self.command_id.clone()))
            .set("strategy_tag", Json::str(self.strategy_tag.clone()))
            .set("risk_domain", Json::str(self.risk_domain.as_str()))
            .set(
                "authenticated_session",
                Json::str(self.authenticated_session.clone()),
            )
            .set("auth_generation", Json::int(self.auth_generation as i64))
            .set(
                "writer_capability",
                Json::str(self.writer_capability.clone()),
            )
            .set("writer_id", Json::str(self.writer_id.clone()))
            .set("reason", Json::str(self.reason.clone()))
            .set("mono_ns", Json::int(self.mono_ns))
    }

    pub fn from_json(value: &Json) -> Result<StrategyRevocation> {
        if value.str_field("schema")? != STRATEGY_REVOCATION_SCHEMA {
            return Err(EconError::Unsupported("strategy revocation schema"));
        }
        let capital_stop = match value.get("capital_stop") {
            None => None,
            Some(binding) => {
                let digest = |key| -> Result<Digest> {
                    let text = binding.str_field(key)?;
                    if !text.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) {
                        return Err(EconError::Unsupported("invalid capital STOP digest"));
                    }
                    Digest::parse_hex(text)
                };
                if binding.as_object().map(|fields| fields.len()) != Some(2) {
                    return Err(EconError::Unsupported("invalid capital STOP identity"));
                }
                Some((digest("target_digest")?, digest("command_digest")?))
            }
        };
        Ok(StrategyRevocation {
            capital_stop,
            command_id: value.str_field("command_id")?.to_string(),
            strategy_tag: value.str_field("strategy_tag")?.to_string(),
            risk_domain: RiskDomainId::new(value.str_field("risk_domain")?)?,
            authenticated_session: value.str_field("authenticated_session")?.to_string(),
            auth_generation: value.int_field("auth_generation")? as u64,
            writer_capability: value.str_field("writer_capability")?.to_string(),
            writer_id: value.str_field("writer_id")?.to_string(),
            reason: value.str_field("reason")?.to_string(),
            mono_ns: value.int_field("mono_ns")?,
        })
    }

    pub fn to_line(&self) -> String {
        self.to_json().canonical_string()
    }
}

/// Result of one validated control-plane strategy STOP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrategyStopControlOutcome {
    pub record: StopRecord,
    pub revocation: StrategyRevocation,
}

impl StrategyStopControlOutcome {
    pub fn to_json(&self) -> Json {
        Json::object()
            .set("schema", Json::str("myrmeon-strategy-stop-control/1"))
            .set("stop_record", self.record.to_json())
            .set("revocation", self.revocation.to_json())
    }
}

// A crash can leave the complete final object without its line separator.
// Never append onto a malformed prefix, even when the caller is retrying.
fn revocation_writer(path: &Path) -> std::result::Result<std::fs::File, String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::OpenOptions::new().read(true).create(true).append(true).open(path)
        .map_err(|error| format!("open revocation log: {error}"))?;
    let end = file.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
    if end > 0 {
        file.seek(SeekFrom::End(-1)).map_err(|e| e.to_string())?;
        let mut byte = [0];
        file.read_exact(&mut byte).map_err(|e| e.to_string())?;
        if byte[0] != b'\n' {
            load_revocations(path)?;
            file.write_all(b"\n").map_err(|e| e.to_string())?;
        }
    }
    Ok(file)
}

pub(crate) fn sync_revocations(path: &Path) -> std::result::Result<(), String> {
    revocation_writer(path)?.sync_all().map_err(|e| e.to_string())
}

/// Append one revocation record durably: append-only line, flush + `sync_all`, then read
/// the file back and verify the exact line is observable. Returns `Err` on any I/O or
/// verification failure. The caller keeps the memory gate closed and reports the durable
/// ACK as DEGRADED (fail closed) when this fails.
pub fn persist_revocation(
    path: &Path,
    revocation: &StrategyRevocation,
) -> std::result::Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| format!("create dir: {error}"))?;
    }
    let line = revocation.to_line();
    let mut file = revocation_writer(path)?;
    file.write_all(line.as_bytes())
        .and_then(|_| file.write_all(b"\n"))
        .and_then(|_| file.flush())
        .and_then(|_| file.sync_all())
        .map_err(|error| format!("append revocation: {error}"))?;
    let readback = std::fs::read_to_string(path)
        .map_err(|error| format!("read back revocation log: {error}"))?;
    if !readback.lines().any(|observed| observed == line) {
        return Err("revocation read-back mismatch".into());
    }
    Ok(())
}

/// Load the append-only revocation log. A missing file is an empty log; a malformed line,
/// wrong schema or duplicate command is an error so the caller can fail closed (restart
/// with no trustworthy control state must default to blocked).
pub fn load_revocations(
    path: &Path,
) -> std::result::Result<Vec<StrategyRevocation>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("read revocations: {error}")),
    };
    let mut records = Vec::new();
    let mut commands = BTreeSet::new();
    for (index, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let value = Json::parse(trimmed)
            .map_err(|error| format!("revocation line {} is not JSON: {error}", index + 1))?;
        let record = StrategyRevocation::from_json(&value)
            .map_err(|error| format!("revocation line {} is invalid: {error}", index + 1))?;
        if record.strategy_tag.trim().is_empty() {
            return Err(format!("revocation line {} has an empty strategy tag", index + 1));
        }
        if !commands.insert(record.command_id.clone()) {
            return Err(format!(
                "revocation line {} repeats command {}",
                index + 1,
                record.command_id
            ));
        }
        records.push(record);
    }
    Ok(records)
}

// ---------------------------------------------------------------------------------------
// I06: writer barrier hooks (verification only)
// ---------------------------------------------------------------------------------------

/// Observable writer-boundary points an injected barrier can block/inspect.
///
/// These hooks exist for verification harnesses (and evidence generation) only; production
/// writers are spawned without a barrier. They are invoked from the writer thread and never
/// while the lane-gate mutex is held, so a blocked barrier can never delay STOP, `submit`,
/// status reads or another writer lane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum WriterBarrierPoint {
    /// The order was dequeued; the lane-gate one-shot claim has NOT run yet.
    ClaimBefore,
    /// The one-shot claim ran and admitted the attempt to the write path, but the final
    /// pre-send fence has not run yet and no `WRITER_STARTED` fact exists.
    ClaimAfterSendBefore,
    /// The first kernel write returned a positive prefix and WRITER_STARTED was emitted.
    Sending,
    /// Candidate is ready, immediately before taking the final syscall fence.
    BeforeFirstWrite,
    /// The local write returned and its `HANDED_OFF`/`POSSIBLY_SENT` fact was emitted.
    HandoffAfter,
}

impl WriterBarrierPoint {
    pub fn as_str(self) -> &'static str {
        match self {
            WriterBarrierPoint::ClaimBefore => "CLAIM_BEFORE",
            WriterBarrierPoint::ClaimAfterSendBefore => "CLAIM_AFTER_SEND_BEFORE",
            WriterBarrierPoint::Sending => "SENDING",
            WriterBarrierPoint::BeforeFirstWrite => "BEFORE_FIRST_WRITE",
            WriterBarrierPoint::HandoffAfter => "HANDOFF_AFTER",
        }
    }
}

/// Test/evidence injection hook at the real writer boundary points.
pub trait WriterBarrier: Send + Sync {
    fn reached(&self, point: WriterBarrierPoint, order: &ApprovedOrderRef);
}

/// One approved order handed to the actual writer.
#[derive(Debug, Clone)]
pub struct GatewayOrder {
    // Volatile, order-bound evidence. Never sent to the venue or reconstructed from replay.
    personal_permit: Option<Arc<crate::service::personal_gateway::Permit>>,
    #[cfg(feature = "interval")]
    paper_terms: Option<crate::interval_paper::Terms>,
    grant: EnqueueGrant,
    capital_lease: Option<Digest>,
    cancel: Option<CancelIntent>,
    market: Option<MarketTicket>,
    pub order: ApprovedOrderRef,
    /// Monotonic time stamped by the Service when the order entered the writer queue.
    /// Used only for the latency sample, never for the deadline decision.
    pub queued_mono_ns: i64,
}

/// Result from a single authorized cancellation write. An I/O error after
/// the first byte remains uncertain. Neither success case releases funds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelOutcome {
    HandedOff,
    Refused,
}

/// Independent signed lookup supplied after an explicit cancellation refusal.
/// It cannot issue a command, stand in for an ACK, or settle an execution.
#[derive(Debug, Clone)]
pub struct RefusedCancelOpen {
    pub(crate) domain: RiskDomainId,
    pub(crate) order: LogicalOrderId,
    pub(crate) attempt: SendAttemptId,
    pub(crate) native_id: String,
    pub(crate) cumulative: myrmeon_core::fixed::Qty,
}

/// Events produced by the actual writer thread for the Service's single Core turn.
#[derive(Debug, Clone)]
pub enum GatewayEvent {
    /// Actual-writer transport fact, in strictly increasing `writer_sequence` order.
    Fact(TransportFact),
    /// Optional read-only evidence. It is outside the writer sequence.
    RefusedCancelOpen(RefusedCancelOpen),
    /// The venue transport is unusable (poisoned/dead). The Service should raise
    /// backpressure and take the STOP/recovery path; no economic state is mutated here.
    TransportError(String),
}

// ---------------------------------------------------------------------------------------
// I04: typed submit outcome for the trusted Core disposition
// ---------------------------------------------------------------------------------------

/// Why a bounded writer queue refused an approved order. Both cases prove that the order
/// never entered the actual send boundary, so the trusted Core may install a local
/// `PROVEN_NOT_SENT` disposition for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitRefused {
    /// The bounded FIFO was full: `try_send` refused, nothing was enqueued.
    QueueFull,
    /// The writer channel/thread is closed (shutdown or death): nothing was enqueued.
    WriterClosed,
}

impl SubmitRefused {
    pub fn as_str(self) -> &'static str {
        match self {
            SubmitRefused::QueueFull => "QUEUE_FULL",
            SubmitRefused::WriterClosed => "WRITER_CLOSED",
        }
    }
}

/// Trusted service-facing outcome of one attempt to hand an approved order to the writer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitAttemptOutcome {
    /// The writer FIFO accepted the order: it is now in the legal pending-handoff state.
    /// Exactly one claim/wire write may follow; the Service must NOT resubmit it.
    PendingHandoff,
    /// The order provably never entered the send boundary: install a local
    /// `PROVEN_NOT_SENT` disposition and seal the identity. Never blind-retry.
    NeverEnqueued(SubmitRefused),
    /// The identity was already sealed (finalized locally) by the Service: no wire bytes
    /// can be produced for it, and no new order identity may be created.
    Sealed,
}

impl SubmitAttemptOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            SubmitAttemptOutcome::PendingHandoff => "PENDING_HANDOFF",
            SubmitAttemptOutcome::NeverEnqueued(SubmitRefused::QueueFull) => "QUEUE_FULL",
            SubmitAttemptOutcome::NeverEnqueued(SubmitRefused::WriterClosed) => "WRITER_CLOSED",
            SubmitAttemptOutcome::Sealed => "SEALED",
        }
    }
}

/// Encloses one nonblocking application write. Transports re-enter on each remaining
/// fragment and after WouldBlock. Readiness, handshakes and serialization run outside.
pub type FirstWrite<'a> =
    dyn FnMut(&mut dyn FnMut() -> std::io::Result<usize>) -> std::io::Result<usize> + 'a;

pub trait VenueTransport: Send + Sync {
    /// One shutdown-only call after the last writer has published its facts.
    /// An adapter without a producer boundary cannot certify delivery.
    fn drain_reports(&self) -> std::io::Result<Vec<String>> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    fn send_order(&self, message: &Json, first: &mut FirstWrite<'_>) -> std::io::Result<()>;
    fn send_cancel(
        &self,
        _intent: &CancelIntent,
        _first: &mut FirstWrite<'_>,
    ) -> std::io::Result<()> {
        Err(std::io::ErrorKind::Unsupported.into())
    }

    fn cancel_outcome(
        &self,
        intent: &CancelIntent,
        first: &mut FirstWrite<'_>,
    ) -> std::io::Result<CancelOutcome> {
        self.send_cancel(intent, first).map(|()| CancelOutcome::HandedOff)
    }

    /// A positive result requires a fresh, authenticated, order-specific read.
    /// Transports without a complete native proof leave the refusal pending.
    fn refused_cancel_open(&self, _intent: &CancelIntent) -> Option<myrmeon_core::fixed::Qty> {
        None
    }

    /// Stable diagnostic endpoint, e.g. `tcp://127.0.0.1:51101`.
    fn endpoint(&self) -> String;

    /// Identity of the writer capability behind this transport: the authenticated venue
    /// connection/session epoch (not a secret). A management STOP must name this
    /// capability; a STOP addressed to a superseded capability is rejected. Default
    /// implementation derives a stable value from the endpoint so simple transports and
    /// tests need no extra wiring.
    fn capability(&self) -> String {
        format!("{}#default", self.endpoint())
    }
}

/// Static writer configuration. The rate bucket is scoped by `(account, endpoint)`,
/// i.e. one bucket per account/IP lane as required for a shared writer fence.
#[derive(Clone)]
pub struct GatewayWriterConfig {
    pub writer_id: String,
    pub require_simulated_market: bool,
    pub mode: Mode,
    /// Account identity of this execution lane (rate-scope key part 1).
    pub account: String,
    /// Venue endpoint/IP of this lane (rate-scope key part 2, e.g. `127.0.0.1:51101`).
    pub endpoint: String,
    pub rate_capacity: u64,
    pub rate_refill_per_second: u64,
    /// Auth generation installed by the Service at start/recovery.
    pub initial_auth_generation: u64,
    /// Start with the lane gate closed (durable STOP on disk / restart without restore).
    pub initial_stopped: bool,
    pub queue_capacity: usize,
    /// Bounded concurrent instruments. Each instrument remains FIFO.
    pub send_workers: usize,
    /// Epoch-qualified logical session of the trusted service that owns this writer.
    /// Empty value defaults to `writer_id` (which the Service already qualifies with the
    /// process epoch). Part of the STOP authority scope.
    pub logical_session: String,
    /// Writer capability this writer is authorized for. Empty value adopts
    /// `VenueTransport::capability()` at spawn (the authenticated venue connection).
    pub writer_capability: String,
    /// Append-only actual-writer fact log (canonical JSON lines). Optional.
    pub fact_log_path: Option<PathBuf>,
    /// Append-only latency samples (canonical JSON lines). Optional.
    pub latency_path: Option<PathBuf>,
    /// Injectable background-log record sink: `(path, canonical_json_line)`. Production
    /// uses the file appender; tests inject a slow/unavailable sink to prove that logging
    /// never blocks the order path. The sink runs on the dedicated logger thread only.
    pub log_writer: Option<Arc<dyn Fn(&Path, &str) + Send + Sync>>,
    /// Real risk domain this writer lane journals/serves. Required for the scoped
    /// control-plane STOP contract; `None` refuses domain-scoped control (fail closed).
    pub risk_domain: Option<RiskDomainId>,
    /// Strategy tags currently authorized to trade through this lane. The control plane
    /// registers/updates them from trusted configuration; an empty set refuses every
    /// strategy-tag STOP (fail closed, never fail-open).
    pub authorized_strategies: BTreeSet<String>,
    /// Verification-only writer barrier hook. Production writers leave this `None`.
    pub test_barrier: Option<Arc<dyn WriterBarrier>>,
}

impl std::fmt::Debug for GatewayWriterConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GatewayWriterConfig")
            .field("writer_id", &self.writer_id)
            .field("mode", &self.mode)
            .field("account", &self.account)
            .field("endpoint", &self.endpoint)
            .field("rate_capacity", &self.rate_capacity)
            .field("rate_refill_per_second", &self.rate_refill_per_second)
            .field("initial_auth_generation", &self.initial_auth_generation)
            .field("initial_stopped", &self.initial_stopped)
            .field("queue_capacity", &self.queue_capacity)
            .field("logical_session", &self.logical_session)
            .field("writer_capability", &self.writer_capability)
            .field("require_simulated_market", &self.require_simulated_market)
            .field("fact_log_path", &self.fact_log_path)
            .field("latency_path", &self.latency_path)
            .field("log_writer", &self.log_writer.is_some())
            .field("risk_domain", &self.risk_domain)
            .field("authorized_strategies", &self.authorized_strategies)
            .field("test_barrier", &self.test_barrier.is_some())
            .finish()
    }
}

impl GatewayWriterConfig {
    pub fn new(
        writer_id: impl Into<String>,
        mode: Mode,
        account: impl Into<String>,
        endpoint: impl Into<String>,
    ) -> GatewayWriterConfig {
        let writer_id = writer_id.into();
        GatewayWriterConfig {
            writer_id: writer_id.clone(),
            require_simulated_market: false,
            mode,
            account: account.into(),
            endpoint: endpoint.into(),
            rate_capacity: 50,
            rate_refill_per_second: 50,
            initial_auth_generation: 1,
            initial_stopped: false,
            queue_capacity: 256,
            send_workers: 1,
            logical_session: writer_id,
            writer_capability: String::new(),
            fact_log_path: None,
            latency_path: None,
            log_writer: None,
            risk_domain: None,
            authorized_strategies: BTreeSet::new(),
            test_barrier: None,
        }
    }

    /// `(account, endpoint)` rate scope key for this writer lane.
    pub fn rate_scope(&self) -> String {
        format!("{}@{}", self.account, self.endpoint)
    }

    /// Builder: exact logical service session the STOP authority must name.
    pub fn with_logical_session(mut self, logical_session: impl Into<String>) -> GatewayWriterConfig {
        self.logical_session = logical_session.into();
        self
    }

    /// Builder: pin the writer capability (default: adopted from the transport).
    pub fn with_writer_capability(
        mut self,
        writer_capability: impl Into<String>,
    ) -> GatewayWriterConfig {
        self.writer_capability = writer_capability.into();
        self
    }

    pub fn with_log_paths(mut self, fact_log: PathBuf, latency_log: PathBuf) -> GatewayWriterConfig {
        self.fact_log_path = Some(fact_log);
        self.latency_path = Some(latency_log);
        self
    }

    /// Builder: bind this lane to the real risk domain its control plane targets.
    pub fn with_risk_domain(mut self, risk_domain: RiskDomainId) -> GatewayWriterConfig {
        self.risk_domain = Some(risk_domain);
        self
    }

    /// Builder: trusted strategy tags authorized to trade through this lane.
    pub fn with_authorized_strategies(
        mut self,
        strategies: impl IntoIterator<Item = String>,
    ) -> GatewayWriterConfig {
        self.authorized_strategies = strategies.into_iter().collect();
        self
    }

    /// Builder: verification-only barrier injection.
    pub fn with_test_barrier(mut self, barrier: Arc<dyn WriterBarrier>) -> GatewayWriterConfig {
        self.test_barrier = Some(barrier);
        self
    }
}

// ---------------------------------------------------------------------------------------
// Background logging path (no file I/O on the order path)
// ---------------------------------------------------------------------------------------

#[derive(Default)]
struct LogCounters {
    submitted: AtomicU64,
    written: AtomicU64,
    failed: AtomicU64,
    not_queued: AtomicU64,
}

impl LogCounters {
    fn pending(&self) -> u64 {
        let submitted = self.submitted.load(Ordering::Relaxed);
        let done = self.written.load(Ordering::Relaxed)
            + self.failed.load(Ordering::Relaxed)
            + self.not_queued.load(Ordering::Relaxed);
        submitted.saturating_sub(done)
    }
}

struct LogRecord {
    path: PathBuf,
    line: Box<dyn FnOnce() -> String + Send>,
}

/// Non-blocking producer side of the background log. `mpsc::Sender::send` on an unbounded
/// channel never performs I/O and never blocks; the counters make the backlog observable.
struct AsyncLogClient {
    tx: Option<mpsc::Sender<LogRecord>>,
    counters: Arc<LogCounters>,
}

impl AsyncLogClient {
    fn log_line(&self, path: &Path, line: impl FnOnce() -> String + Send + 'static) {
        self.counters.submitted.fetch_add(1, Ordering::Relaxed);
        let Some(tx) = &self.tx else {
            self.counters.not_queued.fetch_add(1, Ordering::Relaxed);
            return;
        };
        if tx
            .send(LogRecord {
                path: path.to_path_buf(),
                line: Box::new(line),
            })
            .is_err()
        {
            self.counters.not_queued.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Owns the dedicated logger thread. Dropping (`shutdown`) closes the queue and joins the
/// thread, so a normal service shutdown flushes every queued record.
struct AsyncLogger {
    counters: Arc<LogCounters>,
    tx: Option<mpsc::Sender<LogRecord>>,
    join: Option<thread::JoinHandle<()>>,
}

impl AsyncLogger {
    fn spawn(
        sink: Option<Arc<dyn Fn(&Path, &str) + Send + Sync>>,
    ) -> AsyncLogger {
        let (tx, rx) = mpsc::channel::<LogRecord>();
        let counters = Arc::new(LogCounters::default());
        let thread_counters = counters.clone();
        let handle = thread::Builder::new()
            .name("myrmeon-gateway-log".into())
            .spawn(move || log_loop(rx, thread_counters, sink));
        match handle {
            Ok(join) => AsyncLogger {
                counters,
                tx: Some(tx),
                join: Some(join),
            },
            Err(err) => {
                eprintln!("gateway: cannot start background log thread: {err}");
                AsyncLogger {
                    counters,
                    tx: None,
                    join: None,
                }
            }
        }
    }

    fn client(&self) -> AsyncLogClient {
        AsyncLogClient {
            tx: self.tx.clone(),
            counters: self.counters.clone(),
        }
    }

    fn shutdown(&mut self) {
        self.tx.take();
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn log_loop(
    rx: mpsc::Receiver<LogRecord>,
    counters: Arc<LogCounters>,
    sink: Option<Arc<dyn Fn(&Path, &str) + Send + Sync>>,
) {
    while let Ok(record) = rx.recv() {
        let line = (record.line)();
        let ok = match &sink {
            Some(sink) => {
                sink(&record.path, &line);
                true
            }
            None => append_line(&record.path, &line),
        };
        if ok {
            counters.written.fetch_add(1, Ordering::Relaxed);
        } else {
            counters.failed.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn append_line(path: &Path, line: &str) -> bool {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            if let Err(err) = std::fs::create_dir_all(parent) {
                eprintln!("gateway: cannot create log directory {parent:?}: {err}");
                return false;
            }
        }
    }
    match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        Ok(mut file) => writeln!(file, "{line}").is_ok(),
        Err(err) => {
            eprintln!("gateway: cannot append log {path:?}: {err}");
            false
        }
    }
}

/// These are local placement checks, never venue responses or cancel results.
/// Accept only a typed refusal from the adapter, never its diagnostic text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PlacementRefusal {
    ExchangeAllowanceInsufficient,
    AdapterAllowanceInsufficient,
    AllowancePolicyUnmet,
    OutcomeOperatorNotApproved,
}

impl PlacementRefusal {
    const ALL: [Self; 4] = [
        Self::ExchangeAllowanceInsufficient,
        Self::AdapterAllowanceInsufficient,
        Self::AllowancePolicyUnmet,
        Self::OutcomeOperatorNotApproved,
    ];

    fn evidence(self) -> (Digest, &'static str) {
        let (wire, name) = match self {
            Self::ExchangeAllowanceInsufficient => ("exchange-allowance-insufficient", "EXCHANGE_ALLOWANCE_INSUFFICIENT"),
            Self::AdapterAllowanceInsufficient => ("adapter-allowance-insufficient", "ADAPTER_ALLOWANCE_INSUFFICIENT"),
            Self::AllowancePolicyUnmet => ("allowance-policy-unmet", "ALLOWANCE_POLICY_UNMET"),
            Self::OutcomeOperatorNotApproved => ("outcome-operator-not-approved", "OUTCOME_OPERATOR_NOT_APPROVED"),
        };
        (Digest::of(wire.as_bytes()), name)
    }
}

impl std::fmt::Display for PlacementRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.evidence().1)
    }
}
impl std::error::Error for PlacementRefusal {}

fn zero_prefix_digest(cause: Option<&std::io::Error>, cancelling: bool) -> Digest {
    use std::io::ErrorKind;
    let label: &[u8] = match cause {
        Some(e) if e.get_ref().is_some_and(|inner| inner.is::<crate::reconciliation::Exhausted>()) =>
            b"reconciliation-capacity-exhausted",
        Some(e) if e.kind() == ErrorKind::TimedOut => b"transport-timeout-before-prefix",
        Some(e) if e.kind() == ErrorKind::PermissionDenied => b"transport-permission-before-prefix",
        Some(e) if e.kind() == ErrorKind::InvalidInput => b"transport-validation-before-prefix",
        Some(e) if !cancelling => {
            if let Some(reason) = e.get_ref().and_then(|inner| inner.downcast_ref::<PlacementRefusal>()) {
                return reason.evidence().0;
            }
            b"transport-zero-prefix"
        }
        _ => b"transport-zero-prefix",
    };
    Digest::of(label)
}

// Shared by the background logger and read-only order projections. Never
// classify an ambiguous send as a refusal or change the canonical fact.
pub(crate) fn diagnostic_not_sent(kind: TransportKind, digest: Digest) -> Option<&'static str> {
    if !matches!(kind, TransportKind::ProvenNotSent | TransportKind::CancelProvenNotSent) {
        return None;
    }
    if kind == TransportKind::ProvenNotSent {
        static PLACEMENT: std::sync::OnceLock<BTreeMap<Digest, &'static str>> = std::sync::OnceLock::new();
        let labels = PLACEMENT.get_or_init(|| PlacementRefusal::ALL.into_iter().map(PlacementRefusal::evidence).collect());
        if let Some(label) = labels.get(&digest) {
            return Some(*label);
        }
    }
    static LABELS: std::sync::OnceLock<BTreeMap<Digest, &'static str>> = std::sync::OnceLock::new();
    let labels = LABELS.get_or_init(|| {
        use myrmeon_core::core::LocalNotSentReason::*;
        use NotSentReason::*;
        let mut map: BTreeMap<_, _> = [StopClosed, DecisionIdentityConflict, DeadlineExpired,
            RiskRestricted, StrategyAuthorizationExpired, StaleAuthGeneration, RateLimited, ModeMismatch,
            DuplicateClaim, MarketNotWritten,
            #[cfg(feature = "interval")]
            IntervalBookInvalidated,
        ].into_iter().map(|r| (r.wire_digest(), r.as_str())).collect();
        for cause in [WriterQueueFull, WriterChannelClosed, SealedBeforeHandoff] {
            map.insert(cause.wire_digest(), cause.as_str());
        }
        for (wire, name) in [
            ("reconciliation-capacity-exhausted", "RECONCILIATION_CAPACITY_EXHAUSTED"),
            ("transport-timeout-before-prefix", "TRANSPORT_TIMEOUT_BEFORE_PREFIX"),
            ("transport-permission-before-prefix", "TRANSPORT_PERMISSION_BEFORE_PREFIX"),
            ("transport-validation-before-prefix", "TRANSPORT_VALIDATION_BEFORE_PREFIX"),
            ("transport-zero-prefix", "TRANSPORT_ZERO_PREFIX"),
        ] {
            map.insert(Digest::of(wire.as_bytes()), name);
        }
        map
    });
    Some(labels.get(&digest).copied().unwrap_or("UNCLASSIFIED"))
}

#[test]
fn placement_refusal_requires_a_typed_unsent_order() {
    let generic = Digest::of(b"transport-zero-prefix");
    for refusal in PlacementRefusal::ALL {
        let error = std::io::Error::other(refusal);
        let digest = zero_prefix_digest(Some(&error), false);
        assert_eq!(diagnostic_not_sent(TransportKind::ProvenNotSent, digest), Some(refusal.evidence().1));
        assert_eq!(diagnostic_not_sent(TransportKind::CancelProvenNotSent, digest), Some("UNCLASSIFIED"));
        assert_eq!(diagnostic_not_sent(TransportKind::PossiblySent, digest), None);
        assert_eq!(diagnostic_not_sent(TransportKind::HandedOff, digest), None);
        assert_eq!(zero_prefix_digest(Some(&error), true), generic);
        let text = std::io::Error::other(refusal.to_string());
        assert_eq!(zero_prefix_digest(Some(&text), false), generic);
    }
    assert_eq!(zero_prefix_digest(None, false), generic);
    let timeout = std::io::Error::from(std::io::ErrorKind::TimedOut);
    assert_eq!(zero_prefix_digest(Some(&timeout), false), Digest::of(b"transport-timeout-before-prefix"));
}

#[test]
fn diagnostic_not_sent_decodes_only_proven_unsent_facts() {
    let limit = NotSentReason::RateLimited.wire_digest();
    assert_eq!(diagnostic_not_sent(TransportKind::ProvenNotSent, limit), Some("RATE_LIMITED"));
    assert_eq!(diagnostic_not_sent(TransportKind::CancelProvenNotSent,
        Digest::of(b"reconciliation-capacity-exhausted")), Some("RECONCILIATION_CAPACITY_EXHAUSTED"));
    assert_eq!(diagnostic_not_sent(TransportKind::ProvenNotSent,
        myrmeon_core::core::LocalNotSentReason::SealedBeforeHandoff.wire_digest()), Some("SEALED_BEFORE_HANDOFF"));
    #[cfg(feature = "interval")]
    assert_eq!(diagnostic_not_sent(TransportKind::ProvenNotSent,
        NotSentReason::IntervalBookInvalidated.wire_digest()), Some("INTERVAL_BOOK_INVALIDATED"));
    assert_eq!(diagnostic_not_sent(TransportKind::PossiblySent, limit), None);
    assert_eq!(diagnostic_not_sent(TransportKind::HandedOff, limit), None);
    assert_eq!(diagnostic_not_sent(TransportKind::ProvenNotSent, Digest::ZERO), Some("UNCLASSIFIED"));
}

fn fact_log_line(
    fact: &TransportFact,
    writer_id: &str,
    account: &str,
    endpoint: &str,
) -> String {
    let mut line = Json::object()
        .set("schema", Json::str("myrmeon-gateway-fact-log/1"))
        .set("writer_id", Json::str(writer_id.to_string()))
        .set("account", Json::str(account.to_string()))
        .set("endpoint", Json::str(endpoint.to_string()))
        .set("fact", fact.to_json());
    if let Some(reason) = diagnostic_not_sent(fact.kind, fact.wire_digest) {
        line = line.set("not_sent_reason", Json::str(reason));
    }
    line.canonical_string()
}



// ---------------------------------------------------------------------------------------
// Lane gate: the only shared business state; held only for the non-blocking decision
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum Admission {
    /// Order belongs to another mode: never claimed, never written, no fact.
    Skip,
    /// One-shot claim: an earlier dequeue already owns this logical order; no fact.
    DuplicateClaim,
    /// Final-boundary verdict: locally not sent, emit `PROVEN_NOT_SENT`.
    NotSent { reason: NotSentReason, clock: MonoTime },
    /// Cleared every check; this writer owns the single wire write for this attempt.
    Send { clock: MonoTime },
}

// A controlled proof belongs to one immutable queue item. No lookup by
// strategy can grant another placement permission to trade while blocked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SpotStamp {
    epoch: u64,
    observed_ms: i64,
    expires_mono_ns: i64,
}

/// The lane gate state. STOP records are a *set of scoped records*, never one global bool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EnqueueGrant {
    independent: Option<SpotStamp>,
    // Personal and leased placements share the account risk revision.
    // Personal deadlines and bound cancellations keep their own rules.
    capital_epoch: u64,
    personal: bool,
    risk:(u64,u64),
    lane: u64,
    strategy: u64,
}

// Retain the original release scope while history and Journal I/O are
// outstanding. A STOP followed by resume cannot revive the earlier request.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct SpotFence(EnqueueGrant, u64);

/// Original writer and grant at personal admission, before Journal acknowledgement.
/// The reservation itself changes the resource view, so its proof is checked after ACK.
#[derive(Clone)]
pub(crate) struct PersonalFence {
    // Shared integrity failures also retire a placement awaiting Journal ACK.
    epoch: u64,
    lane: LaneIdentity,
    grant: EnqueueGrant,
    review: Arc<PlacementReview>,
    // The original native Worker session. A replacement has a different
    // input flag, even when its strategy and approval are unchanged.
    worker_input: Option<Arc<AtomicBool>>,
}

impl PersonalFence {
    pub(crate) fn with_worker_input(mut self, input: Option<Arc<AtomicBool>>) -> Self {
        self.worker_input = input;
        self
    }

    fn worker_closed(&self) -> bool {
        self.worker_input.as_ref().is_some_and(|closed| closed.load(Ordering::Acquire))
    }

    pub(crate) fn resolved_hold(&self) -> bool {
        self.review.resolved_hold.load(Ordering::Acquire)
    }

    pub(crate) fn follows_hold(&self) -> bool {
        self.review.entered_hold.load(Ordering::Acquire)
    }

    pub(crate) fn leased_source(&self) -> Option<(u64, Digest)> {
        match self.review.source {
            PlacementSource::Leased(sid, lease) => Some((sid, lease)),
            _ => None,
        }
    }

    // The original grant is immutable. Each consecutive, economically
    // verified hold transition may advance only this review's risk cut.
    fn reviewed_grant(&self) -> EnqueueGrant {
        let mut grant = self.grant;
        grant.capital_epoch = self.review.capital_epoch.load(Ordering::Acquire);
        grant
    }

    pub(crate) fn reviewed_reports(&self) -> u64 {
        self.review.reviewed_reports.load(Ordering::Acquire)
    }
}

// The original authority decides which dependencies get reviewed. Only
// a worker-bound exit can carry a capital lease against retained reserves.
#[derive(Clone)]
pub(crate) enum PlacementSource {
    Personal { retained: bool, request: Arc<str> },
    // A normal Worker retains all ordinary gates. Reviewing an outstanding
    // report never supplies a restart or independent-reserve permission.
    Ordinary,
    Leased(u64, Digest),
    Worker(u64, Digest),
    Exit { through: u64, worker: Option<(u64, Digest)> },
}

// The queue owns this review from admission through the last write fragment.
// An intervening failure retires just the dependent order, even if the next
// observation would allow a new request. The gate owns no queue entries.
struct PlacementReview {
    epoch: u64,
    reviewed_reports: AtomicU64,
    order: ApprovedOrderRef,
    source: PlacementSource,
    // Retain the stricter pre-decision proof for independent capital orders.
    scoped_worker: bool,
    capital_epoch: AtomicU64,
    entered_hold: AtomicBool,
    resolved_hold: AtomicBool,
    // Local reservation changes concern only an order with no positive byte.
    // STOP, lease and observation checks still apply to all fragments.
    first_write_retired: AtomicBool,
    revoked: AtomicBool,
}

impl PlacementReview {
    fn proof_active(&self, proof: &crate::account_watch::Fence, now: i64) -> bool {
        let order = &self.order;
        if matches!(self.source, PlacementSource::Ordinary | PlacementSource::Leased(..))
            && !self.entered_hold.load(Ordering::Acquire) {
            return !proof.stale(order.auth_generation, now);
        }
        proof.valid_until.is_some()
            && proof.proof_generation == Some(order.auth_generation)
            && !proof.stale(order.auth_generation, now)
            && (!(self.scoped_worker || self.entered_hold.load(Ordering::Acquire)
                && matches!(self.source, PlacementSource::Leased(..) | PlacementSource::Exit { worker: Some(_), .. }))
                || proof.worker_lease_restriction(
                &order.strategy_instance, matches!(self.source, PlacementSource::Exit { .. }),
                now, order.auth_generation,
            ).is_none())
    }

    fn continuous(&self, old: &crate::account_watch::Fence, next: &crate::account_watch::Fence, now: i64) -> bool {
        let instrument = &self.order.instrument;
        if !self.proof_active(next, now) || next.order(&self.order, now)
            || old.inventory.is_some() != next.inventory.is_some()
            || old.inventory_quote != next.inventory_quote
            || old.inventory_bases.get(instrument) != next.inventory_bases.get(instrument)
        {
            return false;
        }
        match (&old.resources, &next.resources) {
            (None, None) => true,
            (Some(a), Some(b)) => {
                // An overlap must be continuous. Observation times, block heights
                // and audit sequences can advance without changing the wallet.
                a.stamp.fresh(self.order.auth_generation, now)
                    && a.stamp.epoch == b.stamp.epoch
                    && a.stamp.observed_ns <= b.stamp.observed_ns
                    && old.inventory_bases.get(instrument).into_iter()
                        .chain(old.inventory_quote.as_ref().filter(|_| self.order.side == myrmeon_core::ids::Side::Buy))
                        .all(|asset| a.continuous_asset(b, asset))
            }
            _ => false,
        }
    }
}

impl EnqueueGrant {
    fn deadline_expired(self, cancel: bool, now: i64, deadline: i64) -> bool {
        // Personal placements expire at the deadline, just as at journal release.
        // Preserve the existing inclusive window for other writer operations.
        now > deadline || (now == deadline && !cancel && self.personal)
    }
}

#[test]
fn t08_only_personal_placements_exclude_the_deadline_tick() {
    let personal = EnqueueGrant {
        independent: None,
        capital_epoch: 0, personal: true, risk: (0, 0), lane: 0, strategy: 0 };
    let ordinary = EnqueueGrant { personal: false, ..personal };
    assert!(!personal.deadline_expired(false, 9, 10));
    assert!(personal.deadline_expired(false, 10, 10));
    assert!(!personal.deadline_expired(true, 10, 10));
    assert!(!ordinary.deadline_expired(false, 10, 10));
    assert!(ordinary.deadline_expired(false, 11, 10));
}

#[derive(Debug, Clone, Copy)]
struct StrategyLease {
    approval: Digest,
    expires_at_ns: i64,
    expires_mono_ns: i64,
}

// A continuous grant belongs to the exact ready session. A consumed
// one-shot is handed off by the Service and outlives its Worker.
struct CapitalLease {
    grant: StrategyLease,
    worker: Option<(u64, Arc<AtomicBool>)>,
}

impl CapitalLease {
    fn active(&self, utc_ns: i64, mono_ns: i64) -> bool {
        !self.grant.expired(utc_ns, mono_ns)
            && self.worker.as_ref().is_none_or(|(_, closed)| !closed.load(Ordering::Acquire))
    }
}

impl StrategyLease {
    fn expired(&self, wall_ns: i64, mono_ns: i64) -> bool {
        wall_ns >= self.expires_at_ns || mono_ns >= self.expires_mono_ns
    }
}

#[derive(Clone, Copy)]
pub(crate) struct WalletScopeDeadline {
    pub(crate) at: std::time::Instant,
    pub(crate) utc_ns: i64,
    #[cfg(test)]
    pub(crate) clock: Option<fn() -> std::time::Instant>,
}

impl WalletScopeDeadline {
    pub(crate) fn valid(self) -> bool {
        #[cfg(test)]
        let now = self.clock.unwrap_or(std::time::Instant::now)();
        #[cfg(not(test))]
        let now = std::time::Instant::now();
        now < self.at && crate::jsonutil::now_ns() < self.utc_ns
    }
}

#[path = "gateway_paper_review.rs"]
mod paper_review;
pub(crate) use paper_review::{PaperReview, PaperStopAnchor};

pub(crate) struct SharedPaperRelease {
    /// Original Worker and execution Reader, in that order. EOF is published
    /// by ingress before the Service can process the queued disconnect.
    pub(crate) first_sessions: [Arc<std::sync::atomic::AtomicBool>; 2],
    pub(crate) review: Arc<PaperReview>,
    pub(crate) approval: Digest,
    pub(crate) sibling_stops: BTreeMap<String, String>,
}

struct SharedPaperScope {
    strategy: StrategyId,
    generation: u64,
    lease: StrategyLease,
    gateway_approval: Digest,
    first_review: Option<Arc<PaperReview>>,
    first_sessions: [Arc<std::sync::atomic::AtomicBool>; 2],
    review_failed: bool,
}

impl SharedPaperScope {
    fn review_invalid(&self) -> bool {
        self.review_failed
            || (self.first_review.is_some()
                && self.first_sessions.iter().any(|closed| closed.load(Ordering::Acquire)))
    }
}

fn independent_loopback(endpoint: &str) -> bool {
    #[cfg(test)]
    if endpoint == "probe://v09-peer" { return true; }
    endpoint.parse::<std::net::SocketAddr>()
        .is_ok_and(|addr| addr.ip().is_loopback() && addr.port() != 0)
}

// The adapter authenticates the account and the endpoint. Pin that endpoint
// to the actual transport, keeping production and loopback mutually exclusive.
fn independent_target(mode: Mode, endpoint: &str) -> bool {
    match mode {
        Mode::Live => endpoint == crate::native_http::ProductionVenue::BinanceSpot.host(),
        Mode::LiveControlled => independent_loopback(endpoint),
        _ => false,
    }
}

#[test]
fn independent_sale_requires_numeric_loopback() {
    assert!(independent_loopback("127.0.0.1:8000"));
    assert!(independent_loopback("[::1]:8000"));
    for invalid in ["localhost:8000", "127.0.0.1:0", "192.0.2.1:8000", "[::]:8000"] {
        assert!(!independent_loopback(invalid));
    }
}

#[test]
fn independent_sale_pending_controls_survive_only_local_reservation() {
    let config = GatewayWriterConfig::new("probe", Mode::LiveControlled, "desk_2", "127.0.0.1:8002");
    let mut gate = LaneGate::new(&config, 0, AuthorityClockHandle::new("independent-gate"));
    let strategy = StrategyId::new("book").unwrap();
    let snapshot = |gate: &LaneGate| SpotFence(gate.grant_for(&strategy), gate.independent_controls);
    let original = snapshot(&gate);
    // Reservation consumes an old writer stamp without changing authority.
    gate.invalidate_independent_spot();
    assert!(snapshot(&gate) == original);
    // A control change and its reversal must still retire the pending cut.
    gate.change_independent_controls();
    gate.change_independent_controls();
    assert!(snapshot(&gate) != original);
}

#[test]
fn independent_sale_separates_native_endpoints() {
    use crate::native_http::ProductionVenue;
    let spot = ProductionVenue::BinanceSpot.host();
    let peer = "127.0.0.1:8443";
    assert!(independent_target(Mode::Live, spot));
    assert!(independent_target(Mode::LiveControlled, peer));
    assert!(!independent_target(Mode::LiveControlled, spot));
    assert!(!independent_target(Mode::Live, peer));
    assert!(!independent_target(Mode::Live, ProductionVenue::BinanceUsdM.host()));
    assert!(!independent_target(Mode::Live, &format!("{spot}.example")));
    assert!(!independent_target(Mode::Paper, peer));
}

// Only one first write can be pending for this account. Bind EOF to
// that exact order so a replacement Worker cannot revive a queued write.
struct SpotSession {
    order: LogicalOrderId,
    closed: Arc<std::sync::atomic::AtomicBool>,
    reports: crate::service::independent_spot::ReportPrefix,
}

impl SpotSession {
    fn active(&self, order: LogicalOrderId) -> bool {
        self.order == order && !self.closed.load(Ordering::Acquire)
    }
}

fn independent_risk_ready(
    fence: &crate::account_watch::Fence, strategy: &StrategyId, generation: u64, now: i64,
) -> bool {
    // An exception to the uncertainty fence needs full risk authority.
    // The ordinary reduction policy for Spot SELLs does not apply here.
    fence.valid_until.is_some() && fence.proof_generation == Some(generation)
        && fence.restriction(strategy, false, now, generation).is_none()
}

#[test]
fn independent_sale_rechecks_worker_before_first_byte() {
    let id = LogicalOrderId(Digest::of(b"sale"));
    let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let bound = SpotSession {
        order: id, closed: closed.clone(),
        reports: crate::service::independent_spot::ReportPrefix::empty(),
    };
    assert!(bound.active(id));
    assert!(!bound.active(LogicalOrderId(Digest::of(b"other"))));
    closed.store(true, Ordering::Release);
    assert!(!bound.active(id));
}

#[test]
fn independent_sale_requires_current_loss_marks_even_for_reduction() {
    let strategy = StrategyId::new("C").unwrap();
    let mut fence = crate::account_watch::Fence {
        valid_until: Some(100), proof_generation: Some(1), ..Default::default()
    };
    assert!(independent_risk_ready(&fence, &strategy, 1, 9));
    fence.strategies.insert(strategy.clone());
    assert!(fence.restriction(&strategy, true, 9, 1).is_none());
    assert!(!independent_risk_ready(&fence, &strategy, 1, 9));
    fence.strategies.clear();
    fence.strategy_expiry.insert(strategy.clone(), 10);
    assert!(independent_risk_ready(&fence, &strategy, 1, 9));
    assert!(!independent_risk_ready(&fence, &strategy, 1, 10));
    fence.strategy_expiry.clear();
    fence.mark_until = Some(10);
    assert!(!independent_risk_ready(&fence, &strategy, 1, 10));
}

#[test]
fn history_conflict_checks_only_consumed_inventory_and_retires_shared_grants() {
    use myrmeon_core::ids::Side::{Buy, Sell};
    let config = GatewayWriterConfig::new("probe", Mode::LiveControlled, "desk_2", "127.0.0.1:8002");
    let mut gate = LaneGate::new(&config, 0, AuthorityClockHandle::new("history-gate"));
    let a = InstrumentId::new("A").unwrap();
    let b = InstrumentId::new("B").unwrap();
    let strategy = StrategyId::new("book").unwrap();
    let original = gate.grant_for(&strategy);
    gate.set_history_conflict(false, BTreeSet::from([a.clone()]));
    assert!(gate.history_blocks(&a, Sell, false));
    assert!(!gate.history_blocks(&a, Buy, false));
    assert!(!gate.history_blocks(&b, Sell, false));
    assert!(gate.grant_for(&strategy) == original);
    gate.set_history_conflict(true, BTreeSet::new());
    assert!(gate.history_blocks(&b, Buy, false));
    assert!(!gate.history_blocks(&b, Sell, true));
    gate.set_history_conflict(false, BTreeSet::new());
    assert!(!gate.history_blocks(&b, Buy, false));
    assert!(gate.grant_for(&strategy) != original);
}

struct LaneGate {
    mode: Mode,
    shared_paper: Option<SharedPaperScope>,
    clock: AuthorityClockHandle,
    // None only on lanes without a wallet qualification requirement.
    usdm_scope: Option<WalletScopeDeadline>,
    risk: Option<crate::account_watch::Fence>,
    risk_epoch:u64,
    risk_strategy_epoch:BTreeMap<StrategyId,u64>,
    canceled: BTreeSet<SendAttemptId>,
    lane_grant: u64,
    strategy_grants: BTreeMap<String,u64>,
    strategy_leases: BTreeMap<String, StrategyLease>,
    capital_leases: BTreeMap<StrategyId, Option<CapitalLease>>,
    // A fresh lease can cover this writer's startup fence only. The lane
    // remains stopped for personal requests and every other session.
    restarted_workers: BTreeMap<StrategyId, (Digest, Arc<AtomicBool>)>,
    capital_epoch: u64,
    placement_epoch: u64,
    placement_reviews: Vec<std::sync::Weak<PlacementReview>>,
    independent_endpoint: Option<String>,
    independent_session: Option<SpotSession>,
    independent_epoch: u64,
    independent_controls: u64,
    #[cfg(all(test, feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
    recovered_sale: Option<cold_sale::Scope>,
    capital_risk_blocked: bool,
    history_shared: bool,
    history_positions: BTreeSet<InstrumentId>,
    capital_unobserved_attempts: BTreeSet<SendAttemptId>,
    identity_conflicts: BTreeSet<StrategyId>,
    stops: Vec<StopRecord>,
    begun: BTreeSet<LogicalOrderId>,
    /// I04: logical orders the trusted Service finalized locally (e.g. after a proven
    /// not-sent disposition). A later handoff attempt for the same identity can never
    /// produce wire bytes; it is proved locally not sent instead.
    sealed: BTreeSet<LogicalOrderId>,
    #[cfg(feature = "interval")]
    invalidated_series: BTreeMap<LogicalOrderId, NotSentReason>,
    #[cfg(feature="interval")]
    series_sessions: BTreeMap<LogicalOrderId,[Arc<std::sync::atomic::AtomicBool>;3]>,
    rate: TokenBucket,
    /// Attempts between the final claim and their post-write outcome fact. STOP never
    /// waits for these (the wire write runs without the gate mutex).
    in_flight: u64,
    /// Orders that reached the final admission decision (all outcomes, including not-sent).
    admitted: u64,
    not_sent: BTreeMap<&'static str, u64>,
}

impl LaneGate {
    fn new(config: &GatewayWriterConfig, now_ns: i64, clock: AuthorityClockHandle) -> LaneGate {
        LaneGate {
            mode: config.mode,
            shared_paper: None,
            clock,
            usdm_scope: None, risk:None,risk_epoch:0,risk_strategy_epoch:Default::default(),
            canceled: BTreeSet::new(),
            lane_grant: 0,
            strategy_grants: BTreeMap::new(),
            strategy_leases: BTreeMap::new(),
            capital_leases: BTreeMap::new(),
            restarted_workers: BTreeMap::new(),
            capital_epoch: 0,
            placement_epoch: 0,
            placement_reviews: Vec::new(),
            independent_endpoint: None,
            independent_session: None,
            independent_epoch: 0,
            independent_controls: 0,
            #[cfg(all(test, feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
            recovered_sale: None,
            capital_risk_blocked: false,
            history_shared: false,
            history_positions: BTreeSet::new(),
            capital_unobserved_attempts: BTreeSet::new(),
            identity_conflicts: BTreeSet::new(),
            stops: Vec::new(),
            begun: BTreeSet::new(),
            sealed: BTreeSet::new(),
            #[cfg(feature = "interval")]
            invalidated_series: BTreeMap::new(),
            #[cfg(feature="interval")]
            series_sessions:BTreeMap::new(),
            rate: TokenBucket::new(
                config.rate_capacity,
                config.rate_refill_per_second,
                now_ns,
            ),
            in_flight: 0,
            admitted: 0,
            not_sent: BTreeMap::new(),
        }
    }

    fn insert_stop(&mut self, record: StopRecord) {
        self.restarted_workers.retain(|id, _| !record.target.matches(id));
        // Repeated STOPs for the same scoped target replace the record instead of growing
        // an unbounded list; the latest reason/generation is the observable state.
        if let Some(existing) = self.stops.iter_mut().find(|existing| {
            existing.target == record.target
                && existing.logical_session == record.logical_session
                && existing.writer_capability == record.writer_capability
        }) {
            *existing = record;
        } else {
            self.stops.push(record);
        }
    }

    fn grant_for(&self, strategy: &StrategyId) -> EnqueueGrant {
        EnqueueGrant {
            independent: None,
            capital_epoch: self.capital_epoch, personal: false,
            risk:(self.risk_epoch,self.risk_strategy_epoch.get(strategy).copied().unwrap_or_default()), lane: self.lane_grant, strategy: self.strategy_grants.get(strategy.as_str()).copied().unwrap_or(0) }
    }

    fn clear_stops(&mut self, lane: &LaneIdentity, target: &StopTarget) -> usize {
        // This owner has spent the only allowed partial release. A later
        // generic resume must not erase a sibling fence or a new emergency STOP.
        if self.shared_paper.is_some() {
            return 0;
        }
        let before=self.stops.len();
        self.stops.retain(|record| record.logical_session != lane.logical_session
            || record.writer_capability != lane.writer_capability || &record.target != target);
        let cleared=before-self.stops.len();
        if cleared>0 {
            let epoch=match target {
                StopTarget::Lane => &mut self.lane_grant,
                StopTarget::Strategy(tag) => self.strategy_grants.entry(tag.clone()).or_default(),
            };
            *epoch=epoch.checked_add(1).expect("writer grant generation exhausted");
        }
        cleared
    }

    fn is_blocked(&self, order: &ApprovedOrderRef, lane: &LaneIdentity, scoped: bool) -> bool {
        self.stops.iter().any(|record| record.blocks(order, lane)
            && !(scoped && record.target == StopTarget::Lane
                && record.auth_generation == order.auth_generation
                && record.command_id == "startup" && record.reason == "INITIAL_STOP"))
    }

    fn lane_stopped(&self, lane: &LaneIdentity) -> bool {
        #[cfg(all(test, feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
        if self.recovered_sale.is_some() { return true; }
        self.stops.iter().any(|record| {
            record.logical_session == lane.logical_session
                && record.writer_capability == lane.writer_capability
                && record.target == StopTarget::Lane
        })
    }

    fn strategy_stopped(&self, lane: &LaneIdentity, strategy: &StrategyId) -> bool {
        if self.shared_paper.as_ref().is_some_and(|scope| scope.review_invalid() || scope.strategy != *strategy) {
            return true;
        }
        #[cfg(all(test, feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
        if self.recovered_sale.is_some() { return true; }
        self.stops.iter().any(|record| {
            record.logical_session == lane.logical_session
                && record.writer_capability == lane.writer_capability
                && record.target.matches(strategy)
        })
    }

    fn lane_records(&self, lane: &LaneIdentity) -> Vec<StopRecord> {
        let mut records: Vec<StopRecord> = self
            .stops
            .iter()
            .filter(|record| {
                record.logical_session == lane.logical_session
                    && record.writer_capability == lane.writer_capability
            })
            .cloned()
            .collect();
        records.sort_by(|a, b| {
            a.mono_ns
                .cmp(&b.mono_ns)
                .then_with(|| a.target.cmp(&b.target))
        });
        records
    }

    /// The single, non-blocking final-admission decision. Order of checks is the contract:
    /// sealed -> mode -> one-shot claim -> effective STOP -> deadline -> auth generation ->
    /// rate.
    fn decide(
        &mut self,
        order: &ApprovedOrderRef,
        cancel: Option<SendAttemptId>,
        config: &GatewayWriterConfig,
        lane: &LaneIdentity,
        auth_generation: u64,
        grant: EnqueueGrant,
        capital_lease: Option<Digest>,
        personal_permit: Option<&crate::service::personal_gateway::Permit>,
        clock: MonoTime,
    ) -> Admission {
        // A locally finalized identity can never produce wire bytes: prove it not sent
        // (never hand it to the transport, never create a second identity).
        if self.sealed.contains(&order.logical_order_id) {
            *self
                .not_sent
                .entry(NotSentReason::DuplicateClaim.as_str())
                .or_insert(0) += 1;
            return Admission::NotSent {
                reason: NotSentReason::DuplicateClaim,
                clock,
            };
        }
        if order.mode != config.mode {
            return Admission::Skip;
        }
        // One-shot claim: a logical order may begin at most once, ever, on this writer.
        let new_claim = match cancel {
            Some(attempt) => self.canceled.insert(attempt),
            None => self.begun.insert(order.logical_order_id),
        };
        if !new_claim {
            return Admission::DuplicateClaim;
        }
        self.admitted += 1;
        let verdict = if let Some(reason) = self.authority_blocker(order, lane, auth_generation, grant, capital_lease, personal_permit.map(|proof| (proof, false)), cancel.is_some(), &clock) {
            Admission::NotSent { reason, clock }
        } else if !self.rate.try_acquire(1, clock.ticks_ns) {
            Admission::NotSent {
                reason: NotSentReason::RateLimited,
                clock,
            }
        } else {
            self.in_flight += 1;
            Admission::Send { clock }
        };
        if let Admission::NotSent { reason, .. } = verdict {
            *self.not_sent.entry(reason.as_str()).or_insert(0) += 1;
        }
        verdict
    }

    fn finish_unsent(&mut self, reason: NotSentReason) {
        self.finish_write();
        *self.not_sent.entry(reason.as_str()).or_insert(0) += 1;
    }

    fn history_blocks(&self, instrument: &InstrumentId, side: myrmeon_core::ids::Side, cancel: bool) -> bool {
        !cancel && (self.history_shared
            || side == myrmeon_core::ids::Side::Sell && self.history_positions.contains(instrument))
    }

    fn set_history_conflict(&mut self, shared: bool, positions: BTreeSet<InstrumentId>) {
        if shared && !self.history_shared {
            self.invalidate_independent_spot();
            self.risk_epoch = self.risk_epoch.checked_add(1).expect("risk generation exhausted");
        }
        if !positions.is_empty() {
            self.revoke_reviews(|review| review.order.side == myrmeon_core::ids::Side::Sell
                && positions.contains(&review.order.instrument));
        }
        self.history_shared = shared;
        self.history_positions = positions;
    }

    fn authority_blocker(
        &self,
        order: &ApprovedOrderRef,
        lane: &LaneIdentity,
        auth_generation: u64,
        grant: EnqueueGrant,
        capital_lease: Option<Digest>,
        personal_permit: Option<(&crate::service::personal_gateway::Permit, bool)>,
        cancel: bool,
        clock: &MonoTime,
    ) -> Option<NotSentReason> {
        if self.history_blocks(&order.instrument, order.side, cancel) {
            return Some(NotSentReason::RiskRestricted);
        }
        // A shared restart never confers authority on the rest of the lane,
        // even if a later generic resume clears an individual STOP record.
        if let Some(scope) = &self.shared_paper {
            if scope.review_invalid() || order.mode != Mode::Paper || order.strategy_instance != scope.strategy
                || order.auth_generation != scope.generation || auth_generation != scope.generation
                || !self.strategy_leases.get(scope.strategy.as_str())
                    .is_some_and(|lease| lease.approval == scope.lease.approval)
                || scope.lease.expired(self.clock.contract_now_ns(), clock.ticks_ns)
            {
                return Some(NotSentReason::StopClosed);
            }
        }
        #[cfg(feature = "interval")]
        if !cancel {
            if let Some(reason) = self.invalidated_series.get(&order.logical_order_id) {
                return Some(*reason);
            }
            if self.series_sessions.get(&order.logical_order_id).is_some_and(|legs|legs.iter().any(|closed|closed.load(Ordering::Acquire))) {
                return Some(NotSentReason::IntervalBookInvalidated);
            }
        }
        #[cfg(all(test, feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
        if let Some(scope) = &self.recovered_sale {
            if !scope.permits(order, grant, cancel) || !self.stops.is_empty() {
                return Some(NotSentReason::StopClosed);
            }
            if !scope.current(clock) {
                return Some(NotSentReason::RiskRestricted);
            }
        }
        if let Some(stamp) = grant.independent {
            // Invalidation retires both the risk proof and its session pointer.
            // Report that cause before testing the still-current reader for EOF.
            if self.independent_epoch != stamp.epoch
                || self.independent_session.as_ref().is_some_and(|session| !session.reports.current()) {
                return Some(NotSentReason::RiskRestricted);
            }
            let active = self.independent_session.as_ref()
                .is_some_and(|session| session.active(order.logical_order_id));
            #[cfg(all(test, feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
            let active = active || self.recovered_sale.is_some(); // Scope::permits checked both sessions.
            if !active { return Some(NotSentReason::StrategyAuthorizationExpired); }
            let proof = self.risk.as_ref();
            #[cfg(all(test, feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
            let proof = self.recovered_sale.as_ref().map(|scope| &scope.fence).or(proof);
            let age = (crate::jsonutil::now_ns() / 1_000_000).saturating_sub(stamp.observed_ms);
            if cancel || grant.personal || order.mode != self.mode
                || self.independent_endpoint.is_none() || capital_lease.is_none()
                || order.product != myrmeon_core::ids::Product::Spot
                || !order.price.is_positive() || !order.qty.is_positive()
                || order.buy_budget.is_some() || order.perp_options.reduce_only
                || !self.capital_risk_blocked
                || clock.ticks_ns >= order.deadline_mono_ns
                || clock.ticks_ns >= stamp.expires_mono_ns || !(0..1000).contains(&age)
                || proof.is_none_or(|f| !independent_risk_ready(
                    f, &order.strategy_instance, order.auth_generation, clock.ticks_ns))
            {
                return Some(NotSentReason::RiskRestricted);
            }
        }
        let current=self.grant_for(&order.strategy_instance);
        let reviewed = personal_permit.map_or(grant, |(p, _)| p.fence().reviewed_grant());
        let isolated = personal_permit.is_some_and(|(p, _)| match p.fence().review.source {
            PlacementSource::Exit { worker, .. } =>
                worker.is_some_and(|(_, lease)| p.lease() == Some(lease)),
            PlacementSource::Ordinary => false,
            PlacementSource::Personal { retained, .. } => retained || p.fence().follows_hold(),
            PlacementSource::Leased(_, lease) => p.fence().follows_hold() && p.lease() == Some(lease),
            PlacementSource::Worker(..) => true,
        });
        // A reviewed, zero-prefix placement can prepare while the Service
        // accounts for an earlier write. Only the first-byte gate may wait.
        let can_wait = matches!(personal_permit, Some((_, false)));
        if self.identity_conflicts.contains(&order.strategy_instance) {
            Some(NotSentReason::DecisionIdentityConflict)
        } else if current.lane!=grant.lane || current.strategy!=grant.strategy
            || self.is_blocked(order, lane, !cancel && !grant.personal
                && (grant.independent.is_some() || isolated)
                && self.restarted_workers.get(&order.strategy_instance).is_some_and(|(lease, closed)|
                    Some(*lease) == capital_lease && !closed.load(Ordering::Acquire))) {
            Some(NotSentReason::StopClosed)
        } else if personal_permit.is_some_and(|(permit, _)| permit.fence().worker_closed()) {
            Some(NotSentReason::StrategyAuthorizationExpired)
        } else if personal_permit.is_some_and(|(permit, started)| {
            // Only the exact approved placement may use the retained-reserve proof.
            // Even if the shared block has since cleared, never revive a stale permit.
            cancel || grant.personal != matches!(permit.fence().review.source, PlacementSource::Personal { .. })
                || grant.personal && permit.lease().is_some()
                || capital_lease != permit.lease() || grant.independent.is_some()
                || match permit.fence().review.source {
                    PlacementSource::Leased(sid, lease) | PlacementSource::Worker(sid, lease)
                    | PlacementSource::Exit { worker: Some((sid, lease)), .. } =>
                        capital_lease != Some(lease) || self.capital_leases.get(&order.strategy_instance)
                            .and_then(Option::as_ref).and_then(|current| current.worker.as_ref())
                            .is_some_and(|(bound, _)| *bound != sid),
                    _ => false,
                }
                || &permit.fence().lane != lane || permit.fence().grant != grant
                || permit.fence().review.revoked.load(Ordering::Acquire)
                || !started && permit.fence().review.first_write_retired.load(Ordering::Acquire)
                || self.risk.as_ref().map_or(
                    !matches!(permit.fence().review.source, PlacementSource::Ordinary | PlacementSource::Leased(..))
                        || permit.fence().follows_hold(),
                    |f| !permit.fence().review.proof_active(f, clock.ticks_ns))
                // Preparing a request can overlap a registered batch. The
                // nonblocking write below still requires an exact reviewed cut.
                || !(permit.current(order, (!started).then_some(self.placement_epoch))
                    || !started && permit.pending(order, self.placement_epoch))
        }) {
            Some(NotSentReason::RiskRestricted)
        } else if !cancel && (current.risk!=grant.risk
            || (grant.personal && (reviewed.capital_epoch != self.capital_epoch
                    || (self.capital_risk_blocked && !isolated)
                    || self.risk.as_ref().is_none_or(|f| f.valid_until.is_none()
                        || f.proof_generation != Some(order.auth_generation)
                        || f.stale(order.auth_generation, clock.ticks_ns))))
            || (!can_wait && !self.capital_unobserved_attempts.is_empty()
                && (grant.personal || personal_permit.is_some() || capital_lease.is_some()))
            || self.usdm_scope.is_some_and(|scope| !scope.valid())
            || self.risk.as_ref().is_some_and(|r|r.order(order,clock.ticks_ns))) {
            Some(NotSentReason::RiskRestricted)
        } else if let Some(reason) = self.capital_lease_blocker(
            &order.strategy_instance, capital_lease, clock.ticks_ns, reviewed, cancel, isolated,
        ) {
            Some(reason)
        } else if !(cancel && grant.personal) && self.strategy_leases.get(order.strategy_instance.as_str())
            .is_some_and(|lease| lease.expired(self.clock.contract_now_ns(), clock.ticks_ns)) {
            Some(NotSentReason::StrategyAuthorizationExpired)
        } else if grant.deadline_expired(cancel, clock.ticks_ns, order.deadline_mono_ns) {
            Some(NotSentReason::DeadlineExpired)
        } else if order.auth_generation != auth_generation {
            Some(NotSentReason::StaleAuthGeneration)
        } else {
            None
        }
    }

    fn capital_lease_blocker(
        &self,
        strategy: &StrategyId,
        expected: Option<Digest>,
        mono_ns: i64,
        grant: EnqueueGrant,
        cancel: bool,
        isolated: bool,
    ) -> Option<NotSentReason> {
        if cancel {
            return None;
        }
        match self.capital_leases.get(strategy) {
            None if expected.is_none() => return None,
            Some(Some(lease)) if expected == Some(lease.grant.approval)
                && lease.active(self.clock.contract_now_ns(), mono_ns) => {}
            _ => return Some(NotSentReason::StrategyAuthorizationExpired),
        }
        // Clearing a block or accounting for a previously ambiguous write
        // cannot revive a placement that was already in the queue.
        let blocked = self.capital_risk_blocked && grant.independent.is_none() && !isolated;
        (blocked || grant.capital_epoch != self.capital_epoch)
            .then_some(NotSentReason::RiskRestricted)
    }

    fn revoke_reviews(&mut self, mut invalid: impl FnMut(&PlacementReview) -> bool) {
        self.placement_reviews.retain(|weak| {
            let Some(review) = weak.upgrade() else { return false; };
            if invalid(&review) {
                review.revoked.store(true, Ordering::Release);
                return false;
            }
            true
        });
    }

    fn change_independent_controls(&mut self) {
        self.independent_controls = self.independent_controls.checked_add(1)
            .expect("spot control generation exhausted");
        self.invalidate_independent_spot();
    }

    fn invalidate_independent_spot(&mut self) {
        self.independent_session = None;
        self.independent_epoch = self.independent_epoch.checked_add(1).expect("spot proof generation exhausted");
    }

    fn seal(&mut self, order: LogicalOrderId) -> bool {
        self.sealed.insert(order)
    }

    fn finish_write(&mut self) {
        self.in_flight = self.in_flight.saturating_sub(1);
    }
}

// ---------------------------------------------------------------------------------------
// In-process handle
// ---------------------------------------------------------------------------------------

/// In-process handle to the Gateway actual writer.
///
// Create the actual lane gate before starting any adapter producer. The
// writer consumes this handle once. Report producers cannot retain a writer
// or its sessions, even if a session itself carries a delivery proof.
pub(crate) struct PreparedGate(Arc<Mutex<LaneGate>>);
#[derive(Clone)]
pub(crate) struct ReportGate(std::sync::Weak<Mutex<LaneGate>>);

impl PreparedGate {
    pub(crate) fn new(config: &GatewayWriterConfig, clock: &AuthorityClockHandle) -> Self {
        Self(Arc::new(Mutex::new(LaneGate::new(config, clock.now().ticks_ns, clock.clone()))))
    }

    pub(crate) fn reports(&self) -> ReportGate {
        ReportGate(Arc::downgrade(&self.0))
    }
}

impl ReportGate {
    // Publish Worker EOF in the same order as a nonblocking write. Never
    // queue SessionClosed or do socket I/O while holding the writer gate.
    pub(crate) fn worker_eof(&self, closed: &AtomicBool) {
        let gate = self.0.upgrade();
        let _guard = gate.as_ref().map(|gate| gate.lock().unwrap_or_else(|e| e.into_inner()));
        closed.store(true, Ordering::Release);
    }

    // Atomic counter update only. No queue, transport or Service callback
    // may run here. A dropped or poisoned writer cannot accept new input.
    pub(crate) fn register(&self, accepted: &AtomicU64, count: u64) -> bool {
        let Some(gate) = self.0.upgrade() else { return false; };
        let Ok(_guard) = gate.lock() else { return false; };
        accepted.try_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_add(count)).is_ok()
    }

    #[cfg(test)]
    pub(crate) fn contended(&self) -> bool {
        let gate = self.0.upgrade().expect("live lane");
        let busy = matches!(gate.try_lock(), Err(std::sync::TryLockError::WouldBlock));
        busy
    }
}

/// The writer thread owns the wire. Callers only see linearised, scoped gate transitions
/// (`stop`, `stop_strategy`, `stop_with_authority`, `resume`, `set_auth_generation`) and
/// the non-blocking `submit`; none of them ever waits for a network write.
pub struct GatewayWriter {
    account: String,
    tx: Option<Arc<dispatch::Dispatch>>,
    gate: Arc<Mutex<LaneGate>>,
    auth_generation: Arc<AtomicU64>,
    sent: Arc<AtomicU64>,
    /// Actual local send starts (post-fence `WRITER_STARTED`), distinct from handoffs.
    send_started: Arc<AtomicU64>,
    writer_id: String,
    logical_session: String,
    writer_capability: String,
    risk_domain: Option<RiskDomainId>,
    authorized_strategies: Arc<Mutex<BTreeSet<String>>>,
    clock: AuthorityClockHandle,
    logger: Option<AsyncLogger>,
    log_counters: Arc<LogCounters>,
    join: Option<thread::JoinHandle<Arc<dyn VenueTransport>>>,
}

impl GatewayWriter {
    /// Spawn the bounded writer group and its dedicated background logger thread.
    ///
    /// `sink` receives every `GatewayEvent` (normally forwarded into the Service event
    /// loop). `clock` is the Service authority clock: all transport fact timestamps come
    /// from it, never from the writer thread's wall clock.
    pub fn spawn(
        config: GatewayWriterConfig,
        transport: Arc<dyn VenueTransport>,
        clock: AuthorityClockHandle,
        sink: Box<dyn Fn(GatewayEvent) + Send>,
    ) -> GatewayWriter {
        let prepared = PreparedGate::new(&config, &clock);
        Self::spawn_on(prepared, config, transport, clock, sink)
    }

    pub(crate) fn spawn_on(
        prepared: PreparedGate,
        mut config: GatewayWriterConfig,
        transport: Arc<dyn VenueTransport>,
        clock: AuthorityClockHandle,
        sink: Box<dyn Fn(GatewayEvent) + Send>,
    ) -> GatewayWriter {
        if config.writer_capability.trim().is_empty() {
            config.writer_capability = transport.capability();
        }
        if config.logical_session.trim().is_empty() {
            config.logical_session = config.writer_id.clone();
        }
        let lane = LaneIdentity {
            logical_session: config.logical_session.clone(),
            writer_capability: config.writer_capability.clone(),
        };
        let now_ns = clock.now().ticks_ns;
        let gate = prepared.0;
        // Resolve the actual transport target outside the gate.
        if matches!(config.mode, Mode::Live | Mode::LiveControlled) {
            let endpoint = transport.endpoint();
            if independent_target(config.mode, &endpoint) {
                gate.lock().expect("new writer gate").independent_endpoint = Some(endpoint);
            }
        }
        if config.initial_stopped {
            gate.lock().expect("new writer gate").insert_stop(StopRecord {
                target: StopTarget::Lane,
                logical_session: lane.logical_session.clone(),
                auth_generation: config.initial_auth_generation,
                writer_capability: lane.writer_capability.clone(),
                reason: "INITIAL_STOP".into(),
                command_id: "startup".into(),
                mono_ns: now_ns,
            });
        }
        let sender = Arc::new(dispatch::Dispatch::new(config.queue_capacity.max(1)));
        let receiver = sender.clone();
        let auth_generation = Arc::new(AtomicU64::new(config.initial_auth_generation));
        let sent = Arc::new(AtomicU64::new(0));
        let send_started = Arc::new(AtomicU64::new(0));
        let writer_id = config.writer_id.clone();
        let account = config.account.clone();
        let risk_domain = config.risk_domain.clone();
        let authorized_strategies = Arc::new(Mutex::new(config.authorized_strategies.clone()));

        let logger = AsyncLogger::spawn(config.log_writer.clone());
        let log_client = logger.client();
        let counters = logger.counters.clone();

        let thread_gate = gate.clone();
        let thread_auth = auth_generation.clone();
        let thread_sent = sent.clone();
        let thread_started = send_started.clone();
        let thread_clock = clock.clone();
        let join = thread::Builder::new()
            .name(format!("myrmeon-gateway-{writer_id}"))
            .spawn(move || {
                writer_loop(
                    config,
                    transport.clone(),
                    thread_clock,
                    sink,
                    thread_gate,
                    thread_auth,
                    thread_sent,
                    thread_started,
                    log_client,
                    receiver,
                );
                transport
            })
            .expect("gateway writer thread");

        GatewayWriter {
            account,
            tx: Some(sender),
            gate,
            auth_generation,
            sent,
            send_started,
            writer_id,
            logical_session: lane.logical_session,
            writer_capability: lane.writer_capability,
            risk_domain,
            authorized_strategies,
            clock,
            logger: Some(logger),
            log_counters: counters,
            join: Some(join),
        }
    }

    pub fn writer_id(&self) -> &str {
        &self.writer_id
    }

    #[cfg(feature = "polymarket-native")]
    pub(crate) fn redemption_write_fence(
        &self, owners: &[StrategyId], generation: u64, deadline_ns: i64,
    ) -> std::io::Result<impl FnMut(&mut dyn FnMut() -> std::io::Result<usize>) -> std::io::Result<usize> + Send + 'static> {
        let refuse = || std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        if owners.is_empty() || owners.iter().any(|owner| !self.strategy_authorized(owner.as_str())) {
            return Err(refuse());
        }
        let lane = LaneIdentity { logical_session: self.logical_session.clone(), writer_capability: self.writer_capability.clone() };
        let gate = self.gate.clone();
        let clock = self.clock.clone();
        let generation_owner = self.auth_generation.clone();
        let grants = {
            let state = gate.lock().map_err(|_| refuse())?;
            if state.lane_stopped(&lane) || state.risk.as_ref().is_some_and(|r|r.conflict||r.stale(generation,clock.now().ticks_ns)) {
                return Err(refuse());
            }
            owners.iter().map(|owner| (owner.clone(), state.grant_for(owner))).collect::<Vec<_>>()
        };
        let mut charged = false;
        Ok(move |write: &mut dyn FnMut() -> std::io::Result<usize>| {
            let mut state = gate.lock().map_err(|_| refuse())?;
            let now = clock.now().ticks_ns;
            if state.risk.as_ref().is_some_and(|r|r.conflict||r.stale(generation,now)) || now > deadline_ns || generation_owner.load(Ordering::Acquire) != generation
                || grants.iter().any(|(owner, grant)|
                    state.grant_for(owner) != *grant || state.strategy_stopped(&lane, owner)
                    || state.identity_conflicts.contains(owner)
                    || state.strategy_leases.get(owner.as_str())
                        .is_some_and(|lease| lease.expired(state.clock.contract_now_ns(), now)))
            {
                return Err(refuse());
            }
            if !charged {
                if !state.rate.try_acquire(1, now) {
                    return Err(std::io::ErrorKind::WouldBlock.into());
                }
                charged = true;
            }
            write()
        })
    }

    /// Real risk domain this writer lane serves (control-plane STOP scope).
    pub fn risk_domain(&self) -> Option<&RiskDomainId> {
        self.risk_domain.as_ref()
    }

    /// Control plane: register one trusted strategy tag as authorized for this lane. Only
    /// authorized tags can be the target of a scoped strategy STOP (fail closed).
    pub fn authorize_strategy(&self, strategy_tag: impl Into<String>) {
        let tag = strategy_tag.into();
        if tag.trim().is_empty() {
            return;
        }
        self.authorized_strategies
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(tag);
    }

    /// Whether a tag is currently authorized for this lane.
    pub fn strategy_authorized(&self, strategy_tag: &str) -> bool {
        self.authorized_strategies
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(strategy_tag)
    }

    /// Epoch-qualified logical session this writer belongs to (STOP authority scope).
    pub fn logical_session(&self) -> &str {
        &self.logical_session
    }

    /// Writer capability this writer is authorized for (venue connection epoch).
    pub fn writer_capability(&self) -> &str {
        &self.writer_capability
    }

    /// Build the authority context for a management command against this live writer.
    pub fn authority(&self, command_id: impl Into<String>) -> WriterAuthority {
        WriterAuthority {
            logical_session: self.logical_session.clone(),
            auth_generation: self.auth_generation(),
            writer_capability: self.writer_capability.clone(),
            command_id: command_id.into(),
        }
    }

    /// Enqueue an approved order. Returns `false` when the bounded queue is full or the
    /// writer thread is gone: the Service must treat that as backpressure (it then
    /// rejects new risk instead of dropping the order silently).
    pub fn submit(&self, order: ApprovedOrderRef, queued_mono_ns: i64) -> bool {
        let Some(tx) = &self.tx else { return false };
        tx.try_send(GatewayOrder {
            personal_permit: None,
            #[cfg(feature = "interval")]
            paper_terms: None,
            cancel: None,
            market: None,
            capital_lease: None,
            grant: self.lock_gate().grant_for(&order.strategy_instance),
            order,
            queued_mono_ns,
        })
        .is_ok()
    }

    /// I04: typed submit attempt used by the trusted Service disposition path.
    ///
    /// Unlike [`Self::submit`], the caller learns *why* a refusal happened:
    /// * `PendingHandoff` — the FIFO accepted the order; exactly one legal claim/write may
    ///   follow and the same identity must not be submitted again.
    /// * `NeverEnqueued(..)` — the order provably never entered the send boundary; the
    ///   Service installs a local `PROVEN_NOT_SENT` disposition in the Core and seals the
    ///   identity (`seal_order`) so no later blind retry can produce wire bytes.
    /// * `Sealed` — the identity is already locally finalized; no wire bytes are possible.
    pub fn submit_checked(
        &self,
        order: ApprovedOrderRef,
        queued_mono_ns: i64,
    ) -> SubmitAttemptOutcome {
        self.submit_for_market(order, None, queued_mono_ns)
    }

    pub(crate) fn submit_for_market(
        &self,
        order: ApprovedOrderRef,
        market: Option<MarketTicket>,
        queued_mono_ns: i64,
    ) -> SubmitAttemptOutcome {
        self.submit_with_capital_lease(order, market, queued_mono_ns, None)
    }

    pub(crate) fn placement_fence(&self, order: &ApprovedOrderRef, worker: Option<(u64, Digest)>) -> PersonalFence {
        let source = worker.map_or(PlacementSource::Ordinary, |(sid, lease)| PlacementSource::Worker(sid, lease));
        self.review_fence(order, source)
    }

    pub(crate) fn review_fence(&self, order: &ApprovedOrderRef, source: PlacementSource) -> PersonalFence {
        let mut gate = self.lock_gate();
        let review = Arc::new(PlacementReview {
            epoch: gate.placement_epoch, reviewed_reports: AtomicU64::new(0),
            capital_epoch: AtomicU64::new(gate.capital_epoch), entered_hold: AtomicBool::new(false),
            resolved_hold: AtomicBool::new(false),
            scoped_worker: matches!(source, PlacementSource::Worker(..))
                || gate.capital_risk_blocked && matches!(source, PlacementSource::Exit { worker: Some(_), .. }),
            order: order.clone(), source, first_write_retired: AtomicBool::new(false),
            revoked: AtomicBool::new(false),
        });
        gate.placement_reviews.retain(|r| r.strong_count() > 0);
        gate.placement_reviews.push(Arc::downgrade(&review));
        PersonalFence {
            worker_input: None,
            epoch: gate.placement_epoch,
            lane: self.lane(),
            grant: EnqueueGrant { personal: matches!(review.source, PlacementSource::Personal { .. }), ..gate.grant_for(&order.strategy_instance) },
            review,
        }
    }

    /// Capture the post-reservation cut before the Service checks its proof.
    /// A watch renewal is separately revalidated for this placement under
    /// the same gate used to authorize every nonblocking write.
    pub(crate) fn personal_proof_epoch(
        &self, account: &str, order: &ApprovedOrderRef, original: &PersonalFence,
    ) -> Option<u64> {
        let gate = self.lock_gate();
        let current = EnqueueGrant { personal: original.grant.personal, ..gate.grant_for(&order.strategy_instance) };
        (self.account == account && self.risk_domain.as_ref() == Some(&order.domain)
            && gate.mode == order.mode && self.lane() == original.lane
            && original.epoch == gate.placement_epoch && !original.worker_closed()
            && original.review.order == *order && !original.review.revoked.load(Ordering::Acquire)
            && !original.review.first_write_retired.load(Ordering::Acquire)
            && current == original.reviewed_grant())
            .then_some(gate.placement_epoch)
    }

    pub(crate) fn submit_reviewed_placement(
        &self, permit: crate::service::personal_gateway::Permit, market: Option<MarketTicket>,
        queued_mono_ns: i64,
    ) -> SubmitAttemptOutcome {
        let order = permit.order().clone();
        if self.is_sealed(&order.logical_order_id) {
            return SubmitAttemptOutcome::Sealed;
        }
        self.dispatch_order(GatewayOrder {
            grant: permit.fence().grant,
            capital_lease: permit.lease(),
            personal_permit: Some(Arc::new(permit)),
            #[cfg(feature = "interval")]
            paper_terms: None,
            cancel: None, market, order, queued_mono_ns,
        })
    }

    #[cfg(test)]
    pub(crate) fn submit_personal_order(
        &self, order: ApprovedOrderRef, market: Option<MarketTicket>, queued_mono_ns: i64,
    ) -> SubmitAttemptOutcome {
        if self.is_sealed(&order.logical_order_id) {
            return SubmitAttemptOutcome::Sealed;
        }
        self.enqueue(order, None, true, market, queued_mono_ns, None, #[cfg(feature = "interval")] None)
    }

    pub(crate) fn submit_with_capital_lease(
        &self,
        order: ApprovedOrderRef,
        market: Option<MarketTicket>,
        queued_mono_ns: i64,
        capital_lease: Option<Digest>,
    ) -> SubmitAttemptOutcome {
        if self.is_sealed(&order.logical_order_id) {
            return SubmitAttemptOutcome::Sealed;
        }
        self.enqueue(order, None, false, market, queued_mono_ns, capital_lease, #[cfg(feature = "interval")] None)
    }

    #[cfg(feature = "interval")]
    pub(crate) fn submit_interval_paper(&self, order: ApprovedOrderRef, market: Option<MarketTicket>,
        queued_mono_ns:i64, lease:Option<Digest>, terms:crate::interval_paper::Terms) -> SubmitAttemptOutcome {
        if self.is_sealed(&order.logical_order_id) { return SubmitAttemptOutcome::Sealed; }
        self.enqueue(order, None, false, market, queued_mono_ns, lease, Some(terms))
    }

    pub fn submit_cancel(&self, cancel: CancelIntent, queued_mono_ns: i64) -> SubmitAttemptOutcome {
        self.enqueue_cancel(cancel, queued_mono_ns, false)
    }

    pub(crate) fn submit_personal_cancel(&self, cancel: CancelIntent, queued_mono_ns: i64) -> SubmitAttemptOutcome {
        self.enqueue_cancel(cancel, queued_mono_ns, true)
    }

    fn enqueue_cancel(&self, cancel: CancelIntent, queued_mono_ns: i64, personal: bool) -> SubmitAttemptOutcome {
        if cancel.account().as_str() != self.account
            || self.risk_domain.as_ref() != Some(&cancel.target().domain)
            || self.is_sealed(&cancel.target().logical_order_id)
        {
            return SubmitAttemptOutcome::Sealed;
        }
        self.enqueue(cancel.target().clone(), Some(cancel), personal, None, queued_mono_ns, None, #[cfg(feature = "interval")] None)
    }

    fn enqueue(
        &self,
        order: ApprovedOrderRef,
        cancel: Option<CancelIntent>,
        personal: bool,
        market: Option<MarketTicket>,
        queued_mono_ns: i64,
        capital_lease: Option<Digest>,
        #[cfg(feature = "interval")] paper_terms: Option<crate::interval_paper::Terms>,
    ) -> SubmitAttemptOutcome {
        let grant = {
            let gate = self.lock_gate();
            EnqueueGrant { personal,
                ..gate.grant_for(&order.strategy_instance) }
        };
        self.dispatch_order(GatewayOrder {
            personal_permit: None,
            #[cfg(feature = "interval")]
            paper_terms,
            cancel, market, capital_lease, grant, order, queued_mono_ns,
        })
    }

    pub(crate) fn independent_fence(&self, strategy: &StrategyId) -> SpotFence {
        let gate = self.lock_gate();
        SpotFence(gate.grant_for(strategy), gate.independent_controls)
    }

    // Use the existing writer gate, including the final nonblocking write.
    // Shared evidence invalidates outstanding grants. A position dispute
    // affects only sales consuming that instrument, never an unrelated buy.
    pub(crate) fn set_history_conflict(&self, shared: bool, positions: BTreeSet<InstrumentId>) {
        self.lock_gate().set_history_conflict(shared, positions);
    }

    pub(crate) fn invalidate_independent_spot(&self) {
        self.lock_gate().invalidate_independent_spot();
    }

    // The history-based Spot permit binds the exact Journal cut. The
    // post-reservation permit binds the original order and its dependencies.
    pub(crate) fn begin_order_update(&self) -> bool {
        let mut gate = self.lock_gate();
        gate.invalidate_independent_spot();
        gate.placement_reviews.retain(|r| r.strong_count() > 0);
        !gate.placement_reviews.is_empty()
    }

    // Evaluate Core dependencies outside the first-write gate. Only the
    // publication of a negative result is serialized with a nonblocking byte.
    // A writer that wins the race precedes the new local reservation, which
    // the Service has not yet released to the Journal or Gateway.
    pub(crate) fn review_placements(&self, mut valid: impl FnMut(&ApprovedOrderRef, PlacementSource) -> bool) {
        self.publish_reviews(None, |order, source, _| valid(order, source));
    }

    // A received report already blocks writers through Delivery. Advance only
    // each fully rechecked order, under the same gate as the first positive byte.
    // A concurrent new batch still has a higher accepted count.
    pub(crate) fn publish_reviews(&self, reports: Option<u64>,
        valid: impl FnMut(&ApprovedOrderRef, PlacementSource, bool) -> bool) {
        self.publish_cut(reports, None, valid);
    }

    pub(crate) fn awaiting_attempt(&self, attempt: SendAttemptId) -> bool {
        self.lock_gate().capital_unobserved_attempts.contains(&attempt)
    }

    pub(crate) fn publish_attempt(&self, attempt: SendAttemptId,
        valid: impl FnMut(&ApprovedOrderRef, PlacementSource, bool) -> bool) {
        self.publish_cut(None, Some(attempt), valid);
    }

    fn publish_cut(&self, reports: Option<u64>, attempt: Option<SendAttemptId>,
        mut valid: impl FnMut(&ApprovedOrderRef, PlacementSource, bool) -> bool) {
        let reviews: Vec<_> = self.lock_gate().placement_reviews.iter()
            .filter_map(std::sync::Weak::upgrade)
            .filter(|review| !review.first_write_retired.load(Ordering::Acquire))
            .collect();
        let decisions: Vec<_> = reviews.into_iter().filter_map(|r| {
            let keep = valid(&r.order, r.source.clone(), r.resolved_hold.load(Ordering::Acquire));
            (!keep || reports.is_some() || attempt.is_some()).then_some((r, keep))
        }).collect();
        if decisions.is_empty() && attempt.is_none() { return; }
        let mut gate = self.lock_gate();
        // One atomic publication with the first byte. Never renew an
        // unreviewed grant or skip an intervening capital restriction.
        let previous = gate.capital_epoch;
        if let Some(id) = attempt {
            if !gate.capital_unobserved_attempts.remove(&id) { return; }
            gate.capital_epoch = previous.checked_add(1).expect("capital revision exhausted");
        }
        for (review, keep) in decisions {
            if !keep {
                review.first_write_retired.store(true, Ordering::Release);
            } else if review.epoch == gate.placement_epoch && !review.revoked.load(Ordering::Acquire)
                && !review.first_write_retired.load(Ordering::Acquire)
            {
                if let Some(through) = reports {
                    review.reviewed_reports.store(through, Ordering::Release);
                }
                if attempt.is_some() && review.capital_epoch.load(Ordering::Acquire) == previous {
                    review.capital_epoch.store(gate.capital_epoch, Ordering::Release);
                }
            }
        }
    }

    // Unbounded shared mutations and lost integrity retire every unstarted proof.
    // The independent Spot history also binds observation and journal cuts
    // that do not change the obligations of a fully reserved order.
    pub(crate) fn invalidate_placement_proofs(&self) {
        let mut gate = self.lock_gate();
        gate.invalidate_independent_spot();
        gate.placement_epoch = gate.placement_epoch.checked_add(1).expect("placement generation exhausted");
    }

    #[cfg(all(feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
    pub(crate) fn fixture_spot_endpoint(&self) -> Option<String> {
        let gate = self.lock_gate();
        if gate.mode != Mode::LiveControlled { return None; }
        gate.independent_endpoint.clone()
    }

    pub(crate) fn submit_independent_spot(&self, permit: crate::service::independent_spot::Permit) -> SubmitAttemptOutcome {
        let (order, lease, observed_ms, expires_mono_ns, closed, target) = permit.into_parts();
        let grant = {
            let mut gate = self.lock_gate();
            if gate.sealed.contains(&order.logical_order_id) {
                return SubmitAttemptOutcome::Sealed;
            }
            // No session is installed for a substituted account, lane or endpoint.
            // Queue the original identity for an explicit proven-not-sent fact.
            let current = gate.grant_for(&order.strategy_instance);
            gate.independent_session = (self.account == target.account
                && self.risk_domain.as_ref() == Some(&order.domain)
                && gate.mode == target.mode && order.mode == target.mode
                && SpotFence(current, gate.independent_controls) == target.fence
                && gate.independent_endpoint.as_ref() == Some(&target.endpoint))
                .then_some(SpotSession { order: order.logical_order_id, closed, reports: target.reports });
            EnqueueGrant {
                independent: Some(SpotStamp { epoch: gate.independent_epoch, observed_ms, expires_mono_ns }),
                ..current
            }
        };
        self.dispatch_order(GatewayOrder {
            personal_permit: None,
            #[cfg(feature = "interval")]
            paper_terms: None,
            cancel: None, market: None, capital_lease: Some(lease),
            grant, order, queued_mono_ns: self.clock.now().ticks_ns,
        })
    }

    fn dispatch_order(&self, queued: GatewayOrder) -> SubmitAttemptOutcome {
        let kind = match &self.tx {
            None => return SubmitAttemptOutcome::NeverEnqueued(SubmitRefused::WriterClosed),
            Some(tx) => tx.try_send(queued),
        };
        match kind {
            Ok(()) => SubmitAttemptOutcome::PendingHandoff,
            Err(mpsc::TrySendError::Full(_)) => {
                SubmitAttemptOutcome::NeverEnqueued(SubmitRefused::QueueFull)
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                SubmitAttemptOutcome::NeverEnqueued(SubmitRefused::WriterClosed)
            }
        }
    }

    /// Seal a logical order identity after the Core proved it locally not sent. Any later
    /// handoff attempt of the same identity is answered with `PROVEN_NOT_SENT` and never
    /// reaches the transport. Returns `true` when this call newly sealed the identity.
    pub fn seal_order(&self, order: LogicalOrderId) -> bool {
        self.lock_gate().seal(order)
    }

    #[cfg(feature="interval")]
    pub(crate) fn bind_series_sessions(&self,id:LogicalOrderId,legs:[Arc<std::sync::atomic::AtomicBool>;3]){
        self.lock_gate().series_sessions.entry(id).or_insert(legs);
    }

    /// One-way fence for the affected pair only. A replacement snapshot cannot
    /// revive a queued decision. The normal writer records the not-sent fact.
    #[cfg(feature = "interval")]
    pub(crate) fn invalidate_series_order(&self, id: LogicalOrderId) {
        self.lock_gate().invalidated_series.entry(id).or_insert(NotSentReason::IntervalBookInvalidated);
    }

    // Orders already queued have a grant. Those awaiting a Journal ACK do not.
    // Neither may be revived when the old window's uncertainty clears.
    #[cfg(feature = "interval")]
    pub(crate) fn fence_series_risk(&self, strategy: &StrategyId, waiting: impl Iterator<Item = LogicalOrderId>) {
        let mut gate = self.lock_gate();
        let epoch = gate.risk_strategy_epoch.entry(strategy.clone()).or_default();
        *epoch = epoch.saturating_add(1);
        for id in waiting {
            gate.invalidated_series.entry(id).or_insert(NotSentReason::RiskRestricted);
        }
    }

    pub fn is_sealed(&self, order: &LogicalOrderId) -> bool {
        self.lock_gate().sealed.contains(order)
    }

    /// Actual local send starts (post-fence `WRITER_STARTED`), distinct from handoffs.
    pub fn send_started_count(&self) -> u64 {
        self.send_started.load(Ordering::Relaxed)
    }

    fn lock_gate(&self) -> std::sync::MutexGuard<'_, LaneGate> {
        // Recovery of a poisoned mutex would be wrong for the writer thread, but control
        // reads must remain available: the data is still structurally valid.
        self.gate.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Preserve the Core's quarantine through normal STOP, resume and lease transitions.
    pub(crate) fn fence_identity_conflict(&self, strategy: &StrategyId) {
        self.lock_gate().identity_conflicts.insert(strategy.clone());
    }

    pub(crate) fn identity_conflicted(&self, strategy: &StrategyId) -> bool {
        self.lock_gate().identity_conflicts.contains(strategy)
    }

    // Price-only changes update the affected gate without cloning the lane.
    pub(crate) fn set_mark_fences(&self, changes:&[(Option<StrategyId>,bool,Option<i64>)]){
        if changes.is_empty(){return;}
        // One price cut must be indivisible at the write fence, even if
        // several independently authorized strategies hold the instrument.
        let mut state=self.lock_gate();
        let now=self.clock.now().ticks_ns;
        for (owner,hold,until) in changes {
            if state.risk.get_or_insert_with(Default::default).set_mark(owner.as_ref(),*hold,*until,now) {
                if let Some(id)=owner {
                    let epoch=state.risk_strategy_epoch.entry(id.clone()).or_default();
                    *epoch=epoch.saturating_add(1);
                } else {state.risk_epoch=state.risk_epoch.saturating_add(1);}
            }
        }
    }

    pub(crate) fn set_usdm_scope(&self, deadline: Option<WalletScopeDeadline>) {
        let mut gate = self.lock_gate();
        // A continuous refresh preserves queued work. A gap or contradiction
        // invalidates the old grant even if a fresh proof precedes the write.
        if deadline.is_none() || gate.usdm_scope.is_some_and(|prior| !prior.valid()) {
            gate.risk_epoch = gate.risk_epoch.saturating_add(1);
        }
        gate.usdm_scope = Some(deadline.unwrap_or_else(|| WalletScopeDeadline {
            at: std::time::Instant::now(),
            utc_ns: 0,
            #[cfg(test)]
            clock: None,
        }));
    }

    pub(crate) fn usdm_scope_epoch(&self) -> Option<u64> {
        let gate = self.lock_gate();
        gate.usdm_scope.filter(|scope| scope.valid()).map(|_| gate.risk_epoch)
    }

    pub(crate) fn set_risk_fence(&self,next:crate::account_watch::Fence){
        let mut state=self.lock_gate();
        // A changed predecessor is checked per order by Fence::order. It is
        // not itself a revocation of every independent writer's authority.
        let previous = state.risk.take();
        let initial = previous.is_none();
        let mut old = previous.unwrap_or_default();
        let now=self.clock.now().ticks_ns;
        state.revoke_reviews(|review| !review.continuous(&old, &next, now));
        old.predecessors = next.predecessors.clone();
        if initial || old != next { state.change_independent_controls(); }
        for (id,expiry) in &old.strategy_expiry{
            if now>=*expiry && next.strategy_expiry.get(id)!=Some(expiry){
                let epoch=state.risk_strategy_epoch.entry(id.clone()).or_default();
                *epoch=epoch.saturating_add(1);
            }
        }
        if old.mark_until.is_some_and(|deadline|now>=deadline) && next.mark_until!=old.mark_until ||
          old.loss!=next.loss || old.conflict!=next.conflict ||old.proof_generation!=next.proof_generation ||
          old.valid_until.is_some_and(|deadline|self.clock.now().ticks_ns>=deadline) && next.valid_until!=old.valid_until {
            state.risk_epoch=state.risk_epoch.saturating_add(1);
        }
        for id in old.strategies.symmetric_difference(&next.strategies){
            let epoch=state.risk_strategy_epoch.entry(id.clone()).or_default();
            *epoch=epoch.saturating_add(1);
        }
        state.risk=Some(next);
    }

    /// Bind an installation once. An idempotent activation cannot extend its deadline.
    pub(crate) fn bind_strategy_lease(&self, strategy: &StrategyId, approval: Digest, expires_at_ns: i64) {
        let mut gate = self.lock_gate();
        let tag = strategy.as_str();
        if gate.strategy_leases.get(tag).is_some_and(|lease| lease.approval == approval) {
            return;
        }
        let mono = self.clock.now().ticks_ns;
        let remaining = expires_at_ns.saturating_sub(self.clock.contract_now_ns()).max(0);
        gate.strategy_leases.insert(tag.to_owned(), StrategyLease {
            approval, expires_at_ns, expires_mono_ns: mono.saturating_add(remaining),
        });
        let revision = gate.strategy_grants.entry(tag.to_owned()).or_default();
        *revision = revision.checked_add(1).expect("writer grant generation exhausted");
    }

    pub(crate) fn strategy_lease_active(&self, strategy: &StrategyId) -> bool {
        let gate = self.lock_gate();
        !gate.shared_paper.as_ref().is_some_and(|scope| scope.review_invalid() && scope.strategy == *strategy)
            && gate.strategy_leases.get(strategy.as_str())
                .is_some_and(|lease| !lease.expired(self.clock.contract_now_ns(), self.clock.now().ticks_ns))
    }

    pub(crate) fn capital_lease_active(&self, strategy: &StrategyId) -> bool {
        self.lock_gate().capital_leases.get(strategy).and_then(Option::as_ref)
            .is_some_and(|lease| lease.active(self.clock.contract_now_ns(), self.clock.now().ticks_ns))
    }

    pub(crate) fn restarted_worker_active(&self, strategy: &StrategyId) -> bool {
        let gate = self.lock_gate();
        gate.restarted_workers.get(strategy).is_some_and(|(lease, closed)| !closed.load(Ordering::Acquire)
            && gate.capital_leases.get(strategy).and_then(Option::as_ref)
                .is_some_and(|current| current.grant.approval == *lease
                    && current.active(self.clock.contract_now_ns(), self.clock.now().ticks_ns)))
    }

    pub(crate) fn bind_restarted_worker(&self, strategy: &StrategyId, lease: Digest,
        generation: u64, closed: Arc<AtomicBool>) -> bool {
        let mut gate = self.lock_gate();
        if !matches!(gate.mode, Mode::LiveControlled | Mode::Live)
            || closed.load(Ordering::Acquire) || self.auth_generation() != generation
            || gate.identity_conflicts.contains(strategy)
            || !gate.capital_leases.get(strategy).and_then(Option::as_ref).is_some_and(|current|
                current.grant.approval == lease && current.active(self.clock.contract_now_ns(), self.clock.now().ticks_ns)
                && current.worker.as_ref().is_some_and(|(_, input)| Arc::ptr_eq(input, &closed)))
            || !gate.stops.iter().any(|r| r.target == StopTarget::Lane
                && r.reason == "INITIAL_STOP" && r.command_id == "startup" && r.auth_generation == generation)
            || gate.stops.iter().any(|r| r.target == StopTarget::strategy(strategy))
        { return false; }
        gate.restarted_workers.insert(strategy.clone(), (lease, closed));
        true
    }

    pub(crate) fn close_capital_lease(&self, strategy: &StrategyId) {
        let mut gate = self.lock_gate();
        gate.revoke_reviews(|review| &review.order.strategy_instance == strategy);
        gate.change_independent_controls();
        gate.restarted_workers.remove(strategy);
        gate.capital_leases.insert(strategy.clone(), None);
    }

    pub(crate) fn set_capital_risk_blocked(&self, blocked: bool) {
        self.change_capital_risk(blocked, false);
    }

    pub(crate) fn review_reported_hold(&self, blocked: bool) {
        self.change_capital_risk(blocked, true);
    }

    fn change_capital_risk(&self, blocked: bool, reported: bool) {
        let mut gate = self.lock_gate();
        if gate.capital_risk_blocked != blocked {
            gate.change_independent_controls();
            let previous = gate.capital_epoch;
            gate.capital_epoch = previous.checked_add(1).expect("capital revision exhausted");
            gate.capital_risk_blocked = blocked;
            // Delivery or a writer attempt is still outstanding. Mark only the original retained
            // reviews for full Service revalidation. No report count advances
            // here and no STOP, risk failure or superseded grant is cleared.
            if reported {
                for review in gate.placement_reviews.iter().filter_map(std::sync::Weak::upgrade) {
                    let eligible = match review.source {
                        PlacementSource::Personal { retained, .. } => retained || blocked,
                        PlacementSource::Leased(..) | PlacementSource::Exit { worker: Some(_), .. } =>
                            review.scoped_worker || blocked,
                        PlacementSource::Worker(..) => true,
                        _ => false,
                    };
                    if review.capital_epoch.load(Ordering::Acquire) == previous && review.epoch == gate.placement_epoch
                        && !review.first_write_retired.load(Ordering::Acquire)
                        && !review.revoked.load(Ordering::Acquire)
                        && (eligible || review.entered_hold.load(Ordering::Acquire))
                    {
                        if blocked { review.entered_hold.store(true, Ordering::Release); }
                        review.resolved_hold.store(!blocked, Ordering::Release);
                        review.capital_epoch.store(gate.capital_epoch, Ordering::Release);
                    }
                }
            }
        }
    }

    pub(crate) fn record_capital_attempt_observed(&self, attempt: SendAttemptId) {
        self.publish_attempt(attempt, |_, _, _| false);
    }

    #[cfg(test)]
    pub(crate) fn bind_capital_lease(&self, strategy: &StrategyId, approval: Digest, expires_at_ns: i64, scope_deadline: Option<std::time::Instant>) {
        self.bind_worker_lease(strategy, approval, expires_at_ns, scope_deadline, None);
    }

    pub(crate) fn bind_worker_lease(&self, strategy: &StrategyId, approval: Digest, expires_at_ns: i64,
        scope_deadline: Option<std::time::Instant>, worker: Option<(u64, Arc<AtomicBool>)>) {
        let mut gate = self.lock_gate();
        let mono = self.clock.now().ticks_ns;
        let contract_now = self.clock.contract_now_ns();
        if let Some(previous) = gate.capital_leases.get(strategy).and_then(Option::as_ref)
            .filter(|lease| lease.grant.approval == approval) {
            // Refreshing a deadline cannot transfer this lease to a replacement.
            let same_session = match (&previous.worker, &worker) {
                (Some((a, old)), Some((b, new))) => a == b && Arc::ptr_eq(old, new),
                (None, None) => true,
                _ => false,
            };
            if !same_session || previous.grant.expires_at_ns == expires_at_ns { return; }
        }
        gate.revoke_reviews(|review| &review.order.strategy_instance == strategy);
        gate.change_independent_controls();
        let mut remaining = expires_at_ns.saturating_sub(contract_now).max(0);
        if let Some(deadline) = scope_deadline {
            let scope_remaining = deadline.saturating_duration_since(std::time::Instant::now()).as_nanos().min(i64::MAX as u128) as i64;
            remaining = remaining.min(scope_remaining);
        }
        gate.capital_leases.insert(strategy.clone(), Some(CapitalLease {
            grant: StrategyLease { approval, expires_at_ns, expires_mono_ns: mono.saturating_add(remaining) },
            worker,
        }));
    }

    fn lane(&self) -> LaneIdentity {
        LaneIdentity {
            logical_session: self.logical_session.clone(),
            writer_capability: self.writer_capability.clone(),
        }
    }

    fn record_stop(
        &self,
        target: StopTarget,
        authority: &WriterAuthority,
        reason: &str,
    ) -> StopRecord {
        let mut gate = self.lock_gate();
        self.record_stop_locked(&mut gate, target, authority, reason)
    }

    fn record_stop_locked(
        &self,
        gate: &mut LaneGate,
        target: StopTarget,
        authority: &WriterAuthority,
        reason: &str,
    ) -> StopRecord {
        let record = StopRecord {
            target,
            logical_session: authority.logical_session.clone(),
            auth_generation: authority.auth_generation,
            writer_capability: authority.writer_capability.clone(),
            reason: reason.to_string(),
            command_id: authority.command_id.clone(),
            mono_ns: self.clock.now().ticks_ns,
        };
        gate.insert_stop(record.clone());
        record
    }

    /// Lane-wide STOP (trusted in-process path; the caller already owns the service lane).
    ///
    /// This is the only STOP entry point the legacy Service needs: it records a lane-wide
    /// stop for the current logical session/auth-generation/writer capability and returns
    /// immediately. An in-flight network write is never awaited (it keeps its
    /// `HANDED_OFF`/`POSSIBLY_SENT` outcome); every order dequeued afterwards is proved
    /// locally-not-sent.
    pub fn stop(&self) {
        let authority = self.authority("in-process-stop");
        self.record_stop(StopTarget::Lane, &authority, "MANAGEMENT_STOP");
    }

    /// Strategy-tag STOP: closes exactly one real strategy on this account/lane.
    ///
    /// Other strategies sharing the same writer keep trading. Returns the scoped record
    /// for status/evidence.
    pub fn stop_strategy(&self, strategy: &StrategyId, reason: &str) -> StopRecord {
        let authority = self.authority("in-process-stop-strategy");
        self.record_stop(StopTarget::strategy(strategy), &authority, reason)
    }

    /// Validate and apply a stop record scoped by strategy tag/lane, logical session,
    /// auth generation and writer capability. A stale/foreign command is rejected without
    /// touching the gate.
    pub fn stop_with_authority(
        &self,
        target: StopTarget,
        authority: &WriterAuthority,
        reason: &str,
    ) -> std::result::Result<StopRecord, StopRejected> {
        let mut gate = self.lock_gate();
        self.validate_authority(authority)?;
        if let StopTarget::Strategy(tag) = &target {
            if tag.trim().is_empty() {
                return Err(StopRejected::EmptyStrategyTag);
            }
        }
        Ok(self.record_stop_locked(&mut gate, target, authority, reason))
    }

    /// I06 control-plane contract: map (strategy tag, authenticated session, auth
    /// generation, target risk domain, permission) to exactly-one-strategy STOP.
    ///
    /// Validation runs before any gate mutation, so a wrong tag, a foreign/stale session or
    /// generation, a different risk domain or a missing permission cannot clear or weaken
    /// an existing revocation. On success the in-memory gate is closed first and the
    /// durable [`StrategyRevocation`] record is returned for the control plane to persist
    /// (fsync + read-back) before it emits the management ACK.
    pub fn stop_strategy_control(
        &self,
        request: &StrategyStopRequest,
    ) -> std::result::Result<StrategyStopControlOutcome, StopRejected> {
        if request.permission != ControlPermission::StopStrategy {
            return Err(StopRejected::PermissionDenied {
                expected: ControlPermission::StopStrategy.as_str().to_string(),
                observed: request.permission.as_str().to_string(),
            });
        }
        let tag = request.strategy_tag.trim();
        if tag.is_empty() {
            return Err(StopRejected::EmptyStrategyTag);
        }
        let configured_domain = self
            .risk_domain
            .as_ref()
            .ok_or(StopRejected::RiskDomainNotConfigured)?;
        if configured_domain != &request.target_risk_domain {
            return Err(StopRejected::RiskDomainMismatch {
                expected: configured_domain.as_str().to_string(),
                observed: request.target_risk_domain.as_str().to_string(),
            });
        }
        if !self.strategy_authorized(tag) {
            return Err(StopRejected::UnauthorizedStrategy {
                tag: tag.to_string(),
            });
        }
        let authority = WriterAuthority {
            logical_session: request.authenticated_session.clone(),
            auth_generation: request.auth_generation,
            writer_capability: request.writer_capability.clone(),
            command_id: request.command_id.clone(),
        };
        let mut gate = self.lock_gate();
        self.validate_authority(&authority)?;
        let record = self.record_stop_locked(
            &mut gate,
            StopTarget::strategy_tag(tag),
            &authority,
            &request.reason,
        );
        let revocation = StrategyRevocation {
            capital_stop: None,
            command_id: request.command_id.clone(),
            strategy_tag: tag.to_string(),
            risk_domain: request.target_risk_domain.clone(),
            authenticated_session: request.authenticated_session.clone(),
            auth_generation: request.auth_generation,
            writer_capability: record.writer_capability.clone(),
            writer_id: self.writer_id.clone(),
            reason: request.reason.clone(),
            mono_ns: record.mono_ns,
        };
        Ok(StrategyStopControlOutcome { record, revocation })
    }

    /// Re-install durable strategy revocations on a restarted writer.
    ///
    /// Historical revocations are facts: they are re-applied to the **current** lane
    /// identity/generation (a restart changes the venue connection epoch and generation),
    /// so a durable STOP survives restart, generation bumps and configuration updates.
    /// Records that do not belong to this lane's risk domain are skipped. Returns the
    /// number of records applied.
    pub fn install_durable_revocations(&self, revocations: &[StrategyRevocation]) -> usize {
        self.install_revocations_with_tags(revocations).0
    }

    pub fn install_revocations_with_tags(&self,revocations:&[StrategyRevocation])->(usize,BTreeSet<String>) {
        let mut tags=BTreeSet::new();
        let Some(configured_domain) = self.risk_domain.as_ref() else {
            return (0,tags);
        };
        let lane = self.lane();
        let now = self.clock.now().ticks_ns;
        let mut applied = 0;
        {
            let mut gate = self.lock_gate();
            for revocation in revocations {
                if &revocation.risk_domain != configured_domain {
                    continue;
                }
                let tag = revocation.strategy_tag.trim();
                if tag.is_empty() {
                    continue;
                }
                gate.insert_stop(StopRecord {
                    target: StopTarget::strategy_tag(tag),
                    logical_session: lane.logical_session.clone(),
                    auth_generation: self.auth_generation(),
                    writer_capability: lane.writer_capability.clone(),
                    reason: format!("DURABLE_REVOCATION:{}", revocation.reason),
                    command_id: revocation.command_id.clone(),
                    mono_ns: now,
                });
                tags.insert(tag.to_string());
                applied += 1;
            }
        }
        (applied,tags)
    }

    fn validate_authority(
        &self,
        authority: &WriterAuthority,
    ) -> std::result::Result<(), StopRejected> {
        if authority.writer_capability != self.writer_capability {
            return Err(StopRejected::WriterCapabilityMismatch {
                expected: self.writer_capability.clone(),
                observed: authority.writer_capability.clone(),
            });
        }
        if authority.logical_session != self.logical_session {
            return Err(StopRejected::SessionMismatch {
                expected: self.logical_session.clone(),
                observed: authority.logical_session.clone(),
            });
        }
        let current = self.auth_generation();
        if authority.auth_generation != current {
            return Err(StopRejected::StaleAuthGeneration {
                current,
                observed: authority.auth_generation,
            });
        }
        Ok(())
    }

    /// Re-open the whole lane: clear every stop record of this logical session/writer
    /// capability. Only the approved recovery path may call this (it must publish the new
    /// auth generation first).
    pub fn resume(&self) {
        self.lock_gate()
            .clear_stops(&self.lane(), &StopTarget::Lane);
    }

    /// Compare every fence under the writer lock. Only an independently
    /// approved shared release can retain sibling STOPs and open one tag.
    pub(crate) fn release_paper_pause(&self, strategy: &StrategyId, pause: &str,
        current: u64, next: u64, approval: Digest, shared: Option<&SharedPaperRelease>) -> bool {
        let mut gate = self.lock_gate();
        let lane = self.lane();
        let target = StopTarget::strategy(strategy);
        if gate.mode != Mode::Paper || gate.shared_paper.is_some()
            || current.checked_add(1) != Some(next) || self.auth_generation() != current
            || gate.stops.len() != 2 + shared.map_or(0, |grant| grant.sibling_stops.len())
            || !gate.stops.iter().all(|record| record.logical_session == lane.logical_session
                && record.writer_capability == lane.writer_capability && record.auth_generation == current)
            || !gate.stops.iter().any(|r| r.target == StopTarget::Lane
                && r.command_id == "startup" && r.reason == "INITIAL_STOP")
            || !gate.stops.iter().any(|r| r.target == target && r.command_id == pause
                && r.reason == "DURABLE_REVOCATION:EXPLICIT_PAPER_PAUSE")
            || !gate.strategy_leases.get(strategy.as_str()).is_some_and(|lease| lease.approval == approval
                && !lease.expired(self.clock.contract_now_ns(), self.clock.now().ticks_ns)) {
            return false;
        }
        let scope = if let Some(grant) = shared {
            if grant.first_sessions.iter().any(|closed| closed.load(Ordering::Acquire))
                || grant.sibling_stops.is_empty() || grant.sibling_stops.contains_key(strategy.as_str())
                || !grant.review.covers(strategy.as_str(), &grant.sibling_stops)
                || grant.approval == approval || grant.approval == Digest::ZERO
                || !grant.sibling_stops.iter().all(|(tag, stop)| gate.stops.iter().any(|record|
                    record.target.strategy_hex() == Some(tag) && record.command_id == *stop
                        && record.reason.starts_with("DURABLE_REVOCATION:")))
            {
                return false;
            }
            Some(SharedPaperScope {
                strategy: strategy.clone(), generation: next,
                lease: gate.strategy_leases[strategy.as_str()], gateway_approval: grant.approval,
                first_review: Some(grant.review.clone()), first_sessions: grant.first_sessions.clone(),
                review_failed: false,
            })
        } else {
            None
        };
        self.auth_generation.store(next, Ordering::Release);
        gate.clear_stops(&lane, &target);
        gate.clear_stops(&lane, &StopTarget::Lane);
        gate.shared_paper = scope;
        true
    }

    pub(crate) fn failed_paper_review(&self) -> Option<StrategyId> {
        self.lock_gate().shared_paper.as_ref().filter(|s| s.review_invalid()).map(|s| s.strategy.clone())
    }

    // A fresh snapshot can support a new decision but cannot validate an
    // older queued placement. Cancel grants do not depend on the risk epoch.
    pub(crate) fn invalidate_shared_paper_book(&self) {
        let mut gate = self.lock_gate();
        let Some(scope) = gate.shared_paper.as_ref().filter(|s| s.first_review.is_some()) else {
            return;
        };
        let strategy = scope.strategy.clone();
        let epoch = gate.risk_strategy_epoch.entry(strategy).or_default();
        *epoch = epoch.checked_add(1).expect("writer risk epoch exhausted");
    }

    pub(crate) fn shared_paper_wrote(&self, id: &StrategyId) -> bool {
        self.lock_gate().shared_paper.as_ref().is_some_and(|s|
            s.strategy == *id && !s.review_invalid() && s.first_review.is_none())
    }

    pub(crate) fn shared_paper_active(&self, strategy: &StrategyId, worker: Digest, approval: Digest) -> bool {
        let gate = self.lock_gate();
        gate.shared_paper.as_ref().is_some_and(|scope| {
            !scope.review_invalid() && scope.strategy == *strategy && scope.generation == self.auth_generation()
                && scope.lease.approval == worker && scope.gateway_approval == approval
                && !scope.lease.expired(self.clock.contract_now_ns(), self.clock.now().ticks_ns)
                && gate.strategy_leases.get(strategy.as_str()).is_some_and(|l| l.approval == worker)
                && !gate.strategy_stopped(&self.lane(), strategy)
        })
    }

    /// Re-open exactly one strategy tag, leaving a lane-wide STOP (if any) in force.
    pub fn resume_strategy(&self, strategy: &StrategyId) -> usize {
        self.lock_gate()
            .clear_stops(&self.lane(), &StopTarget::strategy(strategy))
    }

    /// A new reviewed contract can supersede only its proven predecessor stops.
    /// Compare and release under the existing writer gate so a concurrent STOP wins.
    pub(crate) fn resume_ended_contracts(&self, strategy: &StrategyId, expected: &BTreeSet<String>) -> bool {
        let lane = self.lane();
        let target = StopTarget::strategy(strategy);
        let mut gate = self.lock_gate();
        let mut found = false;
        for record in gate.lane_records(&lane).iter().filter(|r| r.target == target) {
            if !expected.contains(&record.command_id) {
                return false;
            }
            found = true;
        }
        found && gate.clear_stops(&lane, &target) > 0
    }

    /// Validate and clear records for one scoped target (see [`Self::resume`] semantics).
    pub fn resume_with_authority(
        &self,
        target: StopTarget,
        authority: &WriterAuthority,
    ) -> std::result::Result<usize, StopRejected> {
        let mut gate = self.lock_gate();
        self.validate_authority(authority)?;
        Ok(gate.clear_stops(&self.lane(), &target))
    }

    /// Lane-wide gate state (legacy status field `gateway_stopped`). A per-strategy STOP
    /// does not flip this; see [`Self::is_strategy_stopped`].
    pub fn is_stopped(&self) -> bool {
        let lane = self.lane();
        self.lock_gate().lane_stopped(&lane)
    }

    /// True when an order of `strategy` is blocked right now (lane STOP or its own stop).
    pub fn is_strategy_stopped(&self, strategy: &StrategyId) -> bool {
        let lane = self.lane();
        self.lock_gate().strategy_stopped(&lane, strategy)
    }

    /// Scoped STOP records for this lane, oldest first (status / evidence).
    pub fn stop_records(&self) -> Vec<StopRecord> {
        let lane = self.lane();
        self.lock_gate().lane_records(&lane)
    }

    /// Compact JSON snapshot of the scoped gate state for the Service status/report file.
    pub fn stop_scope_json(&self) -> Json {
        let records = self.stop_records();
        let strategies: Vec<Json> = records
            .iter()
            .filter_map(|record| match &record.target {
                StopTarget::Strategy(tag) => Some(Json::str(tag.clone())),
                StopTarget::Lane => None,
            })
            .collect();
        Json::object()
            .set("schema", Json::str("myrmeon-gateway-stop-scope/1"))
            .set(
                "lane_stopped",
                Json::Bool(records.iter().any(|r| r.target == StopTarget::Lane)),
            )
            .set("stopped_strategy_tags", Json::array(strategies))
            .set(
                "records",
                Json::array(records.iter().map(StopRecord::to_json).collect()),
            )
            .set("writer_id", Json::str(self.writer_id.clone()))
            .set(
                "logical_session",
                Json::str(self.logical_session.clone()),
            )
            .set(
                "writer_capability",
                Json::str(self.writer_capability.clone()),
            )
            .set(
                "auth_generation",
                Json::int(self.auth_generation() as i64),
            )
            .set("claimed", Json::int(self.claimed_count() as i64))
            .set("in_flight", Json::int(self.in_flight_count() as i64))
            .set("sent", Json::int(self.sent_count() as i64))
            .set(
                "send_started",
                Json::int(self.send_started_count() as i64),
            )
            .set("log_backlog", Json::int(self.log_backlog() as i64))
    }

    /// Number of logical orders claimed by this writer (one-shot set size).
    pub fn claimed_count(&self) -> usize {
        self.lock_gate().begun.len()
    }

    /// Attempts whose wire write is still in progress (never awaited by STOP).
    pub fn in_flight_count(&self) -> u64 {
        self.lock_gate().in_flight
    }

    /// Orders that reached the final admission decision (sent + locally-not-sent).
    pub fn attempted_count(&self) -> u64 {
        self.lock_gate().admitted
    }

    /// Locally-not-sent counts by reason (`STOP_CLOSED`, `DEADLINE_EXPIRED`, ...).
    pub fn not_sent_counts(&self) -> Vec<(String, u64)> {
        self.lock_gate()
            .not_sent
            .iter()
            .map(|(reason, count)| (reason.to_string(), *count))
            .collect()
    }

    /// Publish the Core's current auth generation. The writer compares it with
    /// `ApprovedOrderRef::auth_generation` at the final write boundary and proves
    /// stale-authorization orders not sent without touching the wire.
    pub fn set_auth_generation(&self, generation: u64) {
        let mut gate = self.lock_gate();
        if self.auth_generation.fetch_max(generation, Ordering::AcqRel) < generation {
            gate.restarted_workers.clear();
        }
    }

    pub fn auth_generation(&self) -> u64 {
        self.auth_generation.load(Ordering::Acquire)
    }

    /// Successful `HANDED_OFF` writes since start (Service status `gateway_sent`).
    pub fn sent_count(&self) -> u64 {
        self.sent.load(Ordering::Relaxed)
    }

    /// Records queued for the background logger but not yet written (observable backlog).
    pub fn log_backlog(&self) -> u64 {
        self.log_counters.pending()
    }

    /// Log records accepted by the order path since start (facts + latency samples).
    pub fn log_submitted(&self) -> u64 {
        self.log_counters.submitted.load(Ordering::Relaxed)
    }

    /// Log records successfully written by the logger thread.
    pub fn log_written(&self) -> u64 {
        self.log_counters.written.load(Ordering::Relaxed)
    }

    /// Log records whose file append failed (I/O error; the fact itself was still
    /// delivered to the Core and counted here, never silently lost from the Core path).
    pub fn log_failures(&self) -> u64 {
        self.log_counters.failed.load(Ordering::Relaxed)
    }

    /// Log records the non-blocking producer could not hand to its queue (queue closed).
    pub fn log_not_queued(&self) -> u64 {
        self.log_counters.not_queued.load(Ordering::Relaxed)
    }

    /// Close dispatch after a lane STOP. Joining the returned group includes
    /// every queued verdict and fact callback, including the tail after
    /// finish_write(). The Service must continue consuming while it joins.
    pub(crate) fn begin_drain(&mut self) -> Option<thread::JoinHandle<Arc<dyn VenueTransport>>> {
        if !self.is_stopped() { return None; }
        self.tx.take()?.close();
        self.join.take()
    }

    /// Close the queue, drain the writer thread, then drain and join the background logger.
    /// Idempotent.
    pub fn shutdown(&mut self) {
        if let Some(tx) = self.tx.take() { tx.close(); }
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
        if let Some(mut logger) = self.logger.take() {
            logger.shutdown();
        }
    }
}

impl Drop for GatewayWriter {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// ---------------------------------------------------------------------------------------
// Writer thread
// ---------------------------------------------------------------------------------------

#[cfg(all(test, feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
#[path = "gateway_cold_sale.rs"]
mod cold_sale;

#[path = "gateway_dispatch.rs"]
mod dispatch;

struct FactEmitter {
    writer_id: String,
    account: String,
    endpoint: String,
    sequence: u64,
    fact_log_path: Option<PathBuf>,
    latency_path: Option<PathBuf>,
    log: AsyncLogClient,
}

impl FactEmitter {
    fn new(config: &GatewayWriterConfig, log: AsyncLogClient) -> FactEmitter {
        FactEmitter {
            writer_id: config.writer_id.clone(),
            account: config.account.clone(),
            endpoint: config.endpoint.clone(),
            sequence: 0,
            fact_log_path: config.fact_log_path.clone(),
            latency_path: config.latency_path.clone(),
            log,
        }
    }

    fn emit(
        &mut self,
        order: &ApprovedOrderRef,
        cancel: Option<&CancelIntent>,
        kind: TransportKind,
        wire_digest: Digest,
        clock: MonoTime,
        sink: &(dyn Fn(GatewayEvent) + Send),
    ) {
        self.sequence += 1;
        let fact = TransportFact {
            writer_id: self.writer_id.clone(),
            writer_sequence: self.sequence,
            attempt_id: cancel.map(CancelIntent::attempt).unwrap_or_else(|| {
                SendAttemptId::derive(order.logical_order_id, order.auth_generation, 0)
            }),
            logical_order_id: order.logical_order_id,
            kind: match (cancel, kind) {
                (Some(_), TransportKind::ProvenNotSent) => TransportKind::CancelProvenNotSent,
                (Some(_), TransportKind::WriterStarted) => TransportKind::CancelWriterStarted,
                (Some(_), TransportKind::HandedOff) => TransportKind::CancelHandedOff,
                (Some(_), TransportKind::PossiblySent) => TransportKind::CancelPossiblySent,
                _ => kind,
            },
            wire_digest,
            clock,
            causal_ref: None,
        };
        // Queue the durable writer trace first (non-blocking; the dedicated logger thread
        // performs the file I/O), then hand the fact to the Service in sequence order.
        if let Some(path) = &self.fact_log_path {
            let copy = fact.clone();
            let (writer, account, endpoint) = (self.writer_id.clone(), self.account.clone(), self.endpoint.clone());
            self.log.log_line(path, move || fact_log_line(&copy, &writer, &account, &endpoint));
        }
        sink(GatewayEvent::Fact(fact));
    }

    fn latency(
        &self, order: &ApprovedOrderRef, queued: i64, dequeued: i64,
        first: i64, done: i64, kind: TransportKind, attempt_id: SendAttemptId,
    ) {
        if let Some(path) = &self.latency_path {
            let logical = order.logical_order_id;
            let client = order.client_order_id.clone();
            let writer = self.writer_id.clone();
            let prep = crate::native_http::take_preparation();
            let deadline=order.deadline_mono_ns;
            let unsent=kind==TransportKind::ProvenNotSent;
            self.log.log_line(path, move || Json::object()
                .set("allowance_ns",prep.allowance_ns.map_or(Json::Null,Json::int))
                .set("identity_save_ns",prep.identity_ns.map_or(Json::Null,Json::int))
                .set("deadline_mono_ns",Json::int(deadline))
                .set("remaining_at_dequeue_ns",Json::int(deadline.saturating_sub(dequeued)))
                .set("connection_path", if prep.path.is_empty() { Json::Null } else { Json::str(prep.path) })
                .set("connection_acquire_ns", if prep.path.is_empty() { Json::Null } else { Json::int(prep.connect_ns) })
                .set("auth_and_request_ns", if prep.path.is_empty() { Json::Null } else { Json::int(prep.signing_ns) })
                .set("http_tls_encode_ns", if prep.path.is_empty() { Json::Null } else { Json::int(prep.encode_ns) })
                .set("logical_order_id", Json::str(logical.hex()))
                .set("client_order_id", Json::str(client.as_str()))
                .set("queued_mono_ns", Json::int(queued))
                .set("dequeued_mono_ns", Json::int(dequeued))
                .set("first_write_mono_ns", if unsent {Json::Null} else {Json::int(first)})
                .set("write_done_mono_ns", if unsent {Json::Null} else {Json::int(done)})
                .set("queue_ns", Json::int(dequeued.saturating_sub(queued)))
                .set("prepare_ns", Json::int(first.saturating_sub(dequeued)))
                .set("write_ns", if unsent {Json::Null} else {Json::int(done.saturating_sub(first))})
                .set("latency_ns", Json::int(done.saturating_sub(queued)))
                .set("kind", Json::str(kind.as_str()))
                .set("attempt_id", Json::str(attempt_id.hex()))
                .set("writer_id", Json::str(writer))
                .canonical_string());
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn writer_loop(
    config: GatewayWriterConfig,
    transport: Arc<dyn VenueTransport>,
    clock: AuthorityClockHandle,
    sink: Box<dyn Fn(GatewayEvent) + Send>,
    gate: Arc<Mutex<LaneGate>>,
    auth_generation: Arc<AtomicU64>,
    sent: Arc<AtomicU64>,
    send_started: Arc<AtomicU64>,
    log: AsyncLogClient,
    receiver: Arc<dispatch::Dispatch>,
) {
    let lane = LaneIdentity {
        logical_session: config.logical_session.clone(),
        writer_capability: config.writer_capability.clone(),
    };
    let barrier = config.test_barrier.clone();
    let market_session = config
        .require_simulated_market
        .then(|| transport.capability());
    // All workers share one gate, rate budget, attempt registry and fact stream.
    // Network waits hold neither the dispatch lock nor the sequencer lock.
    let failed = std::sync::atomic::AtomicBool::new(false);
    let facts = Mutex::new(FactEmitter::new(&config, log));
    let output = Mutex::new(sink);
    let sink = |event| (output.lock().unwrap())(event);
    let worker = || {
        while let Some((queued, _active)) = receiver.next() {
            let GatewayOrder {
                personal_permit,
                #[cfg(feature = "interval")]
                paper_terms,
                cancel,
                market,
                grant,
                capital_lease,
                order,
                queued_mono_ns,
            } = queued;
            if let Some(barrier) = &barrier {
                barrier.reached(WriterBarrierPoint::ClaimBefore, &order);
            }
            let now = clock.now();
            let dequeued = now.ticks_ns;
            let _ = crate::native_http::take_preparation();
            // ---- short lane-gate critical section: decision only, no I/O of any kind ----
            let (admission, paper_review) = {
                let mut gate = match gate.lock() {
                    Ok(gate) => gate,
                    Err(_) => {
                        receiver.close();
                        sink(GatewayEvent::TransportError(
                            "gateway gate mutex poisoned".into(),
                        ));
                        break;
                    }
                };
                let current_generation = auth_generation.load(Ordering::Acquire);
                let admission = gate.decide(
                    &order,
                    cancel.as_ref().map(CancelIntent::attempt),
                    &config,
                    &lane,
                    current_generation,
                    grant,
                    capital_lease,
                    personal_permit.as_deref(),
                    now,
                );
                let review = gate.shared_paper.as_ref().and_then(|scope|
                    scope.first_review.as_ref().map(|review|
                        (review.clone(), scope.lease.approval, scope.gateway_approval)));
                (admission, review)
            };
            match admission {
                Admission::Skip => continue,
                Admission::DuplicateClaim => continue,
                Admission::NotSent { reason, clock } => {
                    facts.lock().unwrap().emit(
                        &order,
                        cancel.as_ref(),
                        TransportKind::ProvenNotSent,
                        reason.wire_digest(),
                        clock,
                        &sink,
                    );
                    continue;
                }
                Admission::Send { .. } => {
                    // Verification hook: the one-shot claim ran, but no irrevocable local send
                    // state exists yet (no WRITER_STARTED). A STOP recorded from here on is
                    // still caught by the final pre-send fence below.
                    if let Some(barrier) = &barrier {
                        barrier.reached(WriterBarrierPoint::ClaimAfterSendBefore, &order);
                    }
                    let attempt =
                        SendAttemptId::derive(order.logical_order_id, order.auth_generation, 0);
                    let mut message = protocol::approved_venue_order(&order, &attempt.hex());
                    #[cfg(feature = "interval")]
                    if let Some(terms) = paper_terms { message = terms.encode(message); }
                    if let (Some(session), None) = (&market_session, &cancel) {
                        let published = market
                            .as_ref()
                            .ok_or(NotSentReason::MarketNotWritten)
                            .and_then(|ticket| {
                                ticket.wait(session, &order.instrument, || {
                                    gate.lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .authority_blocker(
                                            &order,
                                            &lane,
                                            auth_generation.load(Ordering::Acquire),
                                            grant,
                                            capital_lease,
                                            personal_permit.as_deref().map(|proof| (proof, false)),
                                            false,
                                            &clock.now(),
                                        )
                                })?;
                                Ok(ticket.reference())
                            });
                        match published {
                            Ok(reference) => {
                                message =
                                    message.set("execution_market_ref", Json::str(reference.hex()));
                            }
                            Err(reason) => {
                                gate.lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .finish_unsent(reason);
                                facts.lock().unwrap().emit(
                                    &order,
                                    cancel.as_ref(),
                                    TransportKind::ProvenNotSent,
                                    reason.wire_digest(),
                                    clock.now(),
                                    &sink,
                                );
                                continue;
                            }
                        }
                    }
                    let mut denied = None;
                    let mut started = false;
                    let mut first_write = 0;
                    let mut inside_write = false;
                    let mut first = |try_write: &mut dyn FnMut() -> std::io::Result<usize>| {
                        if !started {
                            if let Some(barrier) = &barrier {
                                barrier.reached(WriterBarrierPoint::BeforeFirstWrite, &order);
                            }
                        }
                        #[cfg(all(test, feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
                        if !started && grant.independent.is_some() {
                            // Only the disposable recovered writer has an external
                            // witness. Keep filesystem checks outside the STOP lock.
                            let files=gate.lock().map_err(|_|std::io::Error::other("poisoned writer gate"))?
                                .recovered_sale.as_ref().map(|scope|scope.files.clone());
                            if files.is_some_and(|paths|!paths.current()) {
                                denied=Some(NotSentReason::StrategyAuthorizationExpired);
                                return Err(std::io::ErrorKind::PermissionDenied.into());
                            }
                        }
                        #[cfg(all(test, feature = "paper-fee-fixtures"))]
                        if !started && cancel.is_none() && (paper_review.is_some() || paper_capacity::paired()) {
                            paper_capacity::observe(&gate, &order, clock.now().ticks_ns);
                        }
                        // Read the shared PAPER files outside the STOP lock. A
                        // would-block retry has no first byte and must read them again.
                        let invalid_review = !started && cancel.is_none() && paper_review.as_ref()
                            .is_some_and(|(review, worker, gateway)| !review.current(*worker, *gateway));
                        let mut state = gate
                            .lock()
                            .map_err(|_| std::io::Error::other("poisoned writer gate"))?;
                        if invalid_review {
                            if let Some(scope) = state.shared_paper.as_mut() {
                                scope.review_failed = true;
                            }
                            denied = Some(NotSentReason::StrategyAuthorizationExpired);
                            return Err(std::io::ErrorKind::PermissionDenied.into());
                        }
                        let now = clock.now();
                        if failed.load(Ordering::Acquire) {
                            denied = Some(NotSentReason::StopClosed);
                            return Err(std::io::ErrorKind::PermissionDenied.into());
                        }
                        let result = if let Some(reason) = state.authority_blocker(
                            &order, &lane, auth_generation.load(Ordering::Acquire), grant,
                            capital_lease, personal_permit.as_deref().map(|proof| (proof, started)),
                            cancel.is_some(), &now,
                        ) {
                            denied = Some(reason);
                            Err(std::io::ErrorKind::PermissionDenied.into())
                        } else if !started && personal_permit.as_deref().is_some_and(|proof|
                            !state.capital_unobserved_attempts.is_empty()
                                || !proof.current(&order, Some(state.placement_epoch))) {
                            // No byte has been attempted. Native transports can wait
                            // on the same ciphertext and deadline, without replaying
                            // an order, claiming it twice or holding the lane gate.
                            if !state.capital_unobserved_attempts.is_empty()
                                || personal_permit.as_deref().is_some_and(|p| p.pending(&order, state.placement_epoch)) {
                                // A transport that cannot retry the same buffer
                                // must report the actual zero-prefix reason.
                                denied = Some(NotSentReason::RiskRestricted);
                                drop(state);
                                std::thread::sleep(std::time::Duration::from_millis(1));
                                return Err(std::io::ErrorKind::WouldBlock.into());
                            }
                            denied = Some(NotSentReason::RiskRestricted);
                            Err(std::io::ErrorKind::PermissionDenied.into())
                        } else {
                            // Only a nonblocking syscall may run under the gate.
                            denied = None;
                            inside_write = true;
                            #[cfg(all(test, feature = "paper-fee-fixtures"))]
                            let written = if !started && cancel.is_none() && paper_review.is_some()
                                && PAPER_ZERO_FIRST.swap(false, Ordering::AcqRel) {
                                Ok(0)
                            } else { try_write() };
                            #[cfg(not(all(test, feature = "paper-fee-fixtures")))]
                            let written = try_write();
                            inside_write = false;
                            written.and_then(|n| if n == 0 {
                                Err(std::io::ErrorKind::WriteZero.into())
                            } else { Ok(n) })
                        };
                        if !started && result.is_ok() {
                            // WriterStarted can reach the Service later. Stop advancing
                            // this review now, while the first-write gate is still held.
                            if let Some(proof) = &personal_permit {
                                proof.fence().review.first_write_retired.store(true, Ordering::Release);
                            }
                        }
                        if !started && cancel.is_none() && result.is_ok() && paper_review.is_some() {
                            if let Some(scope) = state.shared_paper.as_mut() {
                                scope.first_review = None;
                            }
                        }
                        // A writer on a different instrument may enter as soon as
                        // this guard drops. Fence known partial failures first,
                        // even when the adapter has yet to return to the gateway.
                        if started && (order.mode.uses_native_venue() || grant.personal || !state.capital_leases.is_empty())
                            && result.as_ref().is_err_and(|e| !matches!(e.kind(),
                                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted))
                        {
                            state.capital_unobserved_attempts.insert(cancel.as_ref().map_or(attempt, CancelIntent::attempt));
                        }
                        drop(state);
                        let n = result?;
                        if started { return Ok(n); }
                        started = true;
                        first_write = now.ticks_ns;
                        if cancel.is_none() {
                            send_started.fetch_add(1, Ordering::Relaxed);
                        }
                        facts.lock().unwrap().emit(
                            &order,
                            cancel.as_ref(),
                            TransportKind::WriterStarted,
                            Digest::of(b"writer-start"),
                            now,
                            &sink,
                        );
                        if let Some(barrier) = &barrier {
                            barrier.reached(WriterBarrierPoint::Sending, &order);
                        }
                        Ok(n)
                    };
                    let _ = crate::native_http::take_preparation();
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match &cancel {
                        Some(intent) => transport.cancel_outcome(intent, &mut first),
                        None => transport.send_order(&message, &mut first).map(|()| CancelOutcome::HandedOff),
                    }));
                    let panicked = result.is_err();
                    let write_result = result.unwrap_or_else(|_| {
                        failed.store(true, Ordering::Release);
                        receiver.close();
                        Err(std::io::Error::other("native writer panic"))
                    });
                    let write_done = clock.now();
                    // Unwinding from inside the syscall callback loses the prefix length.
                    // Fence the attempt in OMS without counting a confirmed first byte.
                    let unknown_prefix = panicked && inside_write && !started;
                    if unknown_prefix {
                        started = true;
                        facts.lock().unwrap().emit(
                            &order, cancel.as_ref(), TransportKind::WriterStarted,
                            Digest::of(b"writer-start-prefix-unknown"), write_done.clone(), &sink,
                        );
                    }
                    {
                        let mut state = gate.lock().unwrap_or_else(|e| e.into_inner());
                        if started && write_result.is_err()
                            && (order.mode.uses_native_venue() || grant.personal || !state.capital_leases.is_empty()) {
                            state.capital_unobserved_attempts.insert(cancel.as_ref().map_or(attempt, CancelIntent::attempt));
                        }
                        match (started, denied) {
                            (false, Some(reason)) => state.finish_unsent(reason),
                            _ => state.finish_write(),
                        }
                    }
                    if panicked { sink(GatewayEvent::TransportError("native writer panic".into())); }
                    if !started {
                        let digest = denied
                            .map(|reason| reason.wire_digest())
                            .unwrap_or_else(|| zero_prefix_digest(write_result.as_ref().err(), cancel.is_some()));
                        if cancel.is_none() {
                            facts.lock().unwrap().latency(&order,queued_mono_ns,dequeued,write_done.ticks_ns,write_done.ticks_ns,TransportKind::ProvenNotSent,attempt);
                        }
                        facts.lock().unwrap().emit(
                            &order,
                            cancel.as_ref(),
                            TransportKind::ProvenNotSent,
                            digest,
                            write_done,
                            &sink,
                        );
                        continue;
                    }
                    let kind = if matches!(write_result, Ok(CancelOutcome::Refused)) {
                        TransportKind::CancelRefused
                    } else if write_result.is_ok() {
                        if cancel.is_none() {
                            sent.fetch_add(1, Ordering::Relaxed);
                        }
                        TransportKind::HandedOff
                    } else {
                        TransportKind::PossiblySent
                    };
                    if cancel.is_none() && !unknown_prefix {
                        facts.lock().unwrap().latency(&order, queued_mono_ns, dequeued, first_write, write_done.ticks_ns, kind, attempt);
                    }
                    let outcome_digest = cancel
                        .as_ref()
                        .map(|intent| intent.attempt().0)
                        .unwrap_or_else(|| Digest::of(message.canonical_string().as_bytes()));
                    facts.lock().unwrap().emit(
                        &order,
                        cancel.as_ref(),
                        kind,
                        outcome_digest,
                        write_done,
                        &sink,
                    );
                    if let Some(barrier) = &barrier {
                        barrier.reached(WriterBarrierPoint::HandoffAfter, &order);
                    }
                    // Publish refusal first. A failed read or a lost observation
                    // leaves the attempt blocked. Never execute another DELETE.
                    // No gate, fact logger or Core lock is held over this read.
                    if kind == TransportKind::CancelRefused {
                        if let Some(intent) = cancel.as_ref() {
                            if let Some(id) = intent.native_order_id() {
                                let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(||
                                    transport.refused_cancel_open(intent)));
                                match read {
                                    Ok(Some(cumulative)) => sink(GatewayEvent::RefusedCancelOpen(RefusedCancelOpen {
                                        domain: order.domain.clone(),
                                        order: order.logical_order_id,
                                        attempt: intent.attempt(),
                                        native_id: id.to_owned(),
                                        cumulative,
                                    })),
                                    Ok(None) => {}
                                    Err(_) => {
                                        failed.store(true, Ordering::Release);
                                        receiver.close();
                                        sink(GatewayEvent::TransportError("cancel observation panic".into()));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    };
    thread::scope(|scope| {
        for _ in 1..config.send_workers.clamp(1, 16) {
            scope.spawn(worker);
        }
        worker();
    });
    // When the Service drops the sender we exit after draining the queue; any order we
    // never dequeued was never claimed and never written.
}

#[cfg(test)]
#[path = "service/capital_gateway_tests.rs"]
mod capital_gateway_tests;

// ---------------------------------------------------------------------------------------
// Service helper constructors
// ---------------------------------------------------------------------------------------

/// Helper for building a writer with the Service's conventional file layout.
pub fn service_paths(status_file: &Path) -> (PathBuf, PathBuf) {
    (
        status_file.with_extension("facts.log"),
        status_file.with_extension("latency.jsonl"),
    )
}

/// Convenience constructor: a `GatewayWriterConfig` for a Service lane.
pub fn service_writer_config(
    writer_id: impl Into<String>,
    mode: Mode,
    account: impl Into<String>,
    endpoint: impl Into<String>,
    rate_capacity: u64,
    rate_refill_per_second: u64,
    auth_generation: u64,
    stopped: bool,
    status_file: &Path,
) -> GatewayWriterConfig {
    let (fact_log_path, latency_path) = service_paths(status_file);
    let mut config = GatewayWriterConfig::new(writer_id, mode, account, endpoint);
    config.rate_capacity = rate_capacity;
    config.rate_refill_per_second = rate_refill_per_second;
    config.initial_auth_generation = auth_generation;
    config.initial_stopped = stopped;
    config.fact_log_path = Some(fact_log_path);
    config.latency_path = Some(latency_path);
    config
}

/// Validate that a config can be used to build a writer.
pub fn validate_config(config: &GatewayWriterConfig) -> Result<()> {
    if config.writer_id.trim().is_empty() {
        return Err(EconError::InvalidInput("gateway writer_id is empty".into()));
    }
    if config.queue_capacity == 0 {
        return Err(EconError::InvalidInput(
            "gateway queue_capacity must be positive".into(),
        ));
    }
    if config.rate_refill_per_second == 0 && config.rate_capacity > 0 {
        return Err(EconError::InvalidInput(
            "gateway token bucket would never refill".into(),
        ));
    }
    Ok(())
}
