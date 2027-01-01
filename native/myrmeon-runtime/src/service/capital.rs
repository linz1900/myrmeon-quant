//! Service-owned capital management projection. All economic state and command
//! receipts are replayed by Core from the same verified Journal as orders and fills.
use super::*;
use crate::credentials::capital_access::Capability;
use lifecycle::{OfflineWorker, RecoveryPhase};
use myrmeon_core::capital::{
    CapitalAction, CapitalCommand, CapitalContract, CapitalContractKind, CapitalReceipt,
    CapitalSubmission,
};
use myrmeon_core::multidomain::StrategyDomainAuthorization;
use myrmeon_core::strategy::{
    ExecutionAuthorization, Expr, Operand, Program, RuleAction, StrategyManifest,
};
use std::process::Child;

#[path="capital/personal_market.rs"] pub(super) mod personal_market;
#[path="capital/paper.rs"] pub(super) mod paper;
#[path="capital/extension.rs"] pub(super) mod extension;

#[cfg(all(test, feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
#[path = "capital/cold_sale.rs"]
pub(super) mod cold_sale;

#[path="capital/restart.rs"] pub(super) mod restart;

pub(super) struct Owner {
    restarts: BTreeMap<StrategyId, restart::Prior>,
    #[cfg(all(test, feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
    cold_sale: Option<cold_sale::Consent>,
    pub(super) pending_independent: Option<super::independent_spot::Pending>,
    pub(super) history: super::independent_spot::Acquisition,
    market_probe: Option<personal_market::Probe>,
    addr: String,
    #[cfg(feature="polymarket-native")]
    ticket_transport: Option<Arc<crate::polymarket::transport::Transport>>,
    binance: Option<Arc<crate::binance::BinanceTransport>>,
    symbol_readers: BTreeMap<String, Arc<std::sync::atomic::AtomicBool>>,
    waiting_ticket: std::collections::BTreeMap<StrategyId, (Digest, bool)>,
    // At most one unsent proof per book. Never put an expired request back
    // on the dispatch queue, even after a clock correction.
    expired_ticket: std::collections::BTreeMap<StrategyId, Digest>,
    tx: mpsc::Sender<Event>,
    venue_funding_verified: bool,
    usdm_scope: Option<WalletScopeDeadline>,
    credential_binding: Option<Digest>,
    // A preview occupies the verifier but has no authority to block an
    // existing grant. Mutating requests retain the original send fences.
    verifying: bool,
    previewing: bool,
    pending_session: Option<u64>,
    pending_activation: Option<PendingActivation>,
    deferred_revoke: Option<Verified>,
    preflights: BTreeMap<Digest, ContractPreflight>,
    usdm_transport: Option<Arc<crate::binance::BinanceTransport>>,
    usdm_funding_in_flight: bool,
    next_usdm_funding_poll: Instant,
    risk_blocked: bool,
    pub(super) isolated: VecDeque<order_isolation::Pending>,
    workers: BTreeMap<StrategyId, Worker>,
    offline: BTreeMap<StrategyId, OfflineWorker>,
    pending_sends: BTreeMap<StrategyId, PendingSend>,
}

struct PendingActivation {
    strategy: StrategyId,
    released: bool,
    // Only the exact event installed as a book-local handoff may keep
    // unrelated placement reviews through its Journal acknowledgment.
    handoff: Option<Digest>,
}

struct ContractPreflight {
    financial_revision: u64,
    expiry: u64,
    deadline: Instant,
    desk: Option<DeskPreflight>,
    paper_review: Option<Digest>,
}

struct DeskPreflight {
    command_id: String,
    nonce: Digest,
}

struct Worker {
    callback_root: Option<PathBuf>,
    lease: Digest,
    send_lease: Digest,
    authorization: ExecutionAuthorization,
    ticket: String,
    child: Option<Child>,
    ready: Option<u64>,
    ready_input: Option<Arc<std::sync::atomic::AtomicBool>>,
    single: bool,
    paper_qty: Option<Qty>,
    receipt: Option<DecisionReceipt>,
    restart_release: bool,
    resume_allowed: bool,
    ordered: bool,
    ordered_ready: bool,
    recovery: Option<OrderedRecovery>,
    error: Option<&'static str>,
}

impl Worker {
    fn attach_input(&mut self, sid: u64, closed: Arc<std::sync::atomic::AtomicBool>) {
        // A reconnect can present the same management ticket. Never let it
        // inherit a previous session's queued writes, even on a plain PAPER lane.
        self.send_lease = Digest::of_json(&Json::array(vec![
            Json::str(self.send_lease.hex()), Json::str(sid.to_string()),
        ]));
        self.ready = Some(sid);
        self.ready_input = Some(closed);
    }
}

struct OrderedRecovery {
    phase: RecoveryPhase,
    started: Instant,
}

struct PendingSend {
    fence: Option<gateway::PersonalFence>,
    order: myrmeon_core::event::ApprovedOrderRef,
    ticket: Option<MarketTicket>,
    lease: Digest,
    sequence: u64,
}

pub(super) use crate::gateway::WalletScopeDeadline;

#[derive(Clone, Copy)]
pub(super) struct WalletScopeTiming {
    pub(super) refresh: Duration,
    pub(super) retry: Duration,
    pub(super) validity: Duration,
}

impl WalletScopeTiming {
    pub(super) fn for_lane(config: &ServiceConfig) -> Self {
        #[cfg(feature = "capital-controlled-fixtures")]
        if config.mode == Mode::LiveControlled && config.capital_fixture.is_some()
            && std::env::var_os("MYRMEON_CAPITAL_FIXTURE_WALLET_TTL").is_some() {
            return Self { refresh: Duration::from_millis(900), retry: Duration::from_millis(250), validity: Duration::from_secs(3) };
        }
        let _ = config;
        Self { refresh: Duration::from_secs(300), retry: Duration::from_secs(5), validity: Duration::from_secs(360) }
    }

    pub(super) fn deadline(self) -> WalletScopeDeadline {
        WalletScopeDeadline {
            #[cfg(test)]
            clock: None,
            at: Instant::now() + self.validity,
            utc_ns: jsonutil::now_ns().saturating_add(self.validity.as_nanos() as i64),
        }
    }
}

pub(super) struct Verified {
    session: u64,
    principal: String,
    request: CapitalCommand,
    preflight: bool,
    review: Option<Digest>,
    binding: Result<Digest>,
    paper: Option<paper::Approval>,
    capability: Option<Capability>,
}

impl Owner {
    fn verification_busy(&self) -> bool {
        self.verifying || self.previewing
    }

    fn start_verification(&mut self, preflight: bool) {
        self.previewing = preflight;
        self.verifying = !preflight;
    }

    pub(super) fn new(
        addr: String,
        tx: mpsc::Sender<Event>,
        venue_funding_verified: bool,
        usdm_scope: Option<WalletScopeDeadline>,
        credential_binding: Option<Digest>,
        usdm_transport: Option<Arc<crate::binance::BinanceTransport>>,
    ) -> Self {
        Self {
            addr,
            #[cfg(feature="polymarket-native")]
            ticket_transport: None,
            market_probe: None,
            binance:None, symbol_readers:Default::default(), waiting_ticket: Default::default(), expired_ticket: Default::default(),
            tx,
            venue_funding_verified,
            usdm_scope,
            credential_binding,
            verifying: false,
            previewing: false,
            pending_session: None,
            pending_activation: None,
            deferred_revoke: None,
            pending_independent: None,
            history: Default::default(),
            #[cfg(all(test, feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
            cold_sale: None,
            risk_blocked: false,
            isolated: Default::default(),
            preflights: BTreeMap::new(),
            usdm_transport,
            usdm_funding_in_flight: false,
            next_usdm_funding_poll: Instant::now(),
            restarts: BTreeMap::new(),
            workers: BTreeMap::new(),
            offline: BTreeMap::new(),
            pending_sends: BTreeMap::new(),
        }
    }
}

pub(super) fn owner_credential_binding(config: &ServiceConfig) -> Option<Digest> {
    if config.mode == Mode::Paper {
        return config.paper_service_digest;
    }
    #[cfg(feature = "capital-controlled-fixtures")]
    if config.mode == Mode::LiveControlled && config.capital_fixture.is_some() {
        return config.capital_fixture.as_ref().map(|(digest, _)| *digest);
    }
    crate::credentials::capital_credential_binding(config).ok()
}

impl Drop for Owner {
    fn drop(&mut self) {
        for cancel in self.symbol_readers.values(){cancel.store(true,std::sync::atomic::Ordering::Release);}
        for child in self
            .workers
            .values_mut()
            .filter_map(|worker| worker.child.take())
        {
            reap(child);
        }
    }
}

fn reap(mut child: Child) {
    thread::spawn(move || {
        let _ = child.kill();
        let _ = child.wait();
    });
}

fn invalid(reason: &'static str) -> EconError {
    EconError::InvalidInput(reason.into())
}

fn now_ms() -> u64 {
    (jsonutil::now_ns().max(0) / 1_000_000) as u64
}

pub(super) fn contract_now_ms(rt: &Runtime) -> u64 {
    (rt.authority.contract_now_ns().max(0) / 1_000_000) as u64
}

fn result(status: &str) -> Json {
    protocol::message("CAPITAL_RESULT").set("status", Json::str(status))
}

fn send_error(rt: &Runtime, sid: u64, error: EconError) {
    let _ = send_to_id(
        &rt.sessions,
        sid,
        &result("BLOCKED").set("reason", Json::str(error.to_string())),
    );
}

fn sends_open(rt: &Runtime) -> bool {
    rt.economic_restore_complete
        && !rt.stopped
        && !rt.core().is_stopped()
        && !rt.gateway_disconnected
        && !rt.backpressure
        && !rt.historical_read_pending
        && matches!(rt.send_control, "AUTHORIZED" | "SCOPED_RESTART_AUTHORIZED")
}

fn wallet_scope_valid(owner: &Owner) -> bool {
    owner.venue_funding_verified && owner.usdm_scope.is_none_or(WalletScopeDeadline::valid)
}

fn close_usd_m_wallet_scope(rt: &mut Runtime, reason: &'static str) {
    if let Some(owner) = rt.capital_owner.as_mut() {
        if !owner.venue_funding_verified {
            return;
        }
        rt.gateway.set_usdm_scope(None);
        owner.venue_funding_verified = false;
        owner.usdm_scope = None;
    }
    for contract in rt.core().capital().contracts() {
        rt.gateway.close_capital_lease(&contract.strategy);
    }
    write_fault(rt, rt.faults.observe("GATEWAY", "CAPITAL_USDM_WALLET_BINDING", "BLOCKED", reason));
}

pub(super) fn usd_m_wallet_scope_checked(
    rt: &mut Runtime,
    deadline: WalletScopeDeadline,
    evidence: std::result::Result<(), crate::binance::CapitalWalletEvidenceError>,
) {
    use crate::binance::CapitalWalletEvidenceError::{Contradiction, Unavailable};
    match evidence {
        Err(Contradiction(reason)) => close_usd_m_wallet_scope(rt, reason),
        Err(Unavailable { reason, .. }) => {
            let retained = rt.capital_owner.as_ref().is_some_and(wallet_scope_valid);
            rt.diagnostics.append(rt.config.status_file.with_extension("management.log"),
                &Json::object().set("type", Json::str("CAPITAL_USDM_WALLET_REFRESH_UNAVAILABLE"))
                    .set("reason", Json::str(reason)).set("prior_scope_still_valid", Json::Bool(retained)));
        }
        Ok(()) if deadline.valid() => {
            let Some(owner) = rt.capital_owner.as_mut() else { return; };
            let reopening = !wallet_scope_valid(owner);
            if reopening {
                let mut nonce = [0_u8; 32];
                if getrandom::fill(&mut nonce).is_err() {
                    close_usd_m_wallet_scope(rt, "CAPITAL_WORKER_ENTROPY_UNAVAILABLE");
                    return;
                }
                for worker in owner.workers.values_mut() {
                    worker.send_lease = Digest::of_json(&Json::array(vec![
                        Json::str(worker.send_lease.hex()), Json::str(myrmeon_core::sha256::hex(&nonce)),
                    ]));
                }
            }
            rt.gateway.set_usdm_scope(Some(deadline));
            owner.usdm_scope = Some(deadline);
            owner.venue_funding_verified = true;
            let books: Vec<_> = owner.workers.keys().cloned().collect();
            for book in books {
                open_lease(rt, &book);
            }
            rt.diagnostics.append(rt.config.status_file.with_extension("management.log"),
                &Json::object().set("type", Json::str("CAPITAL_USDM_WALLET_QUALIFIED"))
                    .set("valid_until_ns", Json::int(deadline.utc_ns))
                    .set("reopened", Json::Bool(reopening)));
        }
        Ok(()) => {}
    }
    write_status(rt);
}

fn expire_usd_m_wallet_scope(rt: &mut Runtime) {
    if rt.capital_owner.as_ref().is_some_and(|owner| owner.usdm_scope.is_some_and(|scope| !scope.valid())) {
        close_usd_m_wallet_scope(rt, "CAPITAL_USDM_MODE_PROOF_EXPIRED");
        write_status(rt);
    }
}

fn management_ready(rt: &Runtime) -> bool {
    sends_open(rt)
        || (rt.economic_restore_complete
            && rt.send_control == "AWAITING_SEND_GRANT"
            && !rt.core().is_stopped()
            && !rt.gateway_disconnected
            && !rt.backpressure
            && !rt.historical_read_pending)
}

fn verified_binding(
    config: &ServiceConfig,
    request: &CapitalCommand,
    raw: &Json,
    desk: bool,
) -> Result<Digest> {
    // Desk grants, revocations and exits require the operator's exact review.
    // The alternate witness files belong to old controlled pool tests.
    if desk && request.is_operator_command() {
        return crate::credentials::verify_capital_operator(
            config, raw.str_field("action")?, &request.command_id, raw,
        );
    }
    #[cfg(feature = "capital-controlled-fixtures")]
    if config.mode == Mode::LiveControlled && config.capital_fixture.is_some() {
        let (digest, witness_dir) = config
            .capital_fixture
            .as_ref()
            .ok_or_else(|| invalid("CAPITAL_CONTROLLED_AUTHORITY_REQUIRED"))?;
        if request.is_operator_command() {
            if crate::credentials::verify_capital_operator(
                config,
                raw.str_field("action")?,
                &request.command_id,
                raw,
            )
            .is_ok()
            {
                return Ok(*digest);
            }
            let file = witness_dir.join(format!(
                "{}.json",
                Digest::of(request.command_id.as_bytes()).hex()
            ));
            let witness = jsonutil::load(&file)?;
            if witness
                != Json::object()
                    .set("lane_digest", Json::str(digest.hex()))
                    .set("request", raw.clone())
            {
                return Err(invalid("CAPITAL_CONTROLLED_AUTHORITY_REQUIRED"));
            }
        }
        return Ok(*digest);
    }
    if request.is_operator_command() {
        return crate::credentials::verify_capital_operator(
            config,
            raw.str_field("action")?,
            &request.command_id,
            raw,
        );
    }
    crate::credentials::capital_credential_binding(config)
}

pub(super) fn dispatch(rt: &mut Runtime, sid: u64, message: &Json) -> bool {
    let capability = rt
        .sessions
        .get(&sid)
        .and_then(|session| session.capital_capability.clone());
    let operator = message
        .get("control_token")
        .and_then(Json::as_str)
        .is_some_and(|token| {
            myrmeon_core::sha256::constant_time_eq(
                token.as_bytes(),
                rt.config.control_token.as_bytes(),
            )
        });
    let principal = capability.as_ref().map_or_else(
        || message.str_field("principal").unwrap_or(""),
        |cap| cap.principal.as_str(),
    );
    let authenticated = if capability.is_some() {
        message.get("principal").is_none() && message.get("control_token").is_none()
    } else {
        operator
    };
    if !authenticated
        || principal.is_empty()
        || principal.len() > 128
        || message.str_field("scope") != Ok(rt.config.scope.as_str())
        || message.str_field("mode") != Ok(rt.config.mode.as_str())
    {
        send_error(rt, sid, invalid("CAPITAL_CONTROL_AUTHORITY_REQUIRED"));
        return true;
    }
    let Some(raw) = message.get("request") else {
        send_error(rt, sid, invalid("CAPITAL_COMMAND_REQUIRED"));
        return true;
    };
    let action = raw.str_field("action");
    if action.as_ref().is_ok_and(|s|s.starts_with("RISK_")){
        if rt.config.has_manual_book()
            && (!operator || capability.is_some() || !matches!(principal, "local-operator" | "private-operator"))
        {
            send_error(rt, sid, invalid("PERSONAL_OWNER_REQUIRED"));
            return true;
        }
        let reply=super::protection::loss::command(rt,principal,capability.as_ref(),raw)
            .unwrap_or_else(|err|result("BLOCKED").set("code",Json::str("RISK_CONTROL_REFUSED")).set("reason",Json::str(err.to_string())));
        return send_to_id(&rt.sessions,sid,&reply);
    }
    if capability.as_ref().is_some_and(|cap|!cap.use_contracts&&!cap.manage){
        send_error(rt,sid,invalid("RISK_ONLY_CAPABILITY"));return true;
    }
    if rt.config.personal_books() && (principal != "private-operator" || !operator || capability.is_some()) {
        send_error(rt, sid, invalid("PERSONAL_OWNER_REQUIRED"));
        return true;
    }
    if rt.config.paper_service_digest.is_some() && (capability.is_some() || !operator
        || rt.config.strategy_management.as_ref().is_none_or(|m| m.str_field("principal") != Ok(principal)))
    {
        send_error(rt, sid, invalid("PAPER_CAPITAL_PRINCIPAL_REQUIRED"));
        return true;
    }
    if rt.capital_owner.is_none() {
        send_error(rt, sid, invalid("CAPITAL_MANAGEMENT_UNAVAILABLE"));
        return true;
    }
    if action == Ok("STATUS") {
        let reply = query(rt, principal, raw, capability.as_ref());
        return send_to_id(&rt.sessions, sid, &reply);
    }
    if action == Ok("EXTEND_GRANT") {
        if !operator || capability.is_some() || principal != "private-operator" {
            send_error(rt, sid, invalid("PERSONAL_OWNER_REQUIRED"));
        } else if let Err(error) = extension::dispatch(rt, sid, raw) {
            send_error(rt, sid, error);
        }
        return true;
    }
    let preflight = action == Ok("PREFLIGHT");
    if preflight && rt.config.mode == Mode::Paper && raw.as_object().is_none_or(|o| o.len() != 2) {
        send_error(rt, sid, invalid("PAPER_CAPITAL_PREFLIGHT_INVALID"));
        return true;
    }
    let confirm_principal = action == Ok("CONFIRM_PRINCIPAL");
    let confirm_contract = action == Ok("CONFIRM_CONTRACT");
    let confirm = confirm_principal || confirm_contract;
    let review = if confirm {
        let Some(digest) = raw.str_field("review_sha256").and_then(Digest::parse_hex).ok()
            .filter(|_| raw.as_object().is_some_and(|fields| fields.len() == 3))
        else {
            send_error(rt, sid, invalid(if confirm_contract {
                "DESK_CONTRACT_REVIEW_REQUIRED"
            } else { "DESK_PRINCIPAL_REVIEW_REQUIRED" }));
            return true;
        };
        Some(digest)
    } else {
        None
    };
    let Some(raw) = (if preflight || confirm {
        raw.get("command")
    } else {
        Some(raw)
    }) else {
        send_error(rt, sid, invalid("CAPITAL_COMMAND_REQUIRED"));
        return true;
    };
    let request = match CapitalCommand::from_json(raw) {
        Ok(request)
            if !preflight || matches!(&request.action, CapitalAction::ActivateContract { .. }) =>
        {
            request
        }
        Ok(_) => {
            send_error(rt, sid, invalid("CAPITAL_PREFLIGHT_CONTRACT_REQUIRED"));
            return true;
        }
        Err(error) => {
            send_error(rt, sid, error);
            return true;
        }
    };
    // Verify the source before launching asynchronous work, including any
    // contract-specific registration. Recheck it when the owner applies it.
    let desk = match desk_operation(rt, &request) {
        Ok(desk) => desk,
        Err(error) => {
            send_error(rt, sid, error);
            return true;
        }
    };
    let desk_contract = desk && matches!(request.action, CapitalAction::ActivateContract { .. });
    if confirm_contract != (desk_contract && !preflight)
        || desk_contract && (request.to_json() != *raw
            || preflight && message.get("request").and_then(Json::as_object).is_none_or(|o| o.len() != 2))
    {
        send_error(rt, sid, invalid("DESK_CONTRACT_REVIEW_REQUIRED"));
        return true;
    }
    if confirm_principal != (desk && !desk_contract && !request.is_operator_command())
        || confirm_principal && request.to_json() != *raw {
        send_error(rt, sid, invalid("DESK_PRINCIPAL_REVIEW_REQUIRED"));
        return true;
    }
    if capability
        .as_ref()
        .is_some_and(|cap| !capability_allows(rt, cap, &request))
    {
        send_error(rt, sid, invalid("CAPITAL_CAPABILITY_SCOPE_DENIED"));
        return true;
    }
    let owner = rt.capital_owner.as_mut().expect("checked owner");
    // A staged symbol belongs to exactly one activation until journal acknowledgement.
    if owner.verification_busy() || (owner.pending_activation.is_some()
        && matches!(&request.action, CapitalAction::ActivateContract { .. })) {
        send_error(rt, sid, invalid("CAPITAL_VERIFICATION_BUSY"));
        return true;
    }
    if !preflight && matches!(&request.action, CapitalAction::Revoke(_)) {
        // Do not let an already queued exception cross the review window.
        rt.gateway.invalidate_placement_proofs();
    }
    owner.start_verification(preflight);
    let tx = owner.tx.clone();
    let config = rt.config.clone();
    let binance=owner.binance.clone();
    let principal = principal.to_owned();
    let raw = raw.clone();
    thread::spawn(move || {
        let mut approval = None;
        let binding = if config.mode == Mode::Paper && !request.is_operator_command() {
            paper::verify(&config, &principal, &request, &raw).map(|(binding, checked)| {
                approval = Some(checked);
                binding
            })
        } else {
            verified_binding(&config, &request, &raw, desk)
        }.and_then(|binding| {
            if let CapitalAction::ActivateContract { contract, .. } = &request.action {
                check_definition(&config, contract)?;
                if let Some(row)=contract.definition.get("personal_symbol_v1") {
                    let id=InstrumentId::new(contract.definition.str_field("instrument")?)?;
                    binance.as_ref().ok_or_else(||invalid("BINANCE_OWNER_REQUIRED"))?.stage_symbol(&config,&id,row.str_field("base")?)?;
                }
            }
            Ok(binding)
        });
        let _ = tx.send(Event::CapitalVerified(Verified {
            session: sid,
            principal,
            request,
            preflight,
            review,
            binding,
            paper: approval,
            capability,
        }));
    });
    true
}

pub(super) fn add_binance_route(c:&mut ServiceConfig,id:&InstrumentId,row:&Json)->Result<()> {
    if !c.personal_books() || c.binance.is_none() || c.spot_instruments.contains_key(id.as_str()) {
        return Err(invalid("INVALID_BINANCE_OWNER"));
    }
    let source=ticket_source(c,id.as_str())?;
    let members=if c.product==Product::Perpetual { BTreeSet::from([row.str_field("owner")?.to_owned()]) }else{BTreeSet::new()};
    c.spot_instruments.insert(id.as_str().to_owned(),(row.str_field("base")?.to_owned(),members));
    c.market_sources.push(source);
    Ok(())
}

pub(super) fn restore_symbols(rt:&mut Runtime,venue:Arc<crate::binance::BinanceTransport>)->Result<()> {
    rt.capital_owner.as_mut().ok_or_else(||invalid("NO_BOOK_OWNER"))?.binance=Some(venue);
    let rows=rt.core().personal_markets().clone();
    for (id,row) in rows {
        add_binance_route(&mut rt.config,&id,&row)?;
        rt.authorized_sources.push(ticket_source(&rt.config,id.as_str())?);
    }
    Ok(())
}

fn subscribe_symbol(rt:&mut Runtime,c:&CapitalContract)->Result<()> {
    subscribe_symbol_book(rt, c.definition.str_field("instrument")?, c.config_digest)
}

fn subscribe_symbol_book(rt:&mut Runtime,symbol:&str,key:Digest)->Result<()> {
    use crate::polymarket::feed::{PairInput,PairLink};
    use crate::reader::{ReaderConfig,run_config};
    use std::sync::atomic::{AtomicBool,Ordering};
    if rt.config.mode!=Mode::Live { return Ok(()); }
    let config=&rt.config;
    let owner=rt.capital_owner.as_mut().ok_or_else(||invalid("NO_BOOK_OWNER"))?;
    if !owner.addr.parse::<std::net::SocketAddr>().is_ok_and(|addr|addr.ip().is_loopback()) {
        return Err(invalid("LOCAL_READER_REQUIRED"));
    }
    let source=ticket_source(config,symbol)?;
    let spot=config.product==Product::Spot;
    let dir=config.status_file.with_extension("readers").join(key.hex());
    let mut settings=ReaderConfig::from_settings(source.to_json()
        .set("service_addr",Json::str(&owner.addr)).set("token",Json::str(&config.token))
        .set("boot_file",Json::str(config.boot_file.to_string_lossy()))
        .set("timeline",Json::str(&config.timeline))
        .set("raw_dir",Json::str(dir.to_string_lossy()))
        .set("ready_file",Json::str(dir.join("ready.json").to_string_lossy()))
        .set("wire_protocol",Json::str(if spot{"binance-spot"}else{"binance-usdm-perp"}))
        .set("wire_public_ws",Json::str("OFFICIAL"))
        .set("wire_rest_base",Json::str(if spot{"https://api.binance.com"}else{"https://fapi.binance.com"}))
        .set("snapshot_depth",Json::int(if spot{5000}else{1000}))
        .set("interval_ms",Json::int(100)).set("publish_depth",Json::int(2)))?;
    let cancel=Arc::new(AtomicBool::new(false));
    let stop=cancel.clone();
    thread::Builder::new().name("binance-book".into()).spawn(move||{
        let mut delay=250;
        let mut attempts = crate::reader::ManagedAttempts::new(settings.max_reconnects);
        while !cancel.load(Ordering::Acquire) && attempts.begin() {
            settings.source_generation=jsonutil::now_ns().max(1) as u64;
            let started=Instant::now();
            let link=PairInput{link:PairLink::Single,cancel:cancel.clone(),end_ns:i64::MAX,
                generation:0,refresh:Default::default()};
            let _=run_config(settings.clone(),Some(link));
            if !attempts.available() || cancel.load(Ordering::Acquire) { break; }
            if started.elapsed()>Duration::from_secs(10){delay=250;}
            thread::sleep(Duration::from_millis(delay));
            delay=(delay*2).min(5000);
        }
    }).map_err(|_|invalid("BINANCE_READER_START_FAILED"))?;
    if let Some(previous)=owner.symbol_readers.insert(symbol.to_owned(),stop) {
        previous.store(true,Ordering::Release);
    }
    Ok(())
}

fn publish_symbol(rt:&mut Runtime,c:&CapitalContract)->Result<()> {
    let Some(row)=c.definition.get("personal_symbol_v1") else{return Ok(())};
    let id=InstrumentId::new(c.definition.str_field("instrument")?)?;
    if !rt.config.spot_instruments.contains_key(id.as_str()) {
        super::protection::registered_pair(rt);
        rt.capital_owner.as_ref().and_then(|o|o.binance.as_ref()).ok_or_else(||invalid("NO_BINANCE_OWNER"))?.publish_symbol(&id)?;
        add_binance_route(&mut rt.config,&id,row)?;
        super::protection::loss::published(rt, &id)?;
        rt.authorized_sources.push(ticket_source(&rt.config,id.as_str())?);
    }
    Ok(())
}

fn ticket_source(config: &ServiceConfig, symbol: &str) -> Result<MarketSource> {
    let mut source = config.market_sources.iter().find(|s|
        s.product == config.product && s.instrument == config.instrument
        && (if config.binance.is_some(){s.venue.starts_with("binance")}else{s.venue=="polymarket" && s.authorized_scope=="data:public:polymarket"})
        && s.channels.contains(&ChannelKind::BookDelta))
        .ok_or_else(|| invalid("PERSONAL_PUBLIC_BOOK_UNAVAILABLE"))?.clone();
    source.instrument = symbol.to_owned();
    Ok(source)
}

#[cfg(feature="polymarket-native")]
fn expose_ticket_market(rt: &mut Runtime, id: &InstrumentId) -> Result<()> {
    let source = ticket_source(&rt.config, id.as_str())?;
    if rt.config.spot_instruments.contains_key(id.as_str()) || rt.config.instrument == id.as_str() {
        return Err(invalid("DUPLICATE_TICKET_ROUTE"));
    }
    rt.config.spot_instruments.insert(id.as_str().to_owned(), (id.as_str().to_owned(), BTreeSet::new()));
    rt.config.market_sources.push(source.clone());
    rt.authorized_sources.push(source);
    Ok(())
}

#[cfg(feature="polymarket-native")]
pub(super) fn restore_ticket_markets(rt: &mut Runtime, transport: Arc<crate::polymarket::transport::Transport>) -> Result<()> {
    rt.capital_owner.as_mut().ok_or_else(|| invalid("MISSING_TICKET_OWNER"))?.ticket_transport = Some(transport);
    let ids: Vec<_> = rt.core().personal_markets().keys().cloned().collect();
    for id in ids { expose_ticket_market(rt, &id)?; }
    Ok(())
}

#[cfg(feature="polymarket-native")]
fn subscribe_claim_book(rt: &mut Runtime, id: &InstrumentId, row: &Json, key: Digest) -> Result<()> {
    use crate::polymarket::feed::{PairInput, PairLink};
    use crate::reader::{ReaderConfig, run_config};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    let owner = rt.capital_owner.as_mut().ok_or_else(||invalid("MISSING_TICKET_OWNER"))?;
    if !owner.addr.parse::<std::net::SocketAddr>().is_ok_and(|addr| addr.ip().is_loopback()) {
        return Err(invalid("TICKET_READER_REQUIRES_LOCAL_SERVICE"));
    }
    let c = &rt.config;
    let dir = c.status_file.with_extension("readers").join(key.hex());
    let mut settings = ReaderConfig::from_settings(Json::object()
        .set("service_addr", Json::str(&owner.addr))
        .set("token", Json::str(&c.token))
        .set("boot_file", Json::str(c.boot_file.to_string_lossy()))
        .set("raw_dir", Json::str(dir.to_string_lossy()))
        .set("ready_file", Json::str(dir.join("ready.json").to_string_lossy()))
        .set("timeline", Json::str(&c.timeline))
        .set("venue", Json::str("polymarket"))
        .set("instrument", Json::str(id.as_str()))
        .set("polymarket_market", row.get("market").ok_or_else(||invalid("MISSING_TICKET_MARKET"))?.clone())
        .set("wire_protocol", Json::str("polymarket"))
        .set("wire_public_ws", Json::str("OFFICIAL"))
        .set("authorized_scope", Json::str("data:public:polymarket"))
        .set("interval_ms", Json::int(0))
        .set("publish_depth", Json::int(1)))?;
    let stop = Arc::new(AtomicBool::new(false));
    let cancel = stop.clone();
    let initial = rt.restore.epoch;
    thread::Builder::new().name("personal-book".into()).spawn(move || {
        let mut delay = 250;
        let mut generation = initial;
        let mut attempts = crate::reader::ManagedAttempts::new(settings.max_reconnects);
        while !cancel.load(Ordering::Acquire) && attempts.begin() {
            generation = generation.saturating_add(1).max(jsonutil::now_ns().max(1) as u64);
            settings.source_generation = generation;
            let input = PairInput { link: PairLink::Single, cancel: cancel.clone(), end_ns: i64::MAX,
                generation: 0, refresh: Arc::new(AtomicU64::new(0)) };
            let began = Instant::now();
            let result = run_config(settings.clone(), Some(input));
            if cancel.load(Ordering::Acquire) { break; }
            let _ = jsonutil::save(&dir.join("retry.json"), &Json::object()
                .set("reader_failed", Json::Bool(result.is_err()))
                .set("retry_exhausted", Json::Bool(!attempts.available())).set("time_ns", Json::int(jsonutil::now_ns())));
            if !attempts.available() { break; }
            if began.elapsed() > Duration::from_secs(10) { delay = 250; }
            thread::sleep(Duration::from_millis(delay));
            delay = (delay * 2).min(5000);
        }
    }).map_err(|_|invalid("TICKET_READER_START_FAILED"))?;
    owner.symbol_readers.insert(id.as_str().to_owned(), stop);
    Ok(())
}

fn has_venue_funding_proof(config: &ServiceConfig) -> bool {
    if config.mode == Mode::Paper {
        return config.paper_service_digest.is_some() && paper::eligible(config);
    }
    match config.product {
        Product::Spot => {
            config.binance.is_some()
                && matches!(
                    config.spot_fees,
                    myrmeon_core::event::SpotFeePolicy::Quote
                        | myrmeon_core::event::SpotFeePolicy::Base
                )
        }
        Product::PredictionClaim => {
            config.polymarket.is_some()
                && config.quote == "pUSD"
                && config.spot_fees == myrmeon_core::event::SpotFeePolicy::Quote
        }
        Product::Perpetual => config.binance.is_some(),
    }
}

fn check_definition(config: &ServiceConfig, contract: &CapitalContract) -> Result<()> {
    if !has_venue_funding_proof(config) {
        return Err(invalid("CAPITAL_FEE_AND_FUNDING_SCOPE_UNVERIFIED"));
    }
    if config
        .allocations
        .iter()
        .any(|(id, _, _)| id == contract.strategy.as_str())
        || config
            .single_contract
            .as_ref()
            .is_some_and(|single| single.strategy == contract.strategy)
    {
        return Err(invalid("CAPITAL_LEGACY_BOOK_AUTHORITY_CONFLICT"));
    }
    let doc = contract
        .definition
        .as_object()
        .ok_or_else(|| invalid("CAPITAL_DEFINITION_REQUIRED"))?;
    let exit=doc.get("manual_exit");
    if let Some(policy)=exit {
        if !config.personal_books() || contract.execution_id.is_some()
            || !config.execution_risk.as_ref().is_some_and(|r| r.bool_field("account_watch")==Ok(true))
            || super::operator::limits(policy).is_err() {
            return Err(invalid("INVALID_PRIVATE_EXIT_POLICY"));
        }
    }
    let symbol=doc.get("personal_symbol_v1");
    if let Some(row)=symbol {
        let primary = config.original_book_owner()?;
        if config.binance.is_none()
            || !super::protection::watching(config)? || row.str_field("primary_owner")?!=primary
            || row.str_field("owner")?!=contract.strategy.as_str() || row.str_field("quote")?!=config.quote
            || row.int_field("fee_upper_bps")?!=config.fee_bps.0
            || contract.definition.str_field("instrument")?!=format!("{}{}",row.str_field("base")?,config.quote) {
            return Err(invalid("INVALID_BINANCE_SYMBOL_TERMS"));
        }
    }
    let desk = doc.contains_key("desk_limits_v2");
    // The owner checks the exact funding grant before staging this
    // definition. Core checks the amounts again on preflight, commit and replay.
    if desk && !config.principal_desk_owner() {
        return Err(invalid("INVALID_DESK_CONTRACT_LIMITS"));
    }
    let takeover = doc.contains_key("position_transfer");
    if takeover && !desk
        || doc.len() != 3 + usize::from(desk) + usize::from(symbol.is_some()) + usize::from(exit.is_some()) + usize::from(takeover)
            + usize::from(contract.resume_if_running()) + usize::from(contract.shared_quote())
            + usize::from(contract.account_task().is_some()) + usize::from(contract.adds_strategy())
        || !["instrument", "manifest", "program"]
            .iter()
            .all(|key| doc.contains_key(*key))
        || Digest::of_json(&contract.definition) != contract.config_digest
    {
        return Err(invalid("CAPITAL_WORKER_DEFINITION_MISMATCH"));
    }
    let instrument = contract.definition.str_field("instrument")?;
    if symbol.is_none() && instrument != config.instrument && !config.spot_instruments.contains_key(instrument) {
        return Err(invalid("CAPITAL_EXECUTION_ROUTE_UNAUTHORIZED"));
    }
    let manifest_doc = &doc["manifest"];
    let program_doc = &doc["program"];
    let manifest = StrategyManifest::from_json(manifest_doc)?;
    manifest.check_service_eligibility()?;
    let program = Program::from_json(program_doc)?;
    if manifest.strategy_id != contract.strategy
        || manifest.digest() != contract.manifest_digest
        || !manifest
            .mode_compat
            .iter()
            .any(|mode| mode == config.mode.as_str())
        || Digest::of_json(program_doc) != contract.program_digest
        || manifest
            .order_deadline_ns
            .is_none_or(|window| window > config.order_deadline_ns)
    {
        return Err(invalid("CAPITAL_WORKER_ARTIFACT_MISMATCH"));
    }
    let ordered = crate::worker::paper_recovery_policy(&manifest) == "CANDLE_CPU_ASYNC_ADOPTION";
    if ordered != manifest.requires_managed_ordered_candle() || ordered && !cfg!(feature = "candle") {
        return Err(invalid("CAPITAL_CANDLE_ORDERED_DEPLOYMENT_REQUIRED"));
    }
    let new_source;
    let sources = if symbol.is_some() {
        new_source = [ticket_source(config, instrument)?];
        if manifest.source_bindings.len() != 1 {
            return Err(invalid("TICKET_REQUIRES_ONE_BOOK"));
        }
        &new_source[..]
    } else {
        &config.market_sources[..]
    };
    if manifest.source_bindings.iter().any(|binding| authorize_binding_in(sources, binding).is_err())
    {
        return Err(invalid("CAPITAL_READER_SOURCE_UNAUTHORIZED"));
    }
    let validation = myrmeon_core::manifest_validation::validate(
        &Json::object()
            .set("manifest", manifest_doc.clone())
            .set("program", program_doc.clone())
            .set(
                "execution_scope",
                Json::object()
                    .set("venue", Json::str(&config.venue_name))
                    .set("product", Json::str(config.product.as_str()))
                    .set("instrument", Json::str(instrument)),
            ),
    );
    if validation.bool_field("ok") != Ok(true) {
        return Err(invalid("CAPITAL_NATIVE_MANIFEST_VALIDATION_FAILED"));
    }
    if config.mode == Mode::Paper {
        if program.requires_external_strategy() || manifest.requires_managed_ordered_candle()
            || manifest.native_program_digest.is_some()
            || !manifest.authorized_capabilities.iter().any(|c| c == "SPOT_IOC")
            || manifest.authorized_capabilities.iter().any(|c| !matches!(c.as_str(), "READ_MARKET" | "SPOT_IOC"))
        {
            return Err(invalid("PAPER_CAPITAL_SPOT_IOC_REQUIRED"));
        }
        if contract.kind == CapitalContractKind::SingleExecution {
            paper_single_target(program_doc, contract.program_digest)?;
        }
        return Ok(());
    }
    if contract.kind == CapitalContractKind::SingleExecution {
        let [rule] = program.rules.as_slice() else {
            return Err(invalid("CAPITAL_SINGLE_FIXED_INTENT_REQUIRED"));
        };
        let RuleAction::PlaceNative {
            dynamic: None,
            price,
            quantity,
            total_pusd,
            native_order,
            ..
        } = &rule.action
        else {
            return Err(invalid("CAPITAL_SINGLE_FIXED_INTENT_REQUIRED"));
        };
        if rule.when != Expr::Always
            || native_order.exchange_order_count() != 1
            || !price
                .iter()
                .chain(quantity)
                .chain(total_pusd)
                .all(|operand| matches!(operand, Operand::Const(_)))
        {
            return Err(invalid("CAPITAL_SINGLE_FIXED_INTENT_REQUIRED"));
        }
    }
    Ok(())
}

fn delegated_instrument(rt: &Runtime, cap: &Capability, instrument: &InstrumentId) -> bool {
    cap.permits_instrument(instrument.as_str())
        && rt.core().capital().confirmed_grant()
            .is_some_and(|grant| grant.instruments.contains(instrument))
}

pub(super) fn scoped_allocation(rt: &Runtime, cap: &Capability, id: &str) -> bool {
    cap.permits_allocation(id)
        && rt.core().capital().allocation(id).is_some_and(|book| {
            book.task_id == cap.task_id
                && book
                    .bound_instrument
                    .as_ref()
                    .is_none_or(|instrument| delegated_instrument(rt, cap, instrument))
        })
}

fn capability_allows(rt: &Runtime, cap: &Capability, request: &CapitalCommand) -> bool {
    if request.grant_ref() != &cap.grant
        || !rt
            .core()
            .capital()
            .confirmed_grant()
            .is_some_and(|grant| cap.covers(grant))
    {
        return false;
    }
    match &request.action {
        CapitalAction::Allocate {
            task_id,
            allocation,
            ..
        } => {
            cap.manage
                && *task_id == cap.task_id
                && cap.permits_allocation(&allocation.allocation_id)
                && allocation.pending_symbol.is_none()
        }
        CapitalAction::Split {
            source_allocation_id,
            allocations,
            ..
        } => {
            cap.manage
                && scoped_allocation(rt, cap, source_allocation_id)
                && allocations
                    .iter()
                    .all(|book| cap.permits_allocation(&book.allocation_id))
        }
        CapitalAction::AddPrincipal { allocation_id, .. } => {
            cap.manage && scoped_allocation(rt, cap, allocation_id)
        }
        CapitalAction::TransferPosition {
            task_id,
            allocation_id,
            strategy_id,
            instrument,
            sources,
            ..
        } => {
            cap.manage
                && *task_id == cap.task_id
                && cap.permits_allocation(allocation_id)
                && delegated_instrument(rt, cap, instrument)
                && rt
                    .core()
                    .capital()
                    .allocation(allocation_id)
                    .is_none_or(|book| book.strategy == *strategy_id)
                && sources.iter().all(|source| {
                    source.source_strategy.as_str() == "desk-tickets"
                        || rt
                            .core()
                            .capital()
                            .allocation_for_strategy(&source.source_strategy)
                            .is_some_and(|book| scoped_allocation(rt, cap, &book.allocation_id))
                })
        }
        CapitalAction::ActivateContract { contract, .. } => {
            cap.use_contracts
                && scoped_allocation(rt, cap, &contract.allocation_id)
                && contract
                    .definition
                    .str_field("instrument")
                    .is_ok_and(|name| InstrumentId::new(name)
                        .is_ok_and(|id| delegated_instrument(rt, cap, &id)))
        }
        CapitalAction::Authorize(_) | CapitalAction::Revoke(_)
        | CapitalAction::ReturnPrincipal { .. } | CapitalAction::ExitPrincipal { .. }
        | CapitalAction::ExitPosition { .. } => false,
    }
}

// A ticket parked before dispatch has no OMS order or strategy decision yet.
// Match both identity and immutable terms so a newer generation cannot inherit it.
pub(super) fn ticket_wait(rt: &Runtime, owner: &StrategyId, id: &str) -> Option<&'static str> {
    let tickets = rt.capital_owner.as_ref()?;
    let contract = rt.core().capital().contract(owner)?;
    if contract.contract_id != id { return None; }
    if tickets.expired_ticket.get(owner) == Some(&contract.config_digest) {
        return Some("EXPIRED_BEFORE_DISPATCH");
    }
    let (digest, _) = tickets.waiting_ticket.get(owner)?;
    if contract.config_digest != *digest { return None; }
    if rt.stopped || rt.core().is_stopped() || rt.stopped_strategies.contains(owner)
        || rt.gateway.is_stopped() || rt.core().capital().active_contract(owner, contract_now_ms(rt)).is_none()
    { return Some("SEND_GATE_CLOSED"); }
    Some(rt.protection.wait_reason(rt))
}

// Explicit cancellations cannot cross an unresolved owner transition.
// Read the authenticated in-memory binding without opening credentials.
pub(super) fn manual_cancel_owner_ready(rt: &Runtime, binding: Digest) -> bool {
    rt.capital_owner.as_ref().is_some_and(|owner| {
        owner.credential_binding == Some(binding)
            && !owner.verifying && owner.pending_session.is_none()
            && owner.pending_activation.is_none() && owner.deferred_revoke.is_none()
    })
}

pub(super) fn live_desk_binding(rt: &Runtime) -> Option<Digest> {
    if !rt.config.live_desk_owner() {
        return None;
    }
    let binding = rt.capital_owner.as_ref()?.credential_binding?;
    if rt.core().capital().grant().is_some_and(|grant|
        !rt.config.accepts_principal_grant(grant) || grant.credential_binding != binding)
    {
        return None;
    }
    Some(binding)
}

// Only expose the active writer's uninterrupted run of accepted empty decisions.
// This is metadata for a desktop review, never part of the cash projection or a grant.
fn with_idle_span(rt: &Runtime, reply: Json) -> Json {
    let revision = rt.core().financial_revision();
    if let Some((from, end)) = rt.idle_revisions {
        if from < end && end == revision {
            return reply.set("idle_from_revision", Json::int(from as i64));
        }
    }
    reply
}

pub(super) fn query(rt: &Runtime, principal: &str, request: &Json, capability: Option<&Capability>) -> Json {
    let capital = rt.core().capital();
    let owner_reply = |status| {
        let mut reply = result(status);
        if principal == "private-operator" && capability.is_none()
            && (live_desk_binding(rt).is_some()
                || rt.config.mode == Mode::LiveControlled && rt.config.principal_desk_owner())
        {
            if let Some(id) = request.get("inventory_instrument").and_then(Json::as_str)
                .and_then(|s| InstrumentId::new(s).ok())
            {
                if let Some(asset) = rt.core().instrument_base(&id) {
                    let desk = StrategyId::new("desk-tickets").expect("fixed desk id");
                    let mut free = Json::object();
                    for owner in std::iter::once(&desk).chain(capital.allocations().map(|b| &b.strategy)) {
                        let quantity = rt.core().ledger().strategy(owner)
                            .map_or(Cash::ZERO, |book| book.assets.balance(asset).free);
                        free = free.set(owner.as_str(), Json::str(quantity.to_canonical()));
                    }
                    reply = reply.set("inventory", Json::object()
                        .set("asset", Json::str(asset.as_str()))
                        .set("instrument", Json::str(id.as_str()))
                        .set("financial_revision", Json::int(rt.core().financial_revision() as i64))
                        .set("free_by_strategy", free));
                }
            }
        }
        if principal == "private-operator" && capability.is_none() {
            // The controlled client must compare the active writer's proof,
            // not substitute a digest computed from an input file.
            if let Some(config) = rt.config.controlled_desk_digest() {
                if let Some(binding) = rt.capital_owner.as_ref().and_then(|o| o.credential_binding)
                    .filter(|b| capital.grant().is_none_or(|g| g.credential_binding == *b))
                {
                    reply = reply.set("controlled_desk_binding", Json::str(binding.hex()))
                        .set("controlled_service_sha256", Json::str(config.hex()));
                    if status == "UNBOUND" {
                        if let Ok(balance) = desk_source_balance(rt, true, true) {
                            reply = reply.set("source_balance", balance);
                        }
                    }
                }
            }
            if let Some(binding) = live_desk_binding(rt) {
                let mut reply = reply.set("desk_binding", Json::str(binding.hex()));
                if rt.config.product == Product::PredictionClaim {
                    if let Some(id) = request.get("claim_instrument").and_then(Json::as_str)
                        .and_then(|s| InstrumentId::new(s).ok())
                        .filter(|id| rt.config.spot_instruments.contains_key(id.as_str()))
                    {
                        if let Some(row) = rt.core().personal_markets().get(&id) {
                            reply = reply.set("registered_claim", row.clone());
                        }
                    }
                }
                if status == "UNBOUND" {
                    if let Ok(balance) = desk_source_balance(rt, true, true) {
                        return reply.set("source_balance", balance);
                    }
                }
                return reply;
            }
        }
        reply
    };
    match rt.core().capital().grant() {
        Some(grant)
            if grant.principal == principal
                && capability
                    .is_none_or(|cap| capital.confirmed_grant().is_some()
                        && cap.covers(grant) && (cap.use_contracts || cap.manage))
                && request
                    .get("grant_id")
                    .is_none_or(|id| id.as_str() == Some(grant.grant_id.as_str()))
                && (request.get("desktop_commands").is_some()
                    || request.get("grant_generation").is_none_or(|generation| {
                        generation.as_i64() == Some(grant.generation as i64)
                    })) => {}
        Some(_) => return result("BLOCKED").set("reason", Json::str("CAPITAL_PRINCIPAL_MISMATCH")),
        None => return owner_reply("UNBOUND"),
    }
    // The private review may check a proposed ID against the owner's
    // existing receipts, including pending entries. This read reserves
    // nothing. A racing posting is still checked by the single writer.
    let available_id = if let Some(raw) = request.get("review_command_id") {
        let grant = capital.grant().expect("checked grant");
        let Some(id) = raw.as_str() else { return result("BLOCKED"); };
        if capability.is_some() || request.get("grant_id").is_none()
            || request.get("grant_generation").is_none() || request.get("desktop_commands").is_some()
            || request.get("execution_id").is_some()
            || rt.capital_owner.as_ref().and_then(|o| o.credential_binding) != Some(grant.credential_binding)
            || id.is_empty() || id.len() > 128 || id.trim() != id || id.chars().any(char::is_control)
        {
            return result("BLOCKED");
        }
        if capital.receipt(id).is_some() {
            return result("BLOCKED").set("reason", Json::str("CAPITAL_COMMAND_ID_ALREADY_USED"));
        }
        Some(id)
    } else { None };
    // Only the authenticated owner may inspect command metadata.
    // Keep this read independent of command dispatch and Worker lifecycle.
    if let Some(rows) = request.get("desktop_commands") {
        let grant = capital.grant().expect("checked grant");
        let Some(commands) = rows.as_array().filter(|v| v.len() <= 3) else {
            return result("BLOCKED");
        };
        if capability.is_some() || principal != "private-operator"
            || rt.capital_owner.as_ref().and_then(|o| o.credential_binding) != Some(grant.credential_binding)
            || request.get("grant_id").is_none()
        {
            return result("BLOCKED");
        }
        let Ok(generation) = request.uint_field::<u64>("grant_generation") else {
            return result("BLOCKED");
        };
        // Only personal services enforce this same private operator on every
        // generation. A general pool can change principal during renewal.
        let historical = generation < grant.generation;
        if generation == 0 || generation > grant.generation
            || (historical && (!rt.config.personal_books() || commands.is_empty()))
        {
            return result("BLOCKED");
        }
        let mut receipts = Vec::new();
        for row in commands {
            if row.str_field("action") == Ok("EXTEND_GRANT") {
                let Ok(command) = myrmeon_core::capital::GrantExtension::from_json(row) else {
                    return result("BLOCKED");
                };
                if !extension::bound(rt) || command.grant.grant_id != grant.grant_id
                    || command.grant.generation != generation
                {
                    return result("BLOCKED");
                }
                match rt.core().grant_extension_receipt(&command) {
                    Ok(Some(submission)) => receipts.push(submission_json(&submission)),
                    Ok(None) => {}
                    Err(_) => return result("BLOCKED").set("reason", Json::str("COMMAND_MISMATCH")),
                }
                continue;
            }
            let mut raw = row.clone();
            if raw.str_field("action") == Ok("AUTHORIZE") {
                if raw.get("credential_binding").is_some_and(|v| v.as_str() != Some(&grant.credential_binding.hex()))
                    || raw.get("principal").is_some_and(|v| v.as_str() != Some(principal))
                {
                    return result("BLOCKED");
                }
                raw = raw.set("credential_binding", Json::str(grant.credential_binding.hex()))
                    .set("principal", Json::str(principal));
            }
            let Ok(command) = CapitalCommand::from_json(&raw) else { return result("BLOCKED"); };
            if command.grant_ref().grant_id != grant.grant_id || command.grant_ref().generation != generation {
                return result("BLOCKED");
            }
            match rt.core().capital_command_receipt(&command) {
                Ok(Some(submission)) => receipts.push(submission_json(&submission)),
                Ok(None) => {}
                Err(_) => return result("BLOCKED").set("reason", Json::str("COMMAND_MISMATCH")),
            }
        }
        if historical {
            return owner_reply("OK").set("receipts", Json::array(receipts))
                .set("current_contracts", Json::array(Vec::new())).set("workers", Json::array(Vec::new()));
        }
        let active = capital.contracts().map(|c| Json::str(&c.contract_id)).collect();
        return owner_reply("OK").set("receipts", Json::array(receipts))
            .set("current_contracts", Json::array(active)).set("workers", worker_status(rt));
    }
    if let Some(execution) = request.get("execution_id").and_then(Json::as_str) {
        if let Some(contract) = rt
            .core()
            .capital()
            .contracts()
            .find(|contract| contract.execution_id.as_deref() == Some(execution))
            .filter(|contract| {
                capability.is_none_or(|cap| {
                    cap.use_contracts && scoped_allocation(rt, cap, &contract.allocation_id)
                })
            })
        {
            let worker = rt
                .capital_owner
                .as_ref()
                .and_then(|owner| owner.workers.get(&contract.strategy))
                .filter(|worker| worker.lease == lease_id(contract));
            let receipt = worker
                .and_then(|worker| worker.receipt.clone())
                .or_else(|| recovered_single(rt, contract));
            let state =
                if let Some(receipt) = &receipt {
                    if receipt.disposition == Disposition::Accepted
                        && receipt.accepted_cursor > rt.journal.durable_prefix()
                    {
                        "AWAITING_JOURNAL"
                    } else {
                        "DECIDED"
                    }
                } else if rt.core().pending_capital_receipt().is_some_and(|pending| {
                    pending.effect.str_field("execution_id") == Ok(execution)
                }) {
                    "AWAITING_JOURNAL"
                } else if let Some(reason) = ticket_wait(rt, &contract.strategy, &contract.contract_id) {
                    reason
                } else if rt
                    .core()
                    .capital()
                    .active_contract(&contract.strategy, contract_now_ms(rt))
                    .is_none()
                {
                    "SEND_GATE_CLOSED"
                } else if rt.capital_owner.as_ref().is_none_or(|owner| !owner.venue_funding_verified) {
                    "SEND_GATE_CLOSED"
                } else if worker.is_some_and(|worker| {
                    worker.ready.is_some() && worker.restart_release && worker.resume_allowed
                }) && sends_open(rt)
                {
                    "ARMED"
                } else {
                    "AWAITING_SEND_GRANT_OR_WORKER"
                };
            return result("OK")
                .set("execution_id", Json::str(execution))
                .set("state", Json::str(state))
                .set(
                    "receipt",
                    receipt
                        .as_ref()
                        .map_or(Json::Null, DecisionReceipt::to_json),
                );
        }
        if let Some(receipt) = rt
            .core()
            .capital()
            .execution_consumed_by(execution)
            .and_then(|key| rt.core().decision(key))
            .map(|record| &record.receipt)
            .filter(|receipt| {
                capability.is_none_or(|cap| {
                    cap.use_contracts
                        && !receipt.order_refs.is_empty()
                        && receipt.order_refs.iter().all(|order| {
                            capital
                                .order_owner(&order.logical_order_id)
                                .is_some_and(|owner| {
                                    scoped_allocation(rt, cap, &owner.allocation_id)
                                })
                        })
                })
            })
        {
            return result("OK")
                .set("execution_id", Json::str(execution))
                .set("state", Json::str("DECIDED"))
                .set("receipt", receipt.to_json());
        }
        return result("NOT_FOUND").set("execution_id", Json::str(execution));
    }
    let (bids, asks) = inventory_exit_quotes(rt);
    let books = Json::array(
        capital
            .allocations()
            .filter(|book| {
                capability.is_none_or(|cap| scoped_allocation(rt, cap, &book.allocation_id))
            })
            .map(
                |book| match rt.core().capital_book_exit_view(&book.strategy, &bids, &asks) {
                    Ok(view) => view,
                    Err(error) => book.to_json().set(
                        "financial_view_unavailable_reason",
                        Json::str(error.to_string()),
                    ),
                },
            )
            .collect(),
    );
    // Expiry fences execution immediately but has no command receipt. Only the
    // durable journal prefix confirms that it will survive a cold restart.
    let expiry = |event: &DomainEvent| {
        event.event_type == myrmeon_core::event::DomainEventType::CapitalManagementInstalled
            && matches!(event.payload.str_field("schema"),
                Ok("myrmeon-desk-contract-expired/1" | "myrmeon-grant-expired/1" | "myrmeon-contract-ended/1"))
    };
    let projection_status = if rt.core().pending_capital_receipt().is_some()
        || rt.journal.pending_matching(expiry)
        || rt.journal_deferred.iter().flatten().any(expiry)
    {
        "AWAITING_JOURNAL"
    } else {
        "DURABLE"
    };
    if let Some(cap) = capability {
        let grant = capital.grant().expect("checked capability grant");
        // A delegated capability never inherits an operator-only desk grant.
        let Some(expiry) = grant.expires_at_ms else { return result("BLOCKED"); };
        let limit = &grant.task_limits[&cap.task_id];
        let projection = Json::object()
            .set("grant_id", Json::str(&cap.grant.grant_id))
            .set("grant_generation", Json::int(cap.grant.generation as i64))
            .set("task_id", Json::str(&cap.task_id))
            .set("expires_at_ms", Json::int(expiry as i64))
            .set("revoked", Json::Bool(grant.revoked))
            .set("account_liability", Json::str(grant.account_liability.as_str()))
            .set(
                "max_principal",
                Json::str(limit.max_principal.to_canonical()),
            )
            .set("allocations", books)
            .set("projection", Json::str(projection_status))
            .set(
                "contracts",
                Json::array(
                    capital
                        .contracts()
                        .filter(|contract| scoped_allocation(rt, cap, &contract.allocation_id))
                        .map(CapitalContract::to_json)
                        .collect(),
                ),
            );
        let workers = worker_status(rt)
            .as_array()
            .into_iter()
            .flatten()
            .filter(|worker| {
                worker
                    .str_field("strategy_id")
                    .ok()
                    .and_then(|id| StrategyId::new(id).ok())
                    .and_then(|strategy| capital.allocation_for_strategy(&strategy))
                    .is_some_and(|book| scoped_allocation(rt, cap, &book.allocation_id))
            })
            .cloned()
            .collect();
        return result("OK")
            .set("capital", projection)
            .set("workers", Json::array(workers));
    }
    let mut projection = capital.to_json().set("allocations", books)
        .set("projection", Json::str(projection_status));
    // Private projection only. Source cash is neither the account total nor
    // unused authority. No pending credit is part of the free balance.
    if let Some(grant) = capital.grant().filter(|g| g.desk_source.is_some()) {
        let Ok(balance) = desk_balance(rt, grant) else {
            return result("BLOCKED").set("reason", Json::str("DESK_CAPITAL_BOOK_UNAVAILABLE"));
        };
        projection = projection.set("source_balance", balance);
        if principal == "private-operator" && capability.is_none() {
            projection = with_idle_span(rt, projection);
        }
    }
    let mut reply = owner_reply("OK").set("capital", projection).set("workers", worker_status(rt));
    if projection_status == "DURABLE" && principal == "private-operator" && capability.is_none()
        && extension::ready(rt)
    {
        if let Ok(review) = rt.core().grant_extension_review(contract_now_ms(rt)) {
            reply = reply.set("grant_extension_review", review);
        }
    }
    match available_id {
        Some(id) => {
            let reply = reply.set("available_command_id", Json::str(id));
            match rt.core().reviewed_replacement_digest() {
                Ok(digest) => reply.set("reviewed_replacement_digest", Json::str(digest.hex())),
                Err(_) => reply,
            }
        }
        None => reply,
    }
}

pub(super) fn worker_status(rt: &Runtime) -> Json {
    Json::array(
        rt.capital_owner
            .iter()
            .flat_map(|owner| owner.workers.iter())
            .map(|(id, worker)| {
                Json::object()
                    .set("strategy_id", Json::str(id.as_str()))
                    .set("worker_ready", Json::Bool(worker.ready.is_some()))
                    .set("restart_authorized", Json::Bool(restart::allowed(rt, id)))
                    .set("ordered_input", Json::Bool(worker.ordered))
                    .set(
                        "worker_recovery",
                        worker.recovery.as_ref().map_or(Json::Null, |state| {
                            Json::str(match state.phase {
                                RecoveryPhase::Launching => "LAUNCHING",
                                RecoveryPhase::Replaying { .. } => "RESTORING",
                                RecoveryPhase::Draining { .. } => "CATCHING_UP",
                                RecoveryPhase::Recovered => "PROGRESS_CONFIRMED",
                                RecoveryPhase::Blocked(_) => "BLOCKED",
                            })
                        }),
                    )
                    .set(
                        "worker_pid",
                        worker
                            .child
                            .as_ref()
                            .map_or(Json::Null, |child| Json::int(i64::from(child.id()))),
                    )
                    .set("error", worker.error.map_or(Json::Null, Json::str))
            })
            .collect(),
    )
}

pub(super) fn verified(rt: &mut Runtime, verified: Verified) {
    let owner = rt.capital_owner.as_mut().expect("enabled owner");
    owner.verifying = false;
    owner.previewing = false;
    dispatch_verified(rt, verified);
}

fn dispatch_verified(rt: &mut Runtime, verified: Verified) {
    let sid = verified.session;
    match apply(rt, verified) {
        Ok(Some(reply)) => {
            send_to_id(&rt.sessions, sid, &reply);
        }
        Ok(None) => {}
        Err(error) => send_error(rt, sid, error),
    }
}

fn desk_grant_bound(rt: &Runtime, grant: &myrmeon_core::capital::CapitalGrant) -> bool {
    rt.config.accepts_principal_grant(grant)
        && ((!grant.has_disabled_limit() && rt.config.controlled_desk_digest().is_none())
            || rt.capital_owner.as_ref().and_then(|o| o.credential_binding) == Some(grant.credential_binding))
        && (rt.config.mode != Mode::Live || live_desk_binding(rt) == Some(grant.credential_binding))
}

fn desk_balance(rt: &Runtime, grant: &myrmeon_core::capital::CapitalGrant) -> Result<Json> {
    desk_source_balance(rt, desk_grant_bound(rt, grant),
        !rt.core().capital().grant_expired() && grant.contains_time(contract_now_ms(rt)))
}

fn desk_source_balance(rt: &Runtime, bound: bool, funding: bool) -> Result<Json> {
    let desk = StrategyId::new("desk-tickets").expect("fixed desk id");
    let Some(book) = rt.core().ledger().strategy(&desk) else {
        return Err(invalid("DESK_CAPITAL_BOOK_UNAVAILABLE"));
    };
    let balance = book.assets.balance(&rt.core().config().quote);
    let limit = rt.protection.desk_draw_limit(rt, &desk);
    let ready = bound && limit.is_some() && desk_funding_ready(rt, &desk)
        && rt.core().pending_capital_receipt().is_none() && !journal_admission_blocked(rt)
        && rt.core().desk_evidence_clear();
    let mut row = Json::object()
        .set("financial_revision", Json::int(rt.core().financial_revision() as i64))
        .set("book", Json::str(desk.as_str()))
        .set("asset", Json::str(&rt.config.quote))
        .set("free", Json::str(balance.free.to_canonical()))
        .set("reserved", Json::str(balance.reserved.to_canonical()))
        .set("settlement_due", Json::str(balance.settlement_due.to_canonical()))
        .set("funding_evidence_ready", Json::Bool(ready && funding))
        .set("exit_evidence_ready", Json::Bool(ready && !funding && desk_exit_idle(rt)));
    if rt.config.product == Product::PredictionClaim {
        row = row.set("funding_limit", limit.map_or(Json::Null, |v| Json::str(v.to_canonical())));
    }
    Ok(row)
}

// Grant revocation can hide an unexpired contract. Check the Worker lifecycle too.
fn desk_exit_idle(rt: &Runtime) -> bool {
    rt.capital_owner.as_ref().is_some_and(|owner| {
        owner.pending_activation.is_none() && owner.pending_sends.is_empty()
            && owner.workers.is_empty() && owner.offline.is_empty()
    }) && rt.core().desk_exit_orders_clear(None)
}

// Bind the confirmed amount to the reviewed source, grant and destination.
// Rebuild only this task and book on the owner loop, after async verification.
// The caller cannot replace the approval by submitting the current balance.
fn principal_review(rt: &Runtime, request: &CapitalCommand) -> Result<Digest> {
    let capital = rt.core().capital();
    let grant = capital.confirmed_grant().ok_or_else(|| invalid("DESK_GRANT_REQUIRED"))?;
    let credential = rt.config.live_credential_ref().ok_or_else(|| invalid("DESK_REFERENCE_REQUIRED"))?;
    let (bids, asks) = if matches!(request.action, CapitalAction::Allocate { .. }) {
        Default::default()
    } else { inventory_exit_quotes(rt) };
    let (task, strategy, book) = match &request.action {
        CapitalAction::Allocate { task_id, allocation, .. } => (task_id, &allocation.strategy, Json::Null),
        CapitalAction::AddPrincipal { allocation_id, .. } | CapitalAction::ReturnPrincipal { allocation_id, .. }
        | CapitalAction::Split { source_allocation_id: allocation_id, .. } => {
            let book = capital.allocation(allocation_id).ok_or_else(|| invalid("DESK_ALLOCATION_REQUIRED"))?;
            let projection = rt.core().capital_book_exit_view(&book.strategy, &bids, &asks)?;
            (&book.task_id, &book.strategy, projection)
        }
        CapitalAction::TransferPosition {
            task_id,
            strategy_id,
            allocation_id,
            ..
        } => {
            let projection = capital
                .allocation(allocation_id)
                .map(|book| {
                    if &book.strategy != strategy_id {
                        return Err(invalid("DESK_ALLOCATION_REQUIRED"));
                    }
                    rt.core().capital_book_exit_view(&book.strategy, &bids, &asks)
                })
                .transpose()?
                .unwrap_or(Json::Null);
            (task_id, strategy_id, projection)
        }
        _ => return Err(invalid("DESK_PRINCIPAL_ACTION_REQUIRED")),
    };
    let remaining = capital.remaining_task_principal(task).ok_or_else(|| invalid("DESK_TASK_REQUIRED"))?;
    let service = if rt.config.mode == Mode::Live {
        rt.config.live_config_digest.ok_or_else(|| invalid("DESK_REFERENCE_REQUIRED"))?
    } else if let Some(config) = rt.config.controlled_desk_digest() {
        // A registered owner proof covers the credential as well as the lane.
        // Both clients bind the file separately and include the proof in grant.
        config
    } else { grant.credential_binding };
    let command = request.to_json();
    let mut plan = Json::object()
        .set("operation", Json::str(command.str_field("action")?))
        .set("principal", Json::str(&grant.principal))
        .set("service_sha256", Json::str(service.hex()))
        .set("credential_revision", Json::int(credential.revision()))
        .set("task_id", Json::str(task))
        .set("strategy_id", Json::str(strategy.as_str()))
        .set("grant", grant.to_json())
        .set("source_balance", desk_balance(rt, grant)?)
        .set("allocation", book)
        .set("remaining_principal", capital.remaining_principal_json())
        .set("task_remaining", Json::str(remaining.to_canonical()))
        .set("task_committed", capital.committed_task_principal(task)
            .map_or(Json::Null, |cash| Json::str(cash.to_canonical())))
        .set("request", command);
    // With the grant ceiling disabled, remaining_principal carries no
    // amount. Bind the reviewed charge against the independent account cap.
    if grant.principal_limit.is_none() && !matches!(request.action, CapitalAction::TransferPosition { .. }) {
        plan = plan.set("allocated_principal", Json::str(capital.allocated_principal().to_canonical()));
    }
    if let CapitalAction::Split { source_allocation_id, allocations, .. } = &request.action {
        let total = allocations.iter().try_fold(Cash::ZERO, |sum, a| sum.checked_add(a.amount))?;
        let (principal, other) = rt.core().reviewed_desk_return(source_allocation_id, total)?;
        let destinations = allocations.iter().map(|a| {
            capital.allocation(&a.allocation_id).map_or(Ok(Json::Null), |book|
                rt.core().capital_book_exit_view(&book.strategy, &bids, &asks))
        }).collect::<Result<Vec<_>>>()?;
        plan = plan.set("principal_amount", Json::str(principal.to_canonical()))
            .set("other_cash", Json::str(other.to_canonical()))
            .set("destinations", Json::array(destinations));
    }
    if let CapitalAction::TransferPosition {
        financial_revision,
        sources,
        ..
    } = &request.action
    {
        let mut rows = Vec::with_capacity(sources.len());
        for source in sources {
            let allocation = capital.allocation_for_strategy(&source.source_strategy);
            let view = allocation
                .map(|book| rt.core().capital_book_exit_view(&book.strategy, &bids, &asks))
                .transpose()?;
            rows.push(
                Json::object()
                    .set("source_strategy", Json::str(source.source_strategy.as_str()))
                    .set("quantity", Json::str(source.quantity.to_canonical()))
                    .set(
                        "allocation_id",
                        allocation
                            .map(|book| Json::str(&book.allocation_id))
                            .unwrap_or(Json::Null),
                    )
                    .set("allocation", view.unwrap_or(Json::Null)),
            );
        }
        plan = plan
            .set("financial_revision", Json::int(*financial_revision as i64))
            .set("transfer_sources", Json::array(rows));
    }
    Ok(Digest::of_json(&plan))
}

fn desk_funding_ready(rt: &Runtime, desk: &StrategyId) -> bool {
    sends_open(rt) && !rt.gateway.is_stopped()
        && rt.gateway.auth_generation() == rt.core().auth_generation()
        && rt.protection.restart_matched(rt)
        && rt.capital_owner.as_ref().is_some_and(|owner| owner.venue_funding_verified)
        && rt.protection.personal_restriction(rt, desk, false).is_none()
        && super::protection::loss::funding_allowed(rt, desk)
}

fn desk_posting_ready(rt: &Runtime, action: &CapitalAction) -> bool {
    use CapitalAction::*;
    let desk = StrategyId::new("desk-tickets").expect("fixed desk id");
    if !desk_funding_ready(rt, &desk) {
        return false;
    }
    let Some(limit) = rt.protection.desk_draw_limit(rt, &desk) else { return false; };
    if matches!(action, Allocate { allocation, .. } if allocation.amount > limit)
        || matches!(action, AddPrincipal { amount, .. } if *amount > limit)
    {
        return false;
    }
    let ready = |owner| super::protection::loss::funding_allowed(rt, owner);
    match action {
        Authorize(_) | Revoke(_) => true,
        Allocate { allocation, .. } => ready(&allocation.strategy),
        TransferPosition {
            strategy_id,
            instrument,
            sources,
            ..
        } => {
            super::order_isolation::disposition_dependency(rt, instrument).is_none()
                && super::protection::loss::position_priced(rt, instrument, strategy_id, sources)
                && ready(strategy_id)
                && sources.iter().all(|source| {
                    rt.core()
                        .capital()
                        .allocation_for_strategy(&source.source_strategy)
                        .is_none_or(|book| ready(&book.strategy))
                })
        }
        ExitPosition { allocation_id, instrument, quantity, .. } => {
            let Some(source) = rt.core().capital().allocation(allocation_id) else { return false; };
            let transfer = myrmeon_core::capital::PositionTransferSource {
                source_strategy: source.strategy.clone(), quantity: *quantity,
            };
            source.revolving.is_some() && ready(&source.strategy)
                && super::protection::loss::position_priced(rt, instrument, &desk, &[transfer])
        }
        ActivateContract { contract, .. } => ready(&contract.strategy),
        // The source is also checked for non-desk splits below.
        Split { allocations, .. } => allocations.iter().all(|a| ready(&a.strategy)),
        AddPrincipal { allocation_id, .. } | ReturnPrincipal { allocation_id, .. }
        | ExitPrincipal { allocation_id, .. } => rt.core().capital().allocation(allocation_id)
            .is_some_and(|a| a.revolving.is_some() && ready(&a.strategy)),
    }
}

// This is an exact confirmation challenge, never a credential. Each control
// message must still authenticate as the private owner of this service.
fn contract_review(rt: &Runtime, command: Digest, nonce: Digest, reviewed: u64) -> Result<Digest> {
    if !super::review_revision_current(reviewed, rt.core().financial_revision(), rt.idle_revisions) {
        return Err(invalid("DESK_CONTRACT_REVIEW_CHANGED"));
    }
    let grant = rt.core().capital().confirmed_grant().ok_or_else(|| invalid("DESK_GRANT_REQUIRED"))?;
    Ok(Digest::of_json(&Json::object()
        .set("command_digest", Json::str(command.hex()))
        .set("grant", grant.to_json())
        .set("financial_revision", Json::int(reviewed as i64))
        .set("auth_generation", Json::int(rt.core().auth_generation() as i64))
        .set("preflight", Json::str(nonce.hex()))))
}

fn desk_operation(rt: &Runtime, request: &CapitalCommand) -> Result<bool> {
    // Returning inventory is a private, controlled Spot desk operation.
    // Never accept a pool witness or a delegated transfer for this path.
    if matches!(request.action, CapitalAction::ExitPosition { .. })
        && (rt.config.mode != Mode::LiveControlled || rt.config.product != Product::Spot
            || rt.core().capital().grant().is_none_or(|g| g.desk_source.is_none()))
    {
        return Err(invalid("DESK_CAPITAL_NOT_ENABLED"));
    }
    // Apply Core's activation and replay rule before staging any venue work.
    if let CapitalAction::ActivateContract { contract, .. } = &request.action {
        contract.check_execution_scope(rt.config.mode)?;
    }
    let current = rt.core().capital().grant();
    let authority = match &request.action {
        CapitalAction::Authorize(next) => {
            if current.is_some_and(|old| old.principal_limit.is_some() != next.principal_limit.is_some()
                || old.expires_at_ms.is_some() != next.expires_at_ms.is_some())
            {
                return Err(invalid("CAPITAL_GRANT_LIMIT_MODE_CHANGED"));
            }
            if let Some(old) = current.filter(|old| old.desk_source != next.desk_source) {
                // One additional Task changes the source membership. Verify the
                // exact two-sided review here before staging any venue operation.
                let allowed = rt.core().capital().grant_expired()
                    && (old.validate_expired_renewal(next).is_ok()
                        || rt.config.mode == Mode::LiveControlled
                            && request.reviewed_replacement_digest.is_some_and(|digest|
                                rt.core().reviewed_task_addition_digest(next).is_ok_and(|proof| proof == digest)));
                if !allowed {
                    return Err(invalid("CAPITAL_FUNDING_SOURCE_CHANGED"));
                }
            }
            // An account opened with Manual cash cannot switch sources.
            if current.is_none() && rt.config.has_manual_book()
                && next.desk_source.is_none()
            {
                return Err(invalid("DESK_CAPITAL_SOURCE_REQUIRED"));
            }
            Some(next)
        }
        _ => current,
    };
    let Some(grant) = authority.filter(|g| g.desk_source.is_some()) else {
        return if matches!(request.action, CapitalAction::ReturnPrincipal { .. } | CapitalAction::ExitPrincipal { .. }) {
            Err(invalid("DESK_CAPITAL_NOT_ENABLED"))
        } else {
            Ok(false)
        };
    };
    let live = rt.config.mode == Mode::Live;
    if !desk_grant_bound(rt, grant) {
        return Err(invalid("DESK_CAPITAL_NOT_ENABLED"));
    }
    // Keep one principal action allowlist for both markets and replay.
    if request.is_desk_principal_action() {
        return Ok(true);
    }
    let allowed = match &request.action {
        CapitalAction::ActivateContract { contract, .. } => {
            let valid = if live || contract.definition.get("desk_limits_v2").is_some() {
                contract.desk_order_cap().is_ok()
            } else {
                contract.definition.as_object().is_some_and(|fields| fields.keys().all(|key|
                        matches!(key.as_str(), "instrument" | "manifest" | "program" | "manual_exit" | "position_transfer"
                            | "restart_policy_v1" | "shared_quote_v1")))
            };
            valid && rt.core().desk_instrument_allowed(grant, &InstrumentId::new(contract.definition.str_field("instrument")?)?)
                // A durable redelivery may name an already-created book. The owner
                // resolves its receipt before checking eligibility for a new generation.
                && rt.core().capital().allocation(&contract.allocation_id).map_or_else(
                    || rt.core().capital().desk_contract_book_ready(contract),
                    |book| book.strategy == contract.strategy && book.revolving.is_some())
        }
        _ => false,
    };
    if allowed { Ok(true) } else { Err(invalid("DESK_CAPITAL_ACTION_NOT_ENABLED")) }
}

// Principal approval and contract activation share the writer's rollback-safe
// clock. Funding observations keep economic UTC.
pub(super) fn command_time_ms(
    request: &CapitalCommand, desk: bool, authority_ms: u64, wall_ms: u64,
) -> u64 {
    if matches!(request.action, CapitalAction::ActivateContract { .. })
        || desk && request.is_desk_principal_action()
    {
        authority_ms
    } else {
        wall_ms
    }
}

pub(super) fn stop_target(rt: &Runtime, contract: &CapitalContract) -> Digest {
    Digest::of_json(&Json::object()
        .set("mode", Json::str(rt.config.mode.as_str()))
        .set("scope", Json::str(rt.config.scope.as_str()))
        .set("account", Json::str(&rt.config.account))
        .set("risk_domain", Json::str(rt.risk_domain.as_str()))
        .set("venue", Json::str(&rt.config.venue_name))
        .set("contract", contract.to_json()))
}

// A second control request can arrive either side of the single economic
// end. Match the persisted command to a real STOP envelope before associating
// it with the same exact target. The revocation log retains both commands.
pub(super) fn repeated_stop(rt: &Runtime, row: &gateway::StrategyRevocation, digest: Digest) -> bool {
    let scope = &rt.config.scope;
    ["control-client", "private-operator"].iter().any(|principal| {
        ControlCommand::new(*principal, &row.command_id, rt.config.mode, scope.clone(), 0, None,
            ControlAction::Stop { scope: scope.clone(), reason: row.reason.clone() })
            .is_ok_and(|command| Digest::of_json(&command.to_json()) == digest)
    })
}

// Each distinct target must have its own durable economic end. A bare
// strategy STOP or a pause cannot be absorbed by a contract termination.
fn predecessor_stops(rt: &Runtime, next: &CapitalContract) -> Option<BTreeSet<String>> {
    let id = &next.strategy;
    let capital = rt.core().capital();
    if next.generation <= 1 || !rt.config.mode.uses_native_venue()
        || rt.scoped_stops.invalid || !rt.stopped_strategies.contains(id)
        || !rt.scoped_stops.restart_tags.contains(id)
        || capital.grant()?.desk_source.is_none()
    { return None; }
    let mut ids = BTreeSet::new();
    let mut targets = BTreeMap::new();
    for row in rt.scoped_stops.commands.values()
        .filter(|row| row.risk_domain == rt.risk_domain && row.strategy_tag == id.as_str())
    {
        let (target, command) = row.capital_stop?;
        if row.reason == "EXPLICIT_PAPER_PAUSE" || rt.scoped_stops.unconfirmed.contains(&row.command_id)
        { return None; }
        let verified = targets.entry(target).or_insert(false);
        if let Some((seq, ended)) = capital.ended_contract(&command) {
            if *verified || ended.strategy != *id || ended.allocation_id != next.allocation_id
                || ended.generation >= next.generation || stop_target(rt, ended) != target
                || seq > rt.journal.durable_prefix()
            { return None; }
            *verified = true;
        } else if !repeated_stop(rt, row, command) {
            return None;
        }
        ids.insert(row.command_id.clone());
    }
    // Older Services could emit the scoped STOP after the expiry event.
    // That event already closed the exact installation. It cannot supply
    // any missing command binding, generic tag release or pause approval.
    if targets.values().any(|verified| !*verified) {
        for (seq, expired) in capital.expired_desk_contracts() {
            if expired.strategy == *id && expired.allocation_id == next.allocation_id
                && expired.generation < next.generation && seq <= rt.journal.durable_prefix()
            {
                if let Some(verified) = targets.get_mut(&stop_target(rt, expired)) {
                    *verified = true;
                }
            }
        }
    }
    (!ids.is_empty() && targets.values().all(|verified| *verified) && rt.gateway.stop_records().iter()
        .filter(|record| record.target == gateway::StopTarget::strategy(id))
        .all(|record| ids.contains(&record.command_id))).then_some(ids)
}

// Only a new durable installation can supersede its predecessors. This
// never opens a lane, launches a Worker or restores a lease.
fn retire_predecessors(rt: &mut Runtime, id: &StrategyId) {
    let Some(next) = rt.core().capital().confirmed_contract(id) else { return; };
    if next.generation <= 1 || !rt.config.mode.uses_native_venue()
        || rt.core().capital().grant().is_none_or(|g| g.desk_source.is_none())
    { return; }
    if let Some(expected) = predecessor_stops(rt, next) {
        if rt.gateway.resume_ended_contracts(id, &expected) {
            rt.stopped_strategies.remove(id);
        }
    }
    if rt.core().risk_record(&rt.core().contract_exit_key(id, "manual-reducing")).is_none() {
        rt.protection.retire_reduction(&rt.gateway, id);
    }
}

fn apply(rt: &mut Runtime, verified: Verified) -> Result<Option<Json>> {
    let Verified {
        session,
        principal,
        request,
        preflight,
        review,
        binding,
        paper,
        capability,
    } = verified;
    let binding = binding?;
    if rt.config.mode == Mode::Paper && (!request.is_operator_command() && paper.is_none_or(|a| a.expires_at_ns <= jsonutil::now_ns())
        || rt.config.paper_service_digest != Some(binding) || capability.is_some()
        || rt.capital_owner.as_ref().is_none_or(|owner| owner.credential_binding != Some(binding)
            || !owner.venue_funding_verified))
    {
        return Err(invalid("PAPER_CAPITAL_APPROVAL_REQUIRED"));
    }
    let desk = desk_operation(rt, &request)?;
    if desk && (principal != "private-operator" || capability.is_some()) {
        return Err(invalid("PERSONAL_OWNER_REQUIRED"));
    }
    if matches!(&request.action, CapitalAction::Allocate { allocation, .. } if allocation.pending_symbol.is_some())
        && !rt.config.personal_books() {
        return Err(invalid("PERSONAL_SYMBOL_REQUIRES_DESKTOP"));
    }
    if rt.config.personal_books() {
        let original = &StrategyId::new(rt.config.original_book_owner()?)?;
        match &request.action {
            CapitalAction::Allocate { allocation, .. } if &allocation.strategy != original => {}
            CapitalAction::ActivateContract { contract, .. } if &contract.strategy != original => {}
            CapitalAction::Authorize(_) | CapitalAction::Revoke(_) => {}
            CapitalAction::AddPrincipal { allocation_id, .. }
            | CapitalAction::Split { source_allocation_id: allocation_id, .. }
            | CapitalAction::ReturnPrincipal { allocation_id, .. }
            | CapitalAction::ExitPrincipal { allocation_id, .. }
            | CapitalAction::ExitPosition { allocation_id, .. }
                if desk && rt.core().capital().allocation(allocation_id)
                    .is_some_and(|book| book.strategy != *original && book.revolving.is_some()) => {}
            CapitalAction::TransferPosition { .. } => {}
            _ => return Err(invalid("PERSONAL_ORIGINAL_BOOK_PROTECTED")),
        }
    }
    if capability
        .as_ref()
        .is_some_and(|cap| !capability_allows(rt, cap, &request))
    {
        return Err(invalid("CAPITAL_CAPABILITY_SCOPE_DENIED"));
    }
    match &request.action {
        CapitalAction::Authorize(grant)
            if grant.principal == principal && grant.credential_binding == binding => {}
        CapitalAction::Authorize(_) => {
            return Err(invalid("CAPITAL_CREDENTIAL_OR_PRINCIPAL_MISMATCH"));
        }
        _ if rt.core().capital().grant().is_some_and(|grant| {
            grant.principal == principal && grant.credential_binding == binding
        }) => {}
        _ => return Err(invalid("CAPITAL_CREDENTIAL_OR_PRINCIPAL_MISMATCH")),
    }
    if !preflight {
        if let Some(previous) = rt.core().capital_command_receipt(&request)? {
            // Network redelivery acknowledges the original command. It is
            // never fresh permission to launch or resume a failed worker.
            return Ok(Some(submission_json(&previous)));
        }
    }
    if !matches!(&request.action, CapitalAction::Revoke(_))
        && (!management_ready(rt)
            || journal_admission_blocked(rt)
            || rt.core().capital_domain_uncertain() || rt.protection.reservations_only())
    {
        return Err(invalid("CAPITAL_OWNER_NOT_READY"));
    }
    // A partial review must never disable revocation of the original grant.
    if !rt.economic_restore_complete && !(rt.restore.personal_review_ready
        && matches!(&request.action, CapitalAction::Revoke(_))) {
        #[cfg(all(test, feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
        if !preflight && matches!(request.action, CapitalAction::Revoke(_)) {
            cold_sale::fence_revocation(rt, &request)?;
        }
        return Err(invalid("CAPITAL_ECONOMIC_RESTORE_REQUIRED"));
    }
    if desk && !matches!(request.action, CapitalAction::Revoke(_))
        && !desk_posting_ready(rt, &request.action)
    {
        return Err(invalid("DESK_CAPITAL_ACCOUNT_EVIDENCE_REQUIRED"));
    }
    if matches!(request.action, CapitalAction::ExitPosition { .. })
        && rt.core().capital().grant().is_none_or(|grant| !grant.revoked)
    {
        return Err(invalid("DESK_CAPITAL_EXIT_REQUIRES_REVOCATION"));
    }
    if matches!(request.action, CapitalAction::ExitPrincipal { .. } | CapitalAction::ExitPosition { .. })
        && !desk_exit_idle(rt)
    {
        return Err(invalid("DESK_CAPITAL_EXIT_NOT_IDLE"));
    }
    if desk && !request.is_operator_command() && !matches!(request.action, CapitalAction::ActivateContract { .. })
        && review != Some(principal_review(rt, &request)?)
    {
        return Err(invalid("DESK_PRINCIPAL_REVIEW_CHANGED"));
    }
    if desk {
        let capital = rt.core().capital();
        let idle = |id: &str| capital.allocation(id).is_some_and(|book| {
            let strategy = &book.strategy;
            capital.active_contract(strategy, contract_now_ms(rt)).is_none()
                && rt.capital_owner.as_ref().is_some_and(|owner|
                    !owner.workers.contains_key(strategy) && !owner.offline.contains_key(strategy)
                    && !owner.pending_sends.contains_key(strategy) && !owner.waiting_ticket.contains_key(strategy))
        });
        let changing_busy_book = match &request.action {
            CapitalAction::AddPrincipal { allocation_id, .. } | CapitalAction::ReturnPrincipal { allocation_id, .. }
            | CapitalAction::ExitPrincipal { allocation_id, .. }
            | CapitalAction::ExitPosition { allocation_id, .. } => !idle(allocation_id),
            CapitalAction::Split { source_allocation_id, allocations, .. } =>
                !idle(source_allocation_id) || allocations.iter().any(|a|
                    capital.allocation(&a.allocation_id).is_some() && !idle(&a.allocation_id)),
            CapitalAction::TransferPosition { allocation_id, sources, .. } =>
                !capital.allocation(allocation_id).is_none_or(|_| idle(allocation_id))
                    || sources.iter().any(|source| {
                        capital
                            .allocation_for_strategy(&source.source_strategy)
                            .is_some_and(|book| !idle(&book.allocation_id))
                    }),
            _ => false,
        };
        if changing_busy_book {
            return Err(invalid("DESK_ALLOCATION_NOT_IDLE"));
        }
    }
    if let CapitalAction::Split { source_allocation_id, allocations, .. } = &request.action {
        let source = rt.core().capital().allocation(source_allocation_id)
            .ok_or_else(|| invalid("CAPITAL_SPLIT_SOURCE_REQUIRED"))?;
        if !super::protection::loss::funding_allowed(rt, &source.strategy) {
            return Err(invalid("CAPITAL_SPLIT_RISK_REVIEW_REQUIRED"));
        }
        if desk {
            let capital = rt.core().capital();
            let can_add = capital.confirmed_grant()
                .and_then(|grant| grant.task_limits.get(&source.task_id))
                .is_some_and(|task| task.allow_additional_principal);
            if !can_add && allocations.iter().any(|a| a.allow_additional_principal) {
                return Err(invalid("DESK_SPLIT_ADDITIONAL_PRINCIPAL_DENIED"));
            }
        }
    }
    if matches!(&request.action, CapitalAction::Revoke(_))
        && rt.core().pending_capital_receipt().is_some()
    {
        if !rt
            .core()
            .capital()
            .grant()
            .is_some_and(|grant| &grant.grant == request.grant_ref())
        {
            return Err(invalid("CAPITAL_GRANT_IDENTITY_MISMATCH"));
        }
        let owner = rt.capital_owner.as_mut().expect("enabled owner");
        if let Some(waiting) = &owner.deferred_revoke {
            if waiting.request != request {
                return Err(invalid("CAPITAL_REVOCATION_WAITING_FOR_JOURNAL"));
            }
            return Ok(Some(
                result("AWAITING_JOURNAL").set("command_id", Json::str(&request.command_id)),
            ));
        }
        owner.deferred_revoke = Some(Verified {
            session,
            principal,
            request,
            preflight,
            review: None,
            binding: Ok(binding),
            paper,
            capability: None,
        });
        for contract in rt.core().capital().contracts() {
            rt.gateway.close_capital_lease(&contract.strategy);
        }
        return Ok(None);
    }
    let mut handoff_book = None;
    if let CapitalAction::ActivateContract { contract, grant } = &request.action {
        if paper.is_some() && (!sends_open(rt) || rt.gateway.is_stopped()
            || rt.gateway.is_strategy_stopped(&contract.strategy)
            || rt.durable_fences.contains_key(&contract.strategy)
            || rt.core().capital().contract(&contract.strategy).is_some()
            || lifecycle::managed(rt, contract.strategy.as_str())
            || rt.capital_owner.as_ref().is_none_or(|owner| owner.risk_blocked || owner.deferred_revoke.is_some()))
        {
            return Err(invalid("PAPER_CONTRACT_NOT_READY"));
        }
        let predecessor = desk && rt.core().capital().contract(&contract.strategy).is_some_and(|old| {
            old.generation.checked_add(1) == Some(contract.generation)
                && old.allocation_id == contract.allocation_id
                && rt.core().capital().allocation(&old.allocation_id).and_then(|a| a.revolving.as_ref())
                    .is_some_and(|book| book.closed_contract_generation == old.generation)
        });
        if predecessor && !preflight && rt.config.mode.uses_native_venue()
            && !contract.adds_strategy() && contract.definition.get("personal_symbol_v1").is_none()
            && rt.core().capital().cancellation_grant(&contract.strategy) == Some(grant)
            && rt.core().capital().confirmed_grant().is_some_and(|g| &g.grant == grant)
        {
            handoff_book = rt.core().capital().allocation(&contract.allocation_id)
                .filter(|a| a.strategy == contract.strategy && a.bound_instrument.as_ref()
                    .is_some_and(|i| contract.definition.str_field("instrument") == Ok(i.as_str())))
                .map(|a| a.to_json());
        }
        let prior_stop = predecessor && predecessor_stops(rt, contract).is_some();
        let prior_exit = predecessor && rt.protection.reducing_books().any(|id| *id == contract.strategy)
            && rt.core().risk_record(&rt.core().contract_exit_key(&contract.strategy, "manual-reducing")).is_some();
        if desk {
            let capital = rt.core().capital();
            let owner = rt.capital_owner.as_ref().expect("enabled owner");
            if rt.send_control != "AUTHORIZED" || rt.gateway.is_stopped()
                || rt.gateway.is_strategy_stopped(&contract.strategy) && !prior_stop
                || owner.credential_binding != Some(binding) || owner.deferred_revoke.is_some()
                || owner.risk_blocked || rt.durable_fences.contains_key(&contract.strategy)
                || owner.pending_sends.contains_key(&contract.strategy)
                || !rt.core().desk_evidence_clear()
                || !capital.desk_contract_book_ready(contract)
                || capital.active_contract(&contract.strategy, contract_now_ms(rt)).is_some()
            {
                return Err(invalid("DESK_CONTRACT_NOT_READY"));
            }
        }
        if rt.config.product == Product::Perpetual
            && rt.core().capital().grant().is_none_or(|grant| {
                grant.account_liability
                    != myrmeon_core::capital::CapitalAccountLiability::FullUsdMWallet
            })
        {
            return Err(invalid("CAPITAL_USDM_FULL_WALLET_APPROVAL_REQUIRED"));
        }
        if !rt
            .capital_owner
            .as_ref()
            .is_some_and(|owner| owner.venue_funding_verified)
        {
            return Err(invalid("CAPITAL_FEE_AND_FUNDING_SCOPE_UNVERIFIED"));
        }
        let manifest = contract_manifest(contract)?;
        if rt.protection.reducing(&contract.strategy) && !prior_exit
            || rt.stopped_strategies.contains(&contract.strategy) && !prior_stop
            || rt.gateway.identity_conflicted(&contract.strategy)
            || rt
                .core()
                .worker_decision_history(&contract.strategy, &manifest.strategy_version)
                .next()
                .is_some()
            || rt
                .core()
                .capital()
                .contract(&contract.strategy)
                .is_some_and(|old| {
                    contract_manifest(old)
                        .ok()
                        .is_some_and(|prior| prior.strategy_version == manifest.strategy_version)
                })
        {
            return Err(invalid("CAPITAL_WORKER_VERSION_ALREADY_USED_OR_FENCED"));
        }
        if rt
            .core()
            .capital()
            .contract(&contract.strategy)
            .is_some_and(|old| old.definition.get("instrument") != contract.definition.get("instrument"))
        {
            return Err(invalid("CAPITAL_STABLE_BOOK_ROUTE_MISMATCH"));
        }
    }
    let paper_review = |digest, revision| match (paper, &request.action) {
        (Some(approval), CapitalAction::ActivateContract { .. }) =>
            contract_review(rt, digest, approval.digest, revision).map(Some),
        _ => Ok(None),
    };
    if preflight {
        let now = command_time_ms(&request, desk, contract_now_ms(rt), now_ms());
        rt.core().preflight_capital_command(&request, now)?;
        let digest = Digest::of_json(&request.to_json());
        let mut expiry = now.saturating_add(60_000);
        if let (Some(a), CapitalAction::ActivateContract { contract, .. }) = (paper, &request.action) {
            expiry = expiry.min(a.expires_at_ns as u64 / 1_000_000).min(contract.expires_at_ms);
        }
        let mut reply = result("PREFLIGHTED")
            .set("command_id", Json::str(&request.command_id))
            .set("command_digest", Json::str(digest.hex()));
        let financial_revision = rt.core().financial_revision();
        let paper_review = paper_review(digest, financial_revision)?;
        let desk_review = if desk {
            let CapitalAction::ActivateContract { contract, .. } = &request.action else {
                return Err(invalid("CAPITAL_PREFLIGHT_CONTRACT_REQUIRED"));
            };
            expiry = expiry.min(contract.expires_at_ms);
            let mut bytes = [0_u8; 32];
            getrandom::fill(&mut bytes).map_err(|_| invalid("CAPITAL_PREFLIGHT_ENTROPY_UNAVAILABLE"))?;
            let nonce = Digest::of(&bytes);
            reply = reply.set("review_sha256", Json::str(contract_review(rt, digest, nonce, financial_revision)?.hex()))
                .set("financial_revision", Json::int(financial_revision as i64));
            reply = with_idle_span(rt, reply);
            Some(DeskPreflight { command_id: request.command_id.clone(), nonce })
        } else { None };
        let at = Instant::now();
        let preflights = &mut rt.capital_owner.as_mut().expect("enabled owner").preflights;
        preflights.retain(|_, entry| entry.expiry > now && entry.deadline > at);
        if desk && preflights.iter().any(|(key, entry)| *key != digest
            && entry.desk.as_ref().is_some_and(|review| review.command_id == request.command_id))
        {
            return Err(invalid("CAPITAL_COMMAND_ID_ALREADY_USED"));
        }
        if preflights.len() >= 128 && !preflights.contains_key(&digest) {
            return Err(invalid("CAPITAL_PREFLIGHT_CAPACITY"));
        }
        preflights.insert(digest, ContractPreflight {
            financial_revision, paper_review,
            expiry, deadline: at + Duration::from_millis(expiry.saturating_sub(now)), desk: desk_review,
        });
        return Ok(Some(reply.set("expires_at_ms", Json::int(expiry as i64))));
    }
    let activation_digest = if matches!(&request.action, CapitalAction::ActivateContract { .. }) {
        let digest = Digest::of_json(&request.to_json());
        let entry = rt
            .capital_owner
            .as_ref()
            .and_then(|owner| owner.preflights.get(&digest))
            .filter(|entry| entry.expiry > contract_now_ms(rt) && entry.deadline > Instant::now()
                && entry.desk.is_some() == desk)
            .ok_or_else(|| invalid("CAPITAL_MATCHING_PREFLIGHT_REQUIRED"))?;
        if entry.paper_review != paper_review(digest, entry.financial_revision)? {
            return Err(invalid("CAPITAL_MATCHING_PREFLIGHT_REQUIRED"));
        }
        if let Some(checked) = &entry.desk {
            if review != Some(contract_review(rt, digest, checked.nonce, entry.financial_revision)?) {
                return Err(invalid("DESK_CONTRACT_REVIEW_CHANGED"));
            }
        }
        Some(digest)
    } else {
        None
    };
    let mut activation = match &request.action {
        CapitalAction::ActivateContract { contract, .. } => {
            let strategy = &contract.strategy;
            // A previous funded contract is history only. This generation
            // has its own one-use review in this process. A scoped restart
            // of another strategy is never account-wide permission.
            let historical = !desk && rt.restore.epoch > 1 && rt.core().capital().contract(strategy).is_some();
            let released = !historical || rt.capital_owner.as_ref()
                .and_then(|owner| owner.workers.get(strategy))
                .is_some_and(|worker| worker.restart_release);
            Some(PendingActivation { strategy: strategy.clone(), released, handoff: None })
        }
        _ => None,
    };
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let now = command_time_ms(&request, desk, contract_now_ms(rt), now_ms());
    let submission = if let (Some(book), Some(pending)) = (handoff_book, activation.as_mut()) {
        // The existing route, grant and closed allocation are unchanged.
        // Close the retiring writer before installing its successor. A
        // different book can already have a reserved placement at first byte.
        rt.gateway.close_capital_lease(&pending.strategy);
        let result = rt.domains.core_mut(&rt.risk_domain).expect("installed economic lane")
            .propose_capital_command(&request, now, &logical, &mono);
        if let Ok(CapitalSubmission::Pending(receipt)) = &result {
            let effect = &receipt.effect;
            if effect.get("affected_allocations") == Some(&Json::array(vec![book]))
                && effect.get("credits").and_then(Json::as_array).is_some_and(Vec::is_empty)
                && effect.as_object().is_some_and(|fields| fields.keys().all(|key| matches!(key.as_str(),
                    "affected_allocations" | "credits" | "contract_id" | "contract_generation"
                    | "execution_id" | "remaining_principal" | "source_book" | "net_inflow_by_strategy")))
            {
                pending.handoff = Some(receipt.event_id);
            }
        }
        if pending.handoff.is_none() {
            rt.gateway.invalidate_placement_proofs();
        }
        result?
    } else {
        rt.core_mut().propose_capital_command(&request, now, &logical, &mono)?
    };
    if matches!(submission, CapitalSubmission::Pending(_)) {
        match &request.action {
            CapitalAction::ActivateContract { contract, .. } if activation.as_ref().is_none_or(|a| a.handoff.is_none()) => {
                rt.gateway.close_capital_lease(&contract.strategy)
            }
            CapitalAction::Authorize(_) | CapitalAction::Revoke(_) => {
                for contract in rt.core().capital().contracts() {
                    rt.gateway.close_capital_lease(&contract.strategy);
                }
            }
            _ => {}
        }
        let owner = rt.capital_owner.as_mut().expect("enabled owner");
        if desk && matches!(request.action, CapitalAction::Authorize(_) | CapitalAction::Revoke(_)) {
            owner.preflights.clear();
        }
        if let Some(digest) = activation_digest {
            owner.preflights.remove(&digest);
        }
        owner.pending_session = Some(session);
        owner.pending_activation = activation;
        flush_core_events(rt);
        return Ok(None);
    }
    Ok(Some(submission_json(&submission)))
}

#[cfg(test)]
pub(super) fn simulate_revoke_during_activation(rt: &mut Runtime, strategy: StrategyId, request: CapitalCommand) {
    rt.capital_owner.as_mut().unwrap().pending_activation =
        Some(PendingActivation { strategy, released: true, handoff: None });
    let grant = rt.core().capital().grant().unwrap();
    let verified = Verified {
        session: 42, principal: grant.principal.clone(), request, preflight: false,
        review: None, binding: Ok(grant.credential_binding), paper: None, capability: None,
    };
    assert!(apply(rt, verified).unwrap().is_none());
    assert!(rt.capital_owner.as_ref().unwrap().deferred_revoke.is_some());
}

fn submission_json(submission: &CapitalSubmission) -> Json {
    match submission {
        CapitalSubmission::Pending(receipt) => {
            result("AWAITING_JOURNAL").set("receipt", receipt.to_json())
        }
        CapitalSubmission::Durable(receipt) => durable_json(receipt),
    }
}

fn durable_json(receipt: &CapitalReceipt) -> Json {
    result("DURABLE").set("receipt", receipt.to_json())
}

// The Journal proves the event identity, not when the owner observed it.
// Record the owner clock when the exact intent ACK is observed. Its new
// deadline cannot be used until that observation is itself durable.
pub(super) fn observe_extension_deadline(rt: &mut Runtime) -> Result<u64> {
    let now = contract_now_ms(rt);
    if rt.core().capital().confirmed_grant().is_some()
        && rt.core().grant_expiry_deadline_ms().is_some_and(|deadline| now >= deadline)
    {
        retire_expired_desk_workers(rt, now);
        if !rt.core().capital().grant_expired() {
            return Err(invalid("GRANT_EXPIRY_UNRECORDED"));
        }
    }
    Ok(now)
}

pub(super) fn acknowledged(rt: &mut Runtime, released: &[DomainEvent]) {
    if rt.capital_owner.is_none() {
        return;
    }
    if let Some((epoch, sequence, id)) = rt.core().pending_capital_ack_target() {
        let event = released.iter().find(|event| {
            event.stream_epoch == epoch && event.sequence == sequence && event.event_id == id
        });
        if let Some(event) = event {
            let extension = rt.core().pending_capital_receipt()
                .is_some_and(|receipt| receipt.effect.get("grant_extension").is_some());
            let result = if extension {
                let Ok(now) = observe_extension_deadline(rt) else {
                    // An unrecorded closure keeps the original session and risk fence.
                    rt.backpressure = true;
                    rt.gateway.set_capital_risk_blocked(true);
                    return;
                };
                if event.payload.str_field("schema") == Ok("myrmeon-grant-extension/3") {
                    let mono = rt.authority.now();
                    let logical = rt.visible_time(&mono, None);
                    let result = rt.core_mut().ack_grant_extension_intent(
                        epoch, sequence, id, now, &logical, &mono,
                    );
                    if let Ok(None) = result {
                        // The proof is ordered behind all intervening events. Keep the
                        // original receipt and caller pinned until its own ACK arrives.
                        flush_core_events(rt);
                    }
                    result
                } else {
                    rt.core_mut().ack_capital_command(epoch, sequence, id)
                }
            } else if rt.capital_owner.as_ref().is_some_and(|owner|
                owner.deferred_revoke.is_none()
                    && owner.pending_activation.as_ref().and_then(|a| a.handoff) == Some(id))
            {
                // This event has no credits to release. Never recreate the
                // exemption on replay or for a different pending receipt.
                rt.gateway.invalidate_independent_spot();
                let ack = rt.domains.core_mut(&rt.risk_domain).expect("installed economic lane")
                    .ack_capital_command(epoch, sequence, id);
                if !matches!(&ack, Ok(Some(receipt)) if receipt.event_id == id) {
                    rt.gateway.invalidate_placement_proofs();
                }
                ack
            } else {
                rt.core_mut().ack_capital_command(epoch, sequence, id)
            };
            match result {
                Ok(Some(receipt)) => {
                    #[cfg(all(feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
                    super::spot_receipts::capital_acknowledged(rt, event, &receipt);
                    if event.payload.get("effect").and_then(|e| e.get("net_inflow_by_strategy")).is_some() {
                        super::protection::loss::capital_acknowledged(rt, event);
                    }
                    let owner = rt.capital_owner.as_mut().expect("enabled owner");
                    let session = owner.pending_session.take();
                    let activated = owner.pending_activation.take().map(|a| (a.strategy, a.released));
                    let deferred_revoke = owner.deferred_revoke.take();
                    // Even a simultaneous revoke or expiry must preserve the route for evidence.
                    if let Some(contract) = activated.as_ref().and_then(|(id,_)| rt.core().capital().contract(id)).cloned() {
                        retire_predecessors(rt, &contract.strategy);
                        if let Err(error) = publish_symbol(rt, &contract) {
                            rt.backpressure = true;
                            rt.gateway.set_capital_risk_blocked(true);
                            rt.diagnostics.append(rt.config.status_file.with_extension("install-errors.log"),
                                &protocol::error_message("TICKET_REGISTRATION_FAILED", &error.to_string()));
                            if let Some(sid) = session { send_error(rt, sid, error); }
                            // Route installation and revocation are distinct operations. The
                            // activation is already durable. Journal the waiting revoke while
                            // keeping backpressure and the gateway fence in force.
                            if let Some(revoke) = deferred_revoke {
                                dispatch_verified(rt, revoke);
                            }
                            return;
                        }
                    }
                    if let Some(revoke) = deferred_revoke {
                        dispatch_verified(rt, revoke);
                    } else if let Some((id, released)) = activated {
                        // ACK makes the receipt durable even if STOP or a new
                        // authority generation overtook the launch request.
                        let permitted = rt.core().capital().confirmed_grant().is_some_and(|grant|
                            grant.desk_source.is_none() || released && sends_open(rt) && rt.send_control == "AUTHORIZED"
                                && event.auth_generation == rt.core().auth_generation()
                                && event.auth_generation == rt.gateway.auth_generation()
                                && !rt.gateway.is_strategy_stopped(&id)
                                && !rt.stopped_strategies.contains(&id)
                                && !rt.durable_fences.contains_key(&id)
                                && rt.capital_owner.as_ref().is_some_and(|owner| !owner.risk_blocked
                                    && owner.credential_binding == Some(grant.credential_binding)));
                        if let Some(contract) =
                            rt.core().capital().active_contract(&id, contract_now_ms(rt)).filter(|_| permitted).cloned()
                        {
                            rt.capital_owner.as_mut().expect("owner").expired_ticket.remove(&id);
                            let registration = contract.definition.get("personal_symbol_v1").is_some();
                            // The original market also needs a first account proof. Never spend
                            // a one-shot decision on startup or loosen the registration barrier.
                            let wait = rt.config.personal_books() && contract.execution_id.is_some()
                                && rt.protection.pending_account_proof(rt)
                                && !(rt.config.product != Product::Perpetual && contract.definition
                                    .get("program").and_then(|p| p.get("rules")).and_then(Json::as_array)
                                    .and_then(|rules| rules.first()).and_then(|r| r.get("action"))
                                    .is_some_and(|a| a.str_field("side") == Ok("SELL")));
                            if registration || wait {
                                rt.gateway.close_capital_lease(&id);
                                rt.capital_owner.as_mut().expect("owner").waiting_ticket.insert(id, (contract.config_digest, released));
                            } else {
                                rt.capital_owner.as_mut().expect("owner").waiting_ticket.remove(&id);
                                launch_and_log(rt, &contract, released && sends_open(rt), true);
                            }
                        }
                    }
                    if let Some(session) = session {
                        send_to_id(&rt.sessions, session, &durable_json(&receipt));
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    rt.backpressure = true;
                    rt.gateway.set_capital_risk_blocked(true);
                    rt.diagnostics.append(
                        rt.config.status_file.with_extension("install-errors.log"),
                        &protocol::error_message("CAPITAL_ACK_INSTALL_FAILED", &error.to_string()),
                    );
                }
            }
        }
    }
    if !super::defer_placements(rt) { release_sends(rt); }
}

pub(super) fn release_sends(rt: &mut Runtime) {
    let durable = rt.journal.durable_prefix();
    let Some(owner) = rt.capital_owner.as_mut() else { return };
    let ready: Vec<_> = owner
        .pending_sends
        .iter()
        .filter(|(_, pending)| pending.sequence <= durable)
        .map(|(strategy, _)| strategy.clone())
        .collect();
    for strategy in ready {
        let pending = rt
            .capital_owner
            .as_mut()
            .expect("enabled owner")
            .pending_sends
            .remove(&strategy)
            .expect("pending send");
        let follows = pending.fence.as_ref().is_some_and(|f| f.follows_hold()
            && f.leased_source().is_some_and(|(sid, lease)| lease == pending.lease
                && placement_lease(rt, &strategy, sid) == Some(lease)));
        if !sends_open(rt) || rt.core().capital().active_contract(&strategy, contract_now_ms(rt)).is_none()
            || rt.capital_owner.as_ref().is_none_or(|owner| owner.deferred_revoke.is_some() || owner.risk_blocked && !follows)
        {
            // Keep the existing gateway handoff and its definitive not-sent evidence.
            rt.gateway.close_capital_lease(&strategy);
        }
        let now = rt.authority.now().ticks_ns;
        release_placement(rt, &pending.order, pending.ticket, now, Some(pending.lease), pending.fence);
        flush_core_events(rt);
    }
}

fn recovered_single(rt: &Runtime, contract: &CapitalContract) -> Option<DecisionReceipt> {
    let execution = contract.execution_id.as_deref()?;
    if let Some(receipt) = rt
        .core()
        .capital()
        .execution_consumed_by(execution)
        .and_then(|key| rt.core().decision(key))
        .map(|record| record.receipt.clone())
    {
        return Some(receipt);
    }
    let manifest = contract_manifest(contract).ok()?;
    let receipt = rt
        .core()
        .worker_decision_history(&contract.strategy, &manifest.strategy_version)
        .find(|record| {
            record
                .original_proposal
                .as_ref()
                .is_some_and(|proposal| proposal.actions.iter().any(Action::is_placement))
        })
        .map(|record| record.receipt.clone());
    receipt
}

fn contract_manifest(contract: &CapitalContract) -> Result<StrategyManifest> {
    StrategyManifest::from_json(
        contract
            .definition
            .get("manifest")
            .ok_or_else(|| invalid("CAPITAL_MANIFEST_REQUIRED"))?,
    )
}

fn lease_id(contract: &CapitalContract) -> Digest {
    Digest::of_json(
        &Json::object()
            .set("book", Json::str(contract.strategy.as_str()))
            .set("contract", Json::str(&contract.contract_id))
            .set("generation", Json::int(contract.generation as i64))
            .set("configuration", Json::str(contract.config_digest.hex())),
    )
}

pub(super) fn restore_workers(rt: &mut Runtime) {
    if rt.capital_owner.is_some() && rt.restore.epoch > 1 && !rt.scoped_stops.invalid {
        let ids: Vec<_> = rt.stopped_strategies.iter().cloned().collect();
        for id in ids { retire_predecessors(rt, &id); }
    }
    restart::restore(rt);
}

#[cfg(test)]
thread_local! {
    pub(super) static WORKER_LAUNCH_ATTEMPTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn launch_and_log(
    rt: &mut Runtime,
    contract: &CapitalContract,
    restart_release: bool,
    resume_allowed: bool,
) {
    #[cfg(test)]
    WORKER_LAUNCH_ATTEMPTS.with(|count| count.set(count.get() + 1));
    if let Err(error) = launch(rt, contract, restart_release, resume_allowed) {
        rt.diagnostics.append(
            rt.config.status_file.with_extension("install-errors.log"),
            &protocol::error_message("CAPITAL_WORKER_START_FAILED", &error.to_string()),
        );
    }
}

fn launch(
    rt: &mut Runtime,
    contract: &CapitalContract,
    restart_release: bool,
    resume_allowed: bool,
) -> Result<()> {
    let strategy = &contract.strategy;
    let lease = lease_id(contract);
    let manifest = contract_manifest(contract)?;
    let callback_root = if contract.definition.get("desk_limits_v2").is_some() {
        let program = Program::from_json(jsonutil::object(&contract.definition, "program")?)?;
        program.custom().filter(|spec| spec.external()).map(|spec| {
            rt.config.status_file.with_file_name("callbacks").join(spec.digest.hex())
        })
    } else { None };
    let ordered = crate::worker::paper_recovery_policy(&manifest) == "CANDLE_CPU_ASYNC_ADOPTION";
    if rt.stopped_strategies.contains(strategy) {
        return Err(invalid("CAPITAL_WORKER_STRATEGY_STOPPED"));
    }
    let execution_authorization = ExecutionAuthorization::new(
        lease.hex(),
        strategy.clone(),
        manifest.strategy_version,
        contract.manifest_digest,
        rt.config.order_deadline_ns,
        rt.core().auth_generation(),
    )?;
    rt.gateway.close_capital_lease(strategy);
    rt.gateway.authorize_strategy(strategy.as_str());
    let instrument = InstrumentId::new(contract.definition.str_field("instrument")?)?;
    if resume_allowed && rt.config.product == Product::PredictionClaim {
        if let Some(row) = rt.core().personal_markets().get(&instrument).cloned() {
            let key = Digest::of_json(&Json::array(vec![Json::str(instrument.as_str()), row.clone()]));
            personal_market::subscribe(rt, &instrument, &row, key)?;
        }
    }
    let authorization = StrategyDomainAuthorization {
        strategy: strategy.clone(),
        products: BTreeSet::from([rt.config.product]),
        instruments: BTreeSet::from([instrument]),
        can_trade: true,
    };
    if rt
        .domains
        .authorization(&rt.risk_domain, strategy)
        .is_none()
    {
        rt.domains
            .install_strategy_authorization(&rt.risk_domain, authorization)?;
    } else if rt.domains.authorization(&rt.risk_domain, strategy) != Some(&authorization) {
        return Err(invalid("CAPITAL_STABLE_BOOK_ROUTE_MISMATCH"));
    }
    let receipt = recovered_single(rt, contract);
    if contract.definition.get("personal_symbol_v1").is_some() && receipt.is_none() && resume_allowed {
        subscribe_symbol(rt,contract)?;
    }
    let owner = rt.capital_owner.as_mut().expect("enabled owner");
    let mut old_child = None;
    if restart_release { owner.restarts.remove(strategy); }
    if let Some(old) = owner.workers.remove(strategy) {
        if old.authorization.manifest_digest != contract.manifest_digest {
            rt.worker_inputs
                .remove(&(strategy.clone(), old.authorization.manifest_digest));
            rt.durable_workers.retain(|key, _| {
                key.strategy != strategy.as_str()
                    || key.manifest != old.authorization.manifest_digest.hex()
            });
            rt.durable_fences.remove(strategy);
        }
        old_child = old.child;
    }
    owner.offline.remove(strategy);
    if rt.durable_fences.get(strategy) == Some(&"CAPITAL_ORDERED_CROSS_SERVICE_PROOF_REQUIRED") {
        rt.durable_fences.remove(strategy);
    }
    if let Some(id) = rt.worker_by_strategy.remove(strategy) {
        if let Some(session) = rt.sessions.get_mut(&id) {
            let _ = session
                .writer
                .close_with_reason("CAPITAL_CONTRACT_SUPERSEDED");
        }
    }
    let mut token = [0_u8; 32];
    getrandom::fill(&mut token).map_err(|_| invalid("CAPITAL_WORKER_ENTROPY_UNAVAILABLE"))?;
    let ticket = myrmeon_core::sha256::hex(&token);
    let worker = Worker {
        callback_root: callback_root.clone(),
        lease,
        send_lease: Digest::of(ticket.as_bytes()),
        authorization: execution_authorization,
        ticket: ticket.clone(),
        child: None,
        ready: None,
        ready_input: None,
        single: contract.kind == CapitalContractKind::SingleExecution,
        paper_qty: if rt.config.mode == Mode::Paper && contract.kind == CapitalContractKind::SingleExecution {
            Some(paper_single_target(jsonutil::object(&contract.definition, "program")?, contract.program_digest)?)
        } else { None },
        receipt,
        restart_release,
        resume_allowed,
        ordered,
        ordered_ready: false,
        recovery: None,
        error: None,
    };
    if worker.single && worker.receipt.is_some() {
        owner.workers.insert(strategy.clone(), worker);
        if let Some(child) = old_child {
            reap(child);
        }
        return Ok(());
    }
    owner.workers.insert(strategy.clone(), worker);
    let tx = owner.tx.clone();
    let id = strategy.clone();
    let root = worker_root(&rt.config, lease);
    let worker_path = root.join("worker.json");
    let instrument = contract.definition.str_field("instrument")?;
    let worker_cfg = Json::object()
        .set("service_addr", Json::str(&owner.addr))
        .set("token", Json::str(&rt.config.token))
        .set(
            "boot_file",
            Json::str(rt.config.boot_file.to_string_lossy()),
        )
        .set("strategy_id", Json::str(id.as_str()))
        .set("venue", Json::str(&rt.config.venue_name))
        .set("instrument", Json::str(instrument))
        .set("product", Json::str(rt.config.product.as_str()))
        .set("logical_run", Json::str(&rt.config.logical_run))
        .set("mode", Json::str(rt.config.mode.as_str()))
        .set(
            "manifest",
            contract
                .definition
                .get("manifest")
                .cloned()
                .ok_or_else(|| invalid("CAPITAL_MANIFEST_REQUIRED"))?,
        )
        .set(
            "program",
            contract
                .definition
                .get("program")
                .cloned()
                .ok_or_else(|| invalid("CAPITAL_PROGRAM_REQUIRED"))?,
        )
        .set(
            "state_path",
            Json::str(
                root.join(if ordered {
                    crate::worker_checkpoint::MANAGED_PRIVATE_STATE_FILE
                } else {
                    "worker.json.state"
                })
                .to_string_lossy(),
            ),
        )
        .set(
            "log_path",
            Json::str(root.join("worker.log").to_string_lossy()),
        )
        .set(
            "ready_file",
            Json::str(root.join("worker.ready").to_string_lossy()),
        );
    #[cfg(all(test, feature = "capital-controlled-fixtures", feature = "client-range-fixtures"))]
    let worker_cfg = if let Some(approval) = &owner.cold_sale {
        worker_cfg.set("reinitialize_approval", Json::str(approval.reset_ref(contract)?))
    } else { worker_cfg };
    thread::spawn(move || {
        if let Some(mut child) = old_child {
            let _ = child.kill();
            let _ = child.wait();
        }
        let child = jsonutil::save_durable(&worker_path, &worker_cfg)
            .map_err(|error| std::io::Error::other(error.to_string()))
            .and_then(|_| lifecycle::spawn_worker_with_profile(&worker_path, &ticket, callback_root.as_deref()));
        if let Err(error) = tx.send(Event::CapitalWorkerLaunched(id, ticket, child)) {
            if let Event::CapitalWorkerLaunched(_, _, Ok(child)) = error.0 {
                reap(child);
            }
        }
    });
    Ok(())
}

pub(super) fn launched(
    rt: &mut Runtime,
    id: StrategyId,
    ticket: String,
    child: std::io::Result<Child>,
) {
    let worker = rt
        .capital_owner
        .as_mut()
        .and_then(|owner| owner.workers.get_mut(&id))
        .filter(|worker| worker.ticket == ticket);
    match (worker, child) {
        (Some(worker), Ok(child)) => {
            worker.child = Some(child);
        }
        (Some(worker), Err(_)) => {
            worker.error = Some("CAPITAL_WORKER_START_FAILED");
        }
        (None, Ok(child)) => reap(child),
        (None, Err(_)) => {}
    }
}

// Keep historical contracts and order ownership. A spent Worker is no
// longer a live dispatch participant, even if it exited without a final frame.
// Only for a generation whose writer authority was already closed.
// These two Core observations change no balances or shared grant. Keep
// exact-cut proofs strict. Failure still retires every outstanding review.
fn record_closed_generation(rt: &mut Runtime, observe: impl FnOnce(&mut EconomicCore) -> Result<bool>) -> Result<bool> {
    rt.gateway.invalidate_independent_spot();
    let result = observe(rt.domains.core_mut(&rt.risk_domain).expect("installed economic lane"));
    if result.is_err() { rt.gateway.invalidate_placement_proofs(); }
    result
}

pub(super) fn retire_expired_desk_workers(rt: &mut Runtime, now: u64) {
    let Some(owner) = rt.capital_owner.as_ref() else { return; };
    let capital = rt.core().capital();
    let Some(grant) = capital.grant() else { return; };
    let due = !grant.revoked && !capital.grant_expired()
        && rt.core().grant_expiry_deadline_ms().is_some_and(|deadline| now >= deadline);
    // Only an extension leaves the old grant and contracts in force while
    // pending. Its due closure is an existing obligation. Preserve it behind
    // the extension in the outbox or deferred queue even under backpressure.
    // Closing a generation consumes no cash and needs no venue history.
    // A scoped recovery has the local ledger and may retain unknown orders.
    let record = (rt.economic_restore_complete || rt.restore.personal_review_ready
        || restart::any(rt)) && match rt.core().pending_capital_receipt() {
        Some(pending) => pending.effect.get("grant_extension").is_some()
            && (due || !journal_admission_blocked(rt)),
        None => !journal_admission_blocked(rt),
    };

    // The gateway must close even while a previous handoff is draining or
    // journaling is blocked. Never release the outstanding order's funds here.
    let expired: Vec<_> = capital.contracts().filter(|c| {
        let id = &c.strategy;
        let worker = owner.workers.contains_key(id) || owner.offline.contains_key(id)
            || owner.pending_sends.contains_key(id) || owner.waiting_ticket.contains_key(id);
        due || (c.expires_at_ms <= now && (worker || record && capital.confirmed_contract(id).is_some())
            || worker && record && capital.confirmed_contract(id).is_none())
    }).map(|c| c.strategy.clone()).collect();
    if expired.is_empty() && !due { return; }
    if due {
        rt.capital_owner.as_mut().expect("enabled owner").preflights.clear();
    }
    for id in &expired {
        rt.gateway.close_capital_lease(id);
        stopped(rt, id);
        let owner = rt.capital_owner.as_mut().expect("enabled owner");
        owner.workers.remove(id);
        owner.waiting_ticket.remove(id);
        if let Some(sid) = rt.worker_by_strategy.remove(id) {
            if let Some(mut session) = rt.sessions.remove(&sid) {
                let _ = session.writer.close_with_reason("CAPITAL_AUTHORITY_CLOSED");
            }
        }
    }
    if !record { return; }
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let mut changed = false;
    let observe = (|| -> Result<()> {
        for id in &expired {
            changed |= record_closed_generation(rt, |core| core.observe_desk_expiry(id, now, &logical, &mono))?;
        }
        if due {
            changed |= rt.core_mut().observe_grant_expiry(now, &logical, &mono)?;
        }
        Ok(())
    })();
    if let Err(error) = observe {
        rt.backpressure = true;
        rt.gateway.set_capital_risk_blocked(true);
        rt.diagnostics.append(rt.config.status_file.with_extension("management.log"),
            &protocol::error_message("CAPITAL_EXPIRY_FAILED", &error.to_string()));
    }
    if changed { flush_core_events(rt); }
}

// A scoped STOP closes the gateway first. The durable stop log bridges
// crashes before the journaled close. Replay never reads that file to
// reconstruct an earlier order. A bare tag or PAPER pause has no target.
fn record_ended_contracts(rt: &mut Runtime) {
    if rt.scoped_stops.ends.is_empty() || rt.scoped_stops.invalid
        || rt.core().pending_capital_receipt().is_some() || journal_admission_blocked(rt)
    { return; }
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    for (owner, (target, command)) in std::mem::take(&mut rt.scoped_stops.ends) {
        if !rt.stopped_strategies.contains(&owner) || capital_stop_target(rt, &owner) != Some(target) {
            continue;
        }
        let Some(contract) = rt.core().capital().confirmed_contract(&owner) else { continue };
        let digest = Digest::of_json(&contract.to_json());
        match record_closed_generation(rt, |core| core.observe_contract_end(&owner, digest, command, &logical, &mono)) {
            Ok(true) => flush_core_events(rt),
            Ok(false) => {}
            Err(error) => {
                rt.scoped_stops.ends.insert(owner, (target, command));
                rt.diagnostics.append(rt.config.status_file.with_extension("management.log"),
                    &protocol::error_message("CONTRACT_END_PENDING", &error.to_string()));
            }
        }
    }
}

pub(super) fn maintenance(rt: &mut Runtime) {
    if rt.capital_owner.is_none() {
        return;
    }
    record_ended_contracts(rt);
    expire_usd_m_wallet_scope(rt);
    let now = contract_now_ms(rt);
    retire_expired_desk_workers(rt, now);
    if rt.capital_owner.as_ref().is_some_and(|o| !o.waiting_ticket.is_empty()) {
        let expired: Vec<_> = rt.capital_owner.as_ref().unwrap().waiting_ticket.iter()
            .filter(|(id, (digest,_))| rt.core().capital().contract(id)
                .is_some_and(|c| c.config_digest == *digest && now >= c.expires_at_ms))
            .map(|(id,(digest,_))| (id.clone(),*digest)).collect();
        let owner = rt.capital_owner.as_mut().unwrap();
        for (id,digest) in expired {
            owner.waiting_ticket.remove(&id);
            owner.expired_ticket.insert(id,digest);
        }
    }
    if rt.capital_owner.as_ref().is_some_and(|o|!o.waiting_ticket.is_empty())
        // A restored Worker must establish readiness before the original
        // restart gate can release a send lease. Never wait on our own lease.
        && management_ready(rt) && rt.protection.restart_matched(rt) {
        for (id, (digest, released)) in std::mem::take(&mut rt.capital_owner.as_mut().expect("owner").waiting_ticket) {
            if let Some(c) = rt.core().capital().active_contract(&id, contract_now_ms(rt)).filter(|c| c.config_digest == digest).cloned() {
                if rt.stopped_strategies.contains(&id) || rt.gateway.identity_conflicted(&id)
                    || rt.durable_fences.contains_key(&id) { continue; }
                launch_and_log(rt, &c, released && sends_open(rt), true);
            }
        }
    }
    let owner = rt.capital_owner.as_mut().expect("enabled owner");
    for (id, worker) in &mut owner.workers {
        if !worker.ordered
            && worker
                .child
                .as_mut()
                .is_some_and(|child| child.try_wait().ok().flatten().is_some())
        {
            worker.child = None;
            if worker.ready.is_some() { restart::retire(&rt.config, worker.lease); }
            worker.ready = None;
            worker.error = Some("CAPITAL_WORKER_EXITED");
            if !worker.single || worker.receipt.is_none() {
                rt.gateway.close_capital_lease(id);
            }
        }
    }
    poll_ordered_workers(rt);
    restart::poll(rt);
    schedule_usdm_funding(rt);
}

pub(super) fn managed(rt: &Runtime, strategy: &StrategyId) -> bool {
    rt.capital_owner.is_some() && rt.core().capital().contract(strategy).is_some()
}

pub(super) fn requires_dispatch_release(rt: &Runtime) -> bool {
    rt.capital_owner.is_some() && (rt.restore.epoch > 1 || rt.config.product == Product::Perpetual)
}

pub(super) fn drain_pending(rt: &Runtime) -> bool {
    rt.capital_owner.as_ref().is_some_and(|owner| owner.usdm_funding_in_flight
        || owner.verification_busy() || owner.pending_session.is_some() || owner.deferred_revoke.is_some()
        || !owner.pending_sends.is_empty() || !owner.isolated.is_empty())
}

fn schedule_usdm_funding(rt: &mut Runtime) {
    if rt.shutdown.active() { return; }
    let Some(owner) = rt.capital_owner.as_ref() else { return };
    let Some(transport) = owner.usdm_transport.as_ref() else { return };
    if owner.usdm_funding_in_flight || !owner.venue_funding_verified || Instant::now() < owner.next_usdm_funding_poll
        || !rt.economic_restore_complete || journal_admission_blocked(rt) || rt.core().pending_capital_receipt().is_some()
    { return; }
    let Some((from, through)) = rt.core().usdm_funding_window(now_ms()) else { return };
    let economic_sequence = rt.core().usdm_funding_economic_sequence();
    let transport = Arc::clone(transport);
    let owner = rt.capital_owner.as_mut().expect("enabled USD-M owner");
    owner.usdm_funding_in_flight = true;
    let period = if cfg!(feature = "capital-controlled-fixtures") && rt.config.mode == Mode::LiveControlled {
        Duration::from_secs(1)
    } else { Duration::from_secs(300) };
    owner.next_usdm_funding_poll = Instant::now() + period;
    let tx = owner.tx.clone();
    thread::spawn(move || {
        let _ = tx.send(Event::CapitalUsdMFunding(economic_sequence, transport.capital_usdm_funding(from, through)));
    });
}

pub(super) fn usd_m_funding_result(rt: &mut Runtime, economic_sequence: u64, evidence: Result<Json>) {
    let Some(owner) = rt.capital_owner.as_mut() else { return };
    owner.usdm_funding_in_flight = false;
    if !owner.venue_funding_verified || journal_admission_blocked(rt) {
        if rt.shutdown.active() { rt.shutdown.delivery.reject(); }
        return;
    }
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    match evidence.and_then(|window| rt.core_mut().observe_usdm_funding_window(economic_sequence, window, &logical, &mono)) {
        Ok(()) => {
            flush_core_events(rt);
        }
        Err(error) => {
            if rt.shutdown.active() { rt.shutdown.delivery.reject(); }
            rt.diagnostics.append(rt.config.status_file.with_extension("management.log"), &Json::object()
                .set("type", Json::str("CAPITAL_USDM_FUNDING_DEFERRED"))
                .set("reason", Json::str(error.to_string())));
        }
    }
}

fn inventory_exit_quotes(rt: &Runtime) -> (BTreeMap<InstrumentId, Price>, BTreeMap<InstrumentId, Price>) {
    let now = Instant::now();
    let mono = rt.authority.now().ticks_ns;
    rt.execution_books.iter().filter_map(|(instrument, book)| {
        let (session, deadline) = rt.execution_book_sources.get(instrument)?;
        let reader = rt.sessions.get(session)?;
        let bid = book.bids.first()?.price;
        let ask = book.asks.first()?.price;
        if now >= *deadline || reader.role != PeerRole::Reader
            || !bid.is_positive() || bid >= ask || rt.risk_time(&book.cut_ref, mono).is_none()
        {
            return None;
        }
        #[cfg(feature="interval")]
        if reader.reader_closed.load(Ordering::Acquire) { return None; }
        Some(((instrument.clone(), bid), (instrument.clone(), ask)))
    }).unzip()
}

pub(super) fn install_allowed(
    rt: &Runtime,
    strategy: &StrategyId,
    msg: &Json,
    manifest: &StrategyManifest,
) -> bool {
    let Some(worker) = rt
        .capital_owner
        .as_ref()
        .and_then(|owner| owner.workers.get(strategy))
    else {
        return false;
    };
    let Some(contract) = rt.core().capital().contract(strategy) else {
        return false;
    };
    worker.ready.is_none()
        && (!worker.ordered
            || rt.worker_by_strategy.get(strategy).is_none()
                && (!worker.ordered_ready
                    || worker.recovery.as_ref().is_some_and(|state|
                        matches!(state.phase, RecoveryPhase::Launching))))
        && worker.lease == lease_id(contract)
        && msg.str_field("management_ticket") == Ok(worker.ticket.as_str())
        && msg.str_field("mode") == Ok(rt.config.mode.as_str())
        && msg.str_field("logical_run") == Ok(rt.config.logical_run.as_str())
        && msg.str_field("execution_instrument") == contract.definition.str_field("instrument")
        && manifest.digest() == contract.manifest_digest
        && msg
            .get("program")
            .is_some_and(|program| Digest::of_json(program) == contract.program_digest)
}

pub(super) fn execution_authorization(
    rt: &Runtime,
    id: &StrategyId,
) -> Option<ExecutionAuthorization> {
    let mut authorization = rt
        .capital_owner
        .as_ref()?
        .workers
        .get(id)?
        .authorization
        .clone();
    authorization.auth_generation = rt.core().auth_generation();
    Some(authorization)
}

pub(super) fn ready(rt: &mut Runtime, sid: u64, msg: &Json) -> bool {
    let Some(session) = rt.sessions.get(&sid) else {
        return false;
    };
    let Some(strategy) = session.strategy.clone() else {
        return false;
    };
    let Some(contract) = rt.core().capital().contract(&strategy) else {
        return false;
    };
    if rt.worker_by_strategy.get(&strategy) != Some(&sid)
        || !restart::ready(rt, &strategy, msg)
        || msg.str_field("manifest_digest") != Ok(contract.manifest_digest.hex().as_str())
        || msg.uint_field::<u64>("generation").ok() != session.installed_auth_generation
        || !matches!(
            msg.str_field("outcome"),
            Ok("EQUIVALENT_RESTORE" | "APPROVED_REINITIALIZATION")
        )
    {
        return false;
    }
    let expected_lease = lease_id(contract);
    if let Some(phase) = rt
        .capital_owner
        .as_ref()
        .and_then(|owner| owner.workers.get(&strategy))
        .and_then(|worker| worker.recovery.as_ref())
        .map(|recovery| recovery.phase)
    {
        let RecoveryPhase::Replaying {
            input_head,
            accepted,
        } = phase
        else {
            return false;
        };
        if !may_recover_ordered(rt, &strategy)
            || msg.str_field("outcome") != Ok("EQUIVALENT_RESTORE")
            || !lifecycle::same_ready_proof(rt, sid, msg, input_head, accepted)
        {
            block_ordered_recovery(rt, &strategy, "CAPITAL_ORDERED_RESTORE_PROOF_REJECTED");
            return false;
        }
        let head = match lifecycle::queue_recovery_barrier(rt, sid, accepted) {
            Ok(head) => head,
            Err(reason) => {
                block_ordered_recovery(rt, &strategy, reason);
                return false;
            }
        };
        let recovery = rt
            .capital_owner
            .as_mut()
            .and_then(|owner| owner.workers.get_mut(&strategy))
            .and_then(|worker| worker.recovery.as_mut())
            .expect("verified replacement phase");
        recovery.phase = RecoveryPhase::Draining {
            input_head: head,
            accepted,
        };
        return true;
    }
    let Some(worker) = rt
        .capital_owner
        .as_mut()
        .and_then(|owner| owner.workers.get_mut(&strategy))
    else {
        return false;
    };
    if worker.lease != expected_lease || worker.ready.is_some() {
        return false;
    }
    worker.attach_input(sid, session.reader_closed.clone());
    worker.ordered_ready = worker.ordered;
    open_lease(rt, &strategy);
    true
}

pub(super) fn caught_up(rt: &mut Runtime, sid: u64, msg: &Json) -> bool {
    let Some(id) = rt
        .sessions
        .get(&sid)
        .and_then(|session| session.strategy.clone())
    else {
        return false;
    };
    if rt.worker_by_strategy.get(&id) != Some(&sid) {
        return false;
    }
    let Some(RecoveryPhase::Draining {
        input_head,
        accepted,
    }) = rt
        .capital_owner
        .as_ref()
        .and_then(|owner| owner.workers.get(&id))
        .and_then(|worker| worker.recovery.as_ref())
        .map(|recovery| recovery.phase)
    else {
        return false;
    };
    let state_digest = msg
        .str_field("state_digest")
        .ok()
        .and_then(|value| Digest::parse_hex(value).ok());
    if !may_recover_ordered(rt, &id)
        || !lifecycle::same_ready_proof(rt, sid, msg, input_head, accepted)
        || state_digest.is_none()
    {
        block_ordered_recovery(rt, &id, "CAPITAL_ORDERED_CATCH_UP_PROOF_REJECTED");
        return false;
    }
    let worker = rt
        .capital_owner
        .as_mut()
        .and_then(|owner| owner.workers.get_mut(&id))
        .expect("verified replacement");
    worker.attach_input(sid, rt.sessions[&sid].reader_closed.clone());
    worker
        .recovery
        .as_mut()
        .expect("verified replacement phase")
        .phase = RecoveryPhase::Recovered;
    open_lease(rt, &id);
    write_fault(
        rt,
        rt.faults
            .observe(
                "WORKER",
                "CAPITAL_ORDERED_WORKER",
                "PROGRESS_CONFIRMED",
                "EQUIVALENT_WORKER_CAUGHT_UP",
            )
            .set(
                "evidence",
                Json::object()
                    .set("strategy_id", Json::str(id.as_str()))
                    .set("worker_session", Json::int(sid as i64))
                    .set("input_cursor", Json::int(input_head as i64))
                    .set("accepted_cursor", Json::int(accepted as i64))
                    .set(
                        "state_digest",
                        Json::str(state_digest.expect("verified catch-up state").hex()),
                    ),
            ),
    );
    true
}

fn open_lease(rt: &Runtime, strategy: &StrategyId) {
    if !sends_open(rt) || rt.durable_fences.contains_key(strategy) {
        return;
    }
    let Some(contract) = rt.core().capital().active_contract(strategy, contract_now_ms(rt)) else {
        return;
    };
    let Some(grant) = rt.core().capital().grant() else {
        return;
    };
    let Some(owner) = rt
        .capital_owner
        .as_ref()
        .filter(|owner| wallet_scope_valid(owner) && owner.deferred_revoke.is_none())
    else {
        return;
    };
    let Some(worker) = owner.workers.get(strategy) else {
        return;
    };
    let Some(session) = worker.ready.and_then(|sid| rt.sessions.get(&sid)) else {
        return;
    };
    if !worker.ready_input.as_ref().is_some_and(|input| Arc::ptr_eq(input, &session.reader_closed))
        || !worker.restart_release
        || !worker.resume_allowed
        || worker.error.is_some()
        || (rt.restore.epoch > 1 && session.ready_generation != Some(rt.core().auth_generation()))
    {
        return;
    }
    let expiry = grant.expires_at_ms.map_or(contract.expires_at_ms, |end| end.min(contract.expires_at_ms));
    let expires_at_ns = i64::try_from(expiry)
        .ok()
        .and_then(|expiry| expiry.checked_mul(1_000_000));
    if let Some(mut expiry) = expires_at_ns {
        let qualification = owner.usdm_scope;
        if let Some(scope) = qualification {
            expiry = expiry.min(scope.utc_ns);
        }
        rt.gateway
            .bind_worker_lease(strategy, worker.send_lease, expiry, qualification.map(|scope| scope.at),
                (!worker.single).then(|| (session.id, session.reader_closed.clone())));
        if session.writer.shared.restart_input.get().is_some()
            && rt.gateway.capital_lease_active(strategy)
            && !restart::record(rt, contract, session.id) {
            rt.gateway.close_capital_lease(strategy);
        }
    }
}

pub(super) fn recovery_authorized(
    rt: &mut Runtime,
    strategy: &StrategyId,
    generation_changed: bool,
) {
    let generation = rt.core().auth_generation();
    let Some(owner) = rt.capital_owner.as_mut() else {
        return;
    };
    if generation_changed {
        let previous = generation.checked_sub(1);
        for (id, worker) in &owner.workers {
            if owner.restarts.contains_key(id) {continue;}
            let Some(sid) = worker.ready.filter(|sid| rt.worker_by_strategy.get(id) == Some(sid)) else {
                continue;
            };
            if let Some(session) = rt.sessions.get_mut(&sid) {
                if session.ready_generation.is_some() && session.ready_generation == previous {
                    session.ready_generation = Some(generation);
                }
            }
        }
    }
    if let Some(worker) = owner.workers.get_mut(strategy) {
        worker.restart_release = true;
        open_lease(rt, strategy);
    }
}

pub(super) fn recovery_worker_ready(rt: &Runtime, strategy: &StrategyId) {
    if rt.capital_owner.is_some() {
        open_lease(rt, strategy);
    }
}

pub(super) fn placement_lease(rt: &Runtime, strategy: &StrategyId, sid: u64) -> Option<Digest> {
    let owner = rt.capital_owner.as_ref()?;
    if owner.restarts.contains_key(strategy) && !restart::allowed(rt, strategy) { return None; }
    if owner.risk_blocked && !independent_worker(rt, strategy) {
        return None;
    }
    worker_send_lease(rt, owner, strategy, sid)
}

// A durable drain does not supersede the original Worker lease. Recheck
// the exact installed reservation as well as the aggregate hold proof.
pub(super) fn exit_lease_current(
    rt: &Runtime, order: &myrmeon_core::event::ApprovedOrderRef, sid: u64, lease: Digest,
) -> bool {
    let strategy = &order.strategy_instance;
    placement_lease(rt, strategy, sid) == Some(lease)
        && (!order_isolation::required(rt)
            || independent_worker(rt, strategy)
                && rt.protection.holds_verified(rt, Some(order.client_order_id.as_str())))
}

pub(super) fn independent_worker(rt: &Runtime, strategy: &StrategyId) -> bool {
    scoped_worker(rt, strategy, false)
}

// Only an existing retained review may follow its verified report to a clear
// scope. This path is never used for new admissions or issuing a lease.
pub(super) fn resolved_worker(rt: &Runtime, order: &myrmeon_core::event::ApprovedOrderRef) -> bool {
    scoped_worker(rt, &order.strategy_instance, true)
        && rt.protection.holds_verified(rt, Some(order.client_order_id.as_str()))
}

fn scoped_worker(rt: &Runtime, strategy: &StrategyId, resolved: bool) -> bool {
    let Some(owner) = rt.capital_owner.as_ref() else {return false;};
    let Some(grant) = rt.core().capital().confirmed_grant() else {return false;};
    owner.risk_blocked != resolved && !owner.verifying && owner.deferred_revoke.is_none()
        && owner.credential_binding == Some(grant.credential_binding) && wallet_scope_valid(owner)
        && (sends_open(rt) || restart::allowed(rt, strategy)) && rt.gateway.capital_lease_active(strategy)
        && order_isolation::independent_worker(rt, strategy, resolved)
}

pub(super) fn controlled_spot_binding(rt: &Runtime, binding: Digest) -> bool {
    rt.capital_owner.as_ref().is_some_and(|owner| {
        owner.risk_blocked && !owner.verifying && owner.credential_binding == Some(binding)
            && owner.deferred_revoke.is_none() && wallet_scope_valid(owner)
    })
}

pub(super) fn controlled_spot_lease(
    rt: &Runtime, strategy: &StrategyId, sid: u64, binding: Digest,
) -> Option<Digest> {
    let owner = rt.capital_owner.as_ref()?;
    if !(sends_open(rt) || restart::allowed(rt, strategy)) || !owner.risk_blocked || owner.verifying || owner.credential_binding != Some(binding)
        || rt.core().capital().confirmed_grant()?.credential_binding != binding
    {
        return None;
    }
    worker_send_lease(rt, owner, strategy, sid)
}

fn worker_send_lease(rt: &Runtime, owner: &Owner, strategy: &StrategyId, sid: u64) -> Option<Digest> {
    rt.core().capital().active_contract(strategy, contract_now_ms(rt))?;
    if !wallet_scope_valid(owner)
        || owner.deferred_revoke.is_some()
        || rt.durable_fences.contains_key(strategy)
    {
        return None;
    }
    let worker = owner.workers.get(strategy)?;
    (worker.ready == Some(sid)
        && (worker.single && worker.receipt.is_some()
            || worker.ready_input.as_ref().is_some_and(|closed| !closed.load(std::sync::atomic::Ordering::Acquire)))
        && worker.restart_release
        && worker.resume_allowed
        && worker.error.is_none()
        && (rt.restore.epoch <= 1
            || rt.sessions.get(&sid).is_some_and(|session| {
                session.ready_generation == Some(rt.core().auth_generation())
            })))
    .then_some(worker.send_lease)
}

pub(super) fn refresh_risk_fence(rt: &mut Runtime) {
    refresh_after_report(rt, false, false);
}

pub(super) fn refresh_after_report(rt: &mut Runtime, resolved: bool, entered: bool) {
    #[cfg(feature = "interval")]
    if let Some(pin) = rt.interval_paper.as_ref().filter(|_| rt.config.interval_paper.as_ref()
        .is_some_and(|s| matches!(s.str_field("schema"), Ok("interval-controlled/3" | "interval-live/3")))) {
        if rt.core().capital_domain_uncertain() {
            rt.gateway.fence_series_risk(&pin.strategy,
                rt.pending_series.iter().map(|(_, (order, ..))| order.logical_order_id));
        }
    }
    if rt.capital_owner.is_none() {
        return;
    }
    let blocked = rt.backpressure
        || rt.gateway_disconnected
        || rt.historical_read_pending
        || !rt.economic_restore_complete
        || rt.core().capital_domain_uncertain() || rt.protection.reservations_only();
    {
        let incomplete = !rt.economic_restore_complete && !rt.restore.personal_review_ready;
        #[cfg(all(test, feature = "client-range-fixtures", feature = "capital-controlled-fixtures"))]
        let incomplete = incomplete && !rt.gateway.restricted_only();
        if rt.backpressure || rt.gateway_disconnected || rt.historical_read_pending || incomplete {
            rt.gateway.invalidate_placement_proofs();
        }
    }
    let owner = rt.capital_owner.as_mut().expect("enabled owner");
    if owner.risk_blocked != blocked {
        owner.risk_blocked = blocked;
        if !blocked && resolved && !rt.restore.personal_review_ready
            && matches!(order_isolation::scope(rt), myrmeon_core::core::OrderScope::Clear)
        {
            rt.gateway.review_reported_hold(false);
        } else if blocked && entered {
            rt.gateway.review_reported_hold(true);
        } else {
            rt.gateway.set_capital_risk_blocked(blocked);
        }
    }
}

pub(super) fn single(rt: &Runtime, strategy: &StrategyId) -> Option<bool> {
    let worker = rt.capital_owner.as_ref()?.workers.get(strategy)?;
    worker.single.then_some(worker.receipt.is_some())
}

pub(super) fn paper_single_qty(rt: &Runtime, strategy: &StrategyId) -> Option<Qty> {
    rt.capital_owner.as_ref()?.workers.get(strategy)?.paper_qty
}

pub(super) fn single_decided(
    rt: &mut Runtime,
    strategy: &StrategyId,
    lease: Digest,
    receipt: &DecisionReceipt,
    placement: Option<(myrmeon_core::event::ApprovedOrderRef, Option<MarketTicket>)>,
) {
    let owner = rt.capital_owner.as_mut().expect("enabled owner");
    owner
        .workers
        .get_mut(strategy)
        .expect("managed worker")
        .receipt = Some(receipt.clone());
    if let Some((order, ticket)) = placement {
        owner.pending_sends.insert(
            strategy.clone(),
            PendingSend {
                fence: leased_fence(&rt.gateway, &order, owner.workers.get(strategy)
                    .and_then(|worker| worker.ready.map(|sid| (sid, lease)))),
                order,
                ticket,
                lease,
                sequence: receipt.accepted_cursor,
            },
        );
    }
}

pub(super) fn ordered(rt: &Runtime, strategy: &StrategyId) -> bool {
    rt.capital_owner
        .as_ref()
        .and_then(|owner| owner.workers.get(strategy))
        .is_some_and(|worker| worker.ordered)
}

pub(super) fn worker_pid(rt: &Runtime, id: &StrategyId) -> Option<u32> {
    rt.capital_owner
        .as_ref()?
        .workers
        .get(id)?
        .child
        .as_ref()
        .map(Child::id)
}

pub(super) fn try_wait_final_worker(
    rt: &mut Runtime,
    id: &StrategyId,
    pid: u32,
) -> Option<std::io::Result<Option<std::process::ExitStatus>>> {
    let worker = rt.capital_owner.as_mut()?.workers.get_mut(id)?;
    let child = worker.child.as_mut().filter(|child| child.id() == pid)?;
    let observed = child.try_wait();
    if matches!(&observed, Ok(Some(_))) {
        worker.child = None;
    }
    Some(observed)
}

pub(super) fn stopped(rt: &mut Runtime, id: &StrategyId) {
    let Some(owner) = rt.capital_owner.as_mut() else {
        return;
    };
    owner.offline.remove(id);
    if let Some(worker) = owner.workers.get_mut(id) {
        if worker.ready.is_some() { restart::retire(&rt.config, worker.lease); }
        worker.ready = None;
        if let Some(child) = worker.child.take() {
            reap(child);
        }
        rt.gateway.close_capital_lease(id);
    }
}

fn worker_root(config: &ServiceConfig, lease: Digest) -> PathBuf {
    config
        .status_file
        .with_extension("capital-workers")
        .join(lease.hex())
}

pub(super) fn trusted_worker_state_dir(rt: &Runtime, strategy: &StrategyId) -> Option<PathBuf> {
    let worker = rt.capital_owner.as_ref()?.workers.get(strategy)?;
    worker
        .ordered
        .then(|| worker_root(&rt.config, worker.lease))
}

pub(super) fn offline_workers(rt: &Runtime) -> impl Iterator<Item = (&StrategyId, &Session)> {
    rt.capital_owner
        .iter()
        .flat_map(|owner| owner.offline.iter())
        .map(|(id, worker)| (id, &worker.session))
}

pub(super) fn restart_cut(rt: &Runtime, id: &StrategyId) -> Option<u64> {
    rt.capital_owner
        .as_ref()?
        .offline
        .get(id)
        .map(|worker| worker.head_at_disconnect)
}

pub(super) fn restart_attached(rt: &mut Runtime, id: &StrategyId, input_head: u64, accepted: u64) {
    let Some(owner) = rt.capital_owner.as_mut() else {
        return;
    };
    owner.offline.remove(id);
    if let Some(recovery) = owner
        .workers
        .get_mut(id)
        .and_then(|worker| worker.recovery.as_mut())
    {
        recovery.phase = RecoveryPhase::Replaying {
            input_head,
            accepted,
        };
    }
}

pub(super) fn detached(rt: &mut Runtime, mut session: Session) {
    let _ = session.writer.close_with_reason("PEER_DISCONNECTED");
    let Some(id) = session.strategy.clone() else {
        return;
    };
    if rt
        .final_stops
        .get(&id)
        .is_some_and(|state| state.owner_session == session.id)
        || rt.worker_by_strategy.get(&id) != Some(&session.id)
    {
        return;
    }
    rt.worker_by_strategy.remove(&id);
    let Some(owner) = rt.capital_owner.as_mut() else {
        return;
    };
    let Some(worker) = owner.workers.get_mut(&id) else {
        return;
    };
    if session.writer.shared.restart_input.get().is_some() { restart::retire(&rt.config, worker.lease); }
    if worker.ready.take() != Some(session.id) {
        return;
    }
    // A consumed one-shot keeps its original pending handoff, if any. Other
    // placements must acquire a different lease on the replacement Worker.
    if worker.single && worker.receipt.is_some() {
        return;
    }
    rt.gateway.close_capital_lease(&id);
    if worker.ordered {
        if let Some(head_at_disconnect) = lifecycle::history_head(&session) {
            owner.offline.insert(
                id,
                OfflineWorker {
                    session,
                    head_at_disconnect,
                },
            );
        }
    }
}

fn may_recover_ordered(rt: &Runtime, id: &StrategyId) -> bool {
    let Some(owner) = rt.capital_owner.as_ref() else {
        return false;
    };
    sends_open(rt)
        && owner.venue_funding_verified
        && !owner.risk_blocked
        && owner.deferred_revoke.is_none()
        && !rt.stopped_strategies.contains(id)
        && !rt.gateway.is_strategy_stopped(id)
        && !rt.gateway.identity_conflicted(id)
        && !rt.durable_fences.contains_key(id)
        && rt.core().capital().active_contract(id, contract_now_ms(rt)).is_some()
        && owner.workers.get(id).is_some_and(|worker| {
            worker.ordered
                && worker.ordered_ready
                && worker.restart_release
                && worker.resume_allowed
                && (!worker.single || worker.receipt.is_none())
        })
}

pub(super) fn block_ordered_recovery(rt: &mut Runtime, id: &StrategyId, reason: &'static str) {
    let Some(owner) = rt.capital_owner.as_mut() else {
        return;
    };
    let Some(worker) = owner.workers.get_mut(id).filter(|worker| worker.ordered) else {
        return;
    };
    if let Some(recovery) = worker.recovery.as_mut() {
        recovery.phase = RecoveryPhase::Blocked(reason);
    }
    worker.error = Some(reason);
    worker.ready = None;
    owner.offline.remove(id);
    rt.gateway.close_capital_lease(id);
    if let Some(sid) = rt.worker_by_strategy.remove(id) {
        if let Some(mut session) = rt.sessions.remove(&sid) {
            let _ = session
                .writer
                .close_with_reason("CAPITAL_ORDERED_RECOVERY_BLOCKED");
        }
    }
    if let Some(child) = worker.child.take() {
        reap(child);
    }
    write_fault(
        rt,
        rt.faults
            .observe("WORKER", "CAPITAL_ORDERED_WORKER", "BLOCKED", reason)
            .set(
                "evidence",
                Json::object().set("strategy_id", Json::str(id.as_str())),
            ),
    );
}

fn poll_ordered_workers(rt: &mut Runtime) {
    let Some(owner) = rt.capital_owner.as_mut() else {
        return;
    };
    let finished: Vec<_> = owner
        .workers
        .iter_mut()
        .filter_map(|(id, worker)| {
            if !worker.ordered
                || rt
                    .final_stops
                    .get(id)
                    .is_some_and(|state| !state.is_finished())
            {
                return None;
            }
            worker
                .child
                .as_mut()?
                .try_wait()
                .transpose()
                .map(|result| (id.clone(), result))
        })
        .collect();
    for (id, result) in finished {
        let owner = rt.capital_owner.as_mut().expect("enabled owner");
        let worker = owner.workers.get_mut(&id).expect("ordered worker");
        if result.is_err() {
            block_ordered_recovery(rt, &id, "CAPITAL_ORDERED_WORKER_EXIT_UNVERIFIED");
            continue;
        }
        worker.child = None;
        let recovering = worker
            .recovery
            .as_ref()
            .is_some_and(|state| !matches!(state.phase, RecoveryPhase::Recovered));
        if recovering {
            block_ordered_recovery(rt, &id, "CAPITAL_ORDERED_REPLACEMENT_EXITED");
            continue;
        }
        if let Some(session) = rt
            .worker_by_strategy
            .get(&id)
            .and_then(|sid| rt.sessions.remove(sid))
        {
            detached(rt, session);
        }
        let offline = rt
            .capital_owner
            .as_ref()
            .expect("enabled owner")
            .offline
            .contains_key(&id);
        if offline && may_recover_ordered(rt, &id) {
            launch_ordered_replacement(rt, &id);
        } else {
            block_ordered_recovery(rt, &id, "CAPITAL_ORDERED_WORKER_OR_PREFIX_UNAVAILABLE");
        }
    }
    let timed_out: Vec<_> = rt
        .capital_owner
        .as_ref()
        .expect("enabled owner")
        .workers
        .iter()
        .filter(|(_, worker)| {
            worker.recovery.as_ref().is_some_and(|state| {
                !matches!(
                    state.phase,
                    RecoveryPhase::Recovered | RecoveryPhase::Blocked(_)
                ) && state.started.elapsed() > Duration::from_secs(30)
            })
        })
        .map(|(id, _)| id.clone())
        .collect();
    for id in timed_out {
        block_ordered_recovery(rt, &id, "CAPITAL_ORDERED_RECOVERY_TIMEOUT");
    }
}

fn launch_ordered_replacement(rt: &mut Runtime, id: &StrategyId) {
    let mut nonce = [0_u8; 32];
    if getrandom::fill(&mut nonce).is_err() {
        block_ordered_recovery(rt, id, "CAPITAL_WORKER_ENTROPY_UNAVAILABLE");
        return;
    }
    let owner = rt.capital_owner.as_mut().expect("enabled owner");
    let worker = owner.workers.get_mut(id).expect("ordered worker");
    let ticket = myrmeon_core::sha256::hex(&nonce);
    worker.ticket = ticket.clone();
    worker.send_lease = Digest::of(ticket.as_bytes());
    worker.recovery = Some(OrderedRecovery {
        phase: RecoveryPhase::Launching,
        started: Instant::now(),
    });
    let callback_root = worker.callback_root.clone();
    let path = worker_root(&rt.config, worker.lease).join("worker.json");
    let tx = owner.tx.clone();
    let id = id.clone();
    thread::spawn(move || {
        let child = lifecycle::spawn_worker_with_profile(&path, &ticket, callback_root.as_deref());
        if let Err(error) = tx.send(Event::CapitalWorkerLaunched(id, ticket, child)) {
            if let Event::CapitalWorkerLaunched(_, _, Ok(child)) = error.0 {
                reap(child);
            }
        }
    });
}

#[cfg(feature = "polymarket-native")]
pub(super) fn needs_funding_check(rt: &Runtime) -> bool {
    rt.config.managed_personal_resource_scope()
        && rt.capital_owner.as_ref().is_some_and(|owner| !owner.venue_funding_verified)
}

#[cfg(feature = "polymarket-native")]
pub(super) fn confirm_rechecked_funding(rt: &mut Runtime) {
    if let Some(owner) = rt.capital_owner.as_mut() {
        owner.venue_funding_verified = true;
    }
}

pub(super) fn personal_ready(rt: &Runtime) -> bool {
    (sends_open(rt) || (rt.restore.personal_review_ready && !rt.stopped
        && !rt.core().is_stopped() && !rt.gateway_disconnected && !rt.backpressure
        && !rt.historical_read_pending && rt.send_control == "AUTHORIZED"))
        && rt.capital_owner.as_ref().is_some_and(wallet_scope_valid)
}

#[cfg(test)]
pub(super) fn expire_test_preflights(rt: &mut Runtime) {
    for review in rt.capital_owner.as_mut().unwrap().preflights.values_mut() {
        review.deadline = Instant::now();
    }
}

#[cfg(test)]
pub(super) fn simulate_attached_worker(rt: &mut Runtime, id: StrategyId, session: u64) -> Digest {
    simulate_worker_input(rt, id, session).0
}

#[cfg(test)]
pub(super) fn simulate_worker_input(rt: &mut Runtime, id: StrategyId, session: u64)
    -> (Digest, Arc<std::sync::atomic::AtomicBool>) {
    simulate_worker_row(rt, id.clone());
    let single = rt.core().capital().contract(&id).is_some_and(|c| c.kind == CapitalContractKind::SingleExecution);
    let worker = rt.capital_owner.as_mut().unwrap().workers.get_mut(&id).unwrap();
    let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    worker.attach_input(session, closed.clone());
    worker.resume_allowed = true;
    worker.restart_release = true;
    worker.single = single;
    let lease = worker.send_lease;
    rt.gateway.bind_worker_lease(&id, lease, rt.authority.contract_now_ns() + 60_000_000_000, None,
        (!single).then(|| (session, closed.clone())));
    (lease, closed)
}

#[cfg(test)]
pub(super) fn simulate_rejected_preview(rt: &mut Runtime, row: &Json) -> Verified {
    let owner = rt.capital_owner.as_mut().unwrap();
    assert!(!owner.verification_busy());
    owner.start_verification(true);
    Verified {
        session: 0, principal: "private-operator".into(),
        request: CapitalCommand::from_json(row).unwrap(), preflight: true, review: None,
        binding: Err(invalid("SYNTHETIC_PREVIEW_REJECTION")), paper: None, capability: None,
    }
}

#[cfg(test)]
pub(super) fn simulate_worker_row(rt: &mut Runtime, id: StrategyId) {
    let mut authorization = rt.config.sole_execution_grant().cloned().unwrap_or_else(||
        ExecutionAuthorization::new("test", id.clone(), "v1", Digest::of(b"manifest"), 1, 1).unwrap());
    authorization.strategy_id = id.clone();
    rt.capital_owner.as_mut().unwrap().workers.insert(id, Worker {
        callback_root: None, lease: Digest::of(b"lease"), send_lease: Digest::of(b"send"), authorization,
        ticket: String::new(), child: None, ready: None, ready_input: None, single: true, paper_qty: None, receipt: None,
        restart_release: false, resume_allowed: false, ordered: false, ordered_ready: false,
        recovery: None, error: None,
    });
}

#[cfg(test)]
pub(super) fn simulate_redelivery(rt: &mut Runtime, row: &Json) -> Result<Option<Json>> {
    simulate_verified(rt, row, None)
}

#[cfg(test)]
pub(super) fn simulate_verified(rt: &mut Runtime, row: &Json, reviewed: Option<&Json>) -> Result<Option<Json>> {
    let review = reviewed.map(|original| principal_review(rt, &CapitalCommand::from_json(original)?)).transpose()?;
    simulate_owner_apply(rt, row, false, review)
}

#[cfg(test)]
pub(super) fn simulate_owner_apply(rt: &mut Runtime, row: &Json, preflight: bool, review: Option<Digest>) -> Result<Option<Json>> {
    apply(rt, Verified {
        session: 0, principal: "private-operator".into(),
        request: CapitalCommand::from_json(row)?, preflight, review,
        binding: Ok(Digest::of(b"test credential revision")), paper: None, capability: None,
    })
}

// Stand in for the child process only. A durable continuous contract and the
// ordinary ready message must still open the writer's lease.
#[cfg(all(test, feature = "capital-controlled-fixtures"))]
pub(super) fn stage_rc4_worker(rt: &mut Runtime, id: &StrategyId) {
    assert_eq!(rt.config.mode, Mode::LiveControlled);
    assert_eq!(rt.restore.epoch, 1);
    assert!(sends_open(rt));
    assert!(rt.core().pending_capital_receipt().is_none());
    assert_eq!(rt.journal.durable_prefix(), rt.core().seq());
    let contract = rt.core().capital().active_contract(id, contract_now_ms(rt)).unwrap().clone();
    assert_eq!(contract.kind, CapitalContractKind::Continuous);
    let manifest = contract_manifest(&contract).unwrap();
    assert_eq!(&manifest.strategy_id, id);
    assert_eq!(manifest.digest(), contract.manifest_digest);
    let lease = lease_id(&contract);
    let ticket = format!("controlled-{}", lease.hex());
    let authorization = ExecutionAuthorization::new(
        lease.hex(), id.clone(), manifest.strategy_version, contract.manifest_digest,
        rt.config.order_deadline_ns, rt.core().auth_generation(),
    ).unwrap();
    let instrument = InstrumentId::new(contract.definition.str_field("instrument").unwrap()).unwrap();
    rt.domains.install_strategy_authorization(&rt.risk_domain, StrategyDomainAuthorization {
        strategy: id.clone(), products: BTreeSet::from([rt.config.product]),
        instruments: BTreeSet::from([instrument]), can_trade: true,
    }).unwrap();
    rt.gateway.close_capital_lease(id);
    rt.gateway.authorize_strategy(id.as_str());
    let worker = Worker {
        callback_root: None, lease, send_lease: Digest::of(ticket.as_bytes()), authorization,
        ticket, child: None, ready: None, ready_input: None, single: false, paper_qty: None, receipt: None,
        restart_release: true, resume_allowed: true, ordered: false, ordered_ready: false,
        recovery: None, error: None,
    };
    let owner = rt.capital_owner.as_mut().unwrap();
    assert!(!owner.risk_blocked && wallet_scope_valid(owner));
    assert!(owner.workers.insert(id.clone(), worker).is_none());
}
