//! Controlled admission for a single synthetic post-replay Spot sale.
//! This module exists only in the Runtime test executable. Only its disposable
//! process driver can submit consent. There is no production control message.
use super::*;
use std::io::Write;

fn denied() -> EconError {
    invalid("CONTROLLED_COLD_SALE_DENIED")
}

pub(in crate::service) fn request(
    config: &ServiceConfig,
    core: &EconomicCore,
    writer: &str,
    epoch: u64,
    expires: i64,
) -> Result<Json> {
    let strategy = StrategyId::new("C")?;
    let contract = core
        .capital()
        .confirmed_contract(&strategy)
        .ok_or_else(denied)?;
    let grant = core.capital().confirmed_grant().ok_or_else(denied)?;
    let revision = independent_spot::fixture_binding(7819);
    if config.mode != Mode::LiveControlled
        || config.product != Product::Spot
        || config.venue_name != "binance"
        || config.account != "synthetic"
        || config.live_config_digest.is_some()
        || writer.is_empty()
        || config.balances != vec![("USDT".to_string(), Cash::parse("10000")?)]
        || !config.inventory.is_empty()
        || config.account_origin == Digest::ZERO
        || config.controlled_spot_approval().is_none()
        || grant.credential_binding != revision
        || expires <= 0
        || !grant.contains_time((expires / 1_000_000) as u64)
        || contract.kind != CapitalContractKind::Continuous
        || contract.definition.str_field("instrument")? != "ETHUSDT"
        || contract.config_digest != Digest::of_json(&contract.definition)
        || (expires / 1_000_000) as u64 >= contract.expires_at_ms
    {
        return Err(denied());
    }
    let (operational, root) = config.capital_fixture.as_ref().ok_or_else(denied)?;
    let credentials = Digest::of_json(&jsonutil::load(&root.join("rc4-history-fixture.json"))?);
    Ok(Json::object()
        .set(
            "schema",
            Json::str("myrmeon-controlled-cold-spot-consent/1"),
        )
        .set("action", Json::str("REINITIALIZE_C_AND_SELL_ONCE"))
        .set("configuration", Json::str(operational.hex()))
        .set("peer_profile", Json::str(credentials.hex()))
        .set("opening", Json::str(config.account_origin.hex()))
        .set("revision", Json::str(revision.hex()))
        .set("writer", Json::str(writer))
        .set(
            "previous_epoch",
            Json::int(epoch.checked_sub(1).ok_or_else(denied)? as i64),
        )
        .set("epoch", Json::int(epoch as i64))
        .set("sequence", Json::int(core.seq() as i64))
        .set(
            "head",
            Json::str(core.last_event_id().ok_or_else(denied)?.hex()),
        )
        .set("strategy", Json::str(strategy.as_str()))
        .set("grant", Json::str(Digest::of_json(&grant.to_json()).hex()))
        .set("contract", Json::str(&contract.contract_id))
        .set("definition", Json::str(contract.config_digest.hex()))
        .set("contract_generation", Json::int(contract.generation as i64))
        .set("prior", Json::int(core.auth_generation() as i64))
        .set(
            "target",
            Json::int(core.auth_generation().checked_add(1).ok_or_else(denied)? as i64),
        )
        .set("price", Json::str("100"))
        .set("quantity", Json::str("0.1"))
        .set("expires_at_ns", Json::int(expires)))
}

/// The current grant cannot be revoked durably during incomplete recovery.
/// Fence the exceptional writer under the STOP mutex without acknowledging
/// the request or changing the ledger.
pub(super) fn fence_revocation(rt: &Runtime, request: &CapitalCommand) -> Result<()> {
    if rt.capital_owner.as_ref().is_some_and(|o| o.cold_sale.is_some())
        && rt.core().capital().confirmed_grant().is_some_and(|g| {
            !g.revoked && &g.grant == request.grant_ref()
        })
    {
        rt.gateway.stop_strategy(&StrategyId::new("C")?, "CONTROLLED_GRANT_WITHDRAWN");
    }
    Ok(())
}

/// Exercise the Service owner after synthetic credential verification.
pub(in crate::service) fn owner_command(
    rt: &mut Runtime,
    command: &Json,
    preflight: bool,
) -> Result<Option<Json>> {
    apply(rt, Verified {
        session: 0,
        principal: "private-operator".into(),
        request: CapitalCommand::from_json(command)?,
        preflight,
        review: None,
        binding: Ok(independent_spot::fixture_binding(7819)),
        paper: None,
        capability: None,
    })
}

pub(super) struct Consent {
    proof: Json,
    digest: Digest,
    pending: Option<Pending>,
    queued: Option<IndependentSpotEvidence>,
    spent: bool,
}

impl Consent {
    pub(super) fn reset_ref(&self, contract: &CapitalContract) -> Result<String> {
        if self.proof.str_field("contract")? != contract.contract_id
            || self.proof.str_field("definition")? != contract.config_digest.hex()
            || contract.strategy.as_str() != "C"
        {
            return Err(denied());
        }
        Ok(self.digest.hex())
    }
    fn check(&self, rt: &Runtime, target: bool) -> Result<()> {
        let owner = rt.capital_owner.as_ref().ok_or_else(denied)?;
        let (operational, root) = rt.config.capital_fixture.as_ref().ok_or_else(denied)?;
        let generation = self
            .proof
            .uint_field::<u64>(if target { "target" } else { "prior" })?;
        let id = StrategyId::new("C")?;
        let contract = rt
            .core()
            .capital()
            .active_contract(&id, contract_now_ms(rt))
            .ok_or_else(denied)?;
        self.reset_ref(contract)?;
        let prior = self.proof.uint_field::<u64>("prior")?;
        macro_rules! deny_if {
            ($condition:expr) => {
                if $condition {
                    return Err(invalid(concat!(
                        "CONTROLLED_COLD_SALE_DENIED ",
                        stringify!($condition)
                    )));
                }
            };
        }
        deny_if!(!owner.risk_blocked);
        deny_if!(!wallet_scope_valid(owner));
        deny_if!(owner.credential_binding != Some(*operational));
        deny_if!(owner.deferred_revoke.is_some());
        deny_if!(owner.verifying);
        deny_if!(!owner.pending_sends.is_empty());
        deny_if!(rt.shutdown.active());
        deny_if!(rt.restore.reason != "VENUE_RECONCILIATION_INCOMPLETE");
        deny_if!(!rt.stopped);
        deny_if!(rt.economic_restore_complete);
        deny_if!(rt.core().is_stopped());
        deny_if!(!rt.core().capital_domain_uncertain());
        deny_if!(rt.core().has_unresolved_settlement());
        deny_if!(rt.send_control != "AWAITING_SEND_GRANT");
        deny_if!(rt.backpressure);
        deny_if!(rt.gateway_disconnected);
        deny_if!(rt.historical_read_pending);
        deny_if!(rt.spot_history_pin.is_none());
        deny_if!(!rt.groups.is_empty());
        deny_if!(rt.journal.session_id().is_none());
        deny_if!(journal_admission_denial(rt, 2).is_some());
        deny_if!(rt.journal.epoch() != rt.restore.epoch);
        deny_if!(rt.restore.epoch != rt.core().stream_epoch());
        deny_if!(self.proof.str_field("writer")? != rt.writer_instance_id);
        deny_if!(self.proof.uint_field::<u64>("epoch")? != rt.restore.epoch);
        deny_if!(
            self.proof
                .uint_field::<u64>("previous_epoch")?
                .checked_add(1)
                != Some(rt.restore.epoch)
        );
        deny_if!(self.proof.uint_field::<u64>("sequence")? != rt.restore.durable_prefix);
        deny_if!(Some(self.proof.str_field("head")?) != rt.restore.durable_digest.as_deref());
        deny_if!(rt.journal.durable_prefix() != rt.core().seq());
        deny_if!(Some(rt.journal.durable_digest()) != rt.core().last_event_id());
        deny_if!(rt.gateway.auth_generation() != generation);
        deny_if!(rt.core().auth_generation() != generation);
        deny_if!(rt.authority.utc_now_ns() >= self.proof.int_field("expires_at_ns")?);
        deny_if!(rt.protection.reducing(&id));
        deny_if!(!rt.stopped_strategies.is_empty());
        deny_if!(!rt.durable_fences.is_empty());
        deny_if!(rt.scoped_stops.invalid);
        deny_if!(!rt.scoped_stops.unconfirmed.is_empty());
        deny_if!(rt.config.stop_file.try_exists().unwrap_or(true));
        deny_if!(
            !matches!(rt.gateway.stop_records().as_slice(), [r] if r.command_id=="startup" && r.reason=="INITIAL_STOP" && r.auth_generation==prior)
        );
        deny_if!(Digest::of_json(&jsonutil::load(&root.join("service.json"))?) != *operational);
        deny_if!(jsonutil::load(&root.join("consent.json"))? != self.proof);
        deny_if!(target && jsonutil::load(&root.join("consumed.json"))? != self.proof);
        Ok(())
    }
}

pub(in crate::service) fn begin(
    rt: &mut Runtime,
    approved_program: (StrategyManifest, Program),
) -> Result<()> {
    let id = StrategyId::new("C")?;
    let root = &rt.config.capital_fixture.as_ref().ok_or_else(denied)?.1;
    let proof = jsonutil::load(&root.join("consent.json"))?;
    if proof
        != request(
            &rt.config,
            rt.core(),
            &rt.writer_instance_id,
            rt.restore.epoch,
            proof.int_field("expires_at_ns")?,
        )?
        || !rt.worker_by_strategy.is_empty()
        || rt
            .capital_owner
            .as_ref()
            .is_none_or(|o| o.cold_sale.is_some() || !o.workers.is_empty())
    {
        return Err(invalid("CONTROLLED_CONSENT_MISMATCH"));
    }
    let contract = rt
        .core()
        .capital()
        .confirmed_contract(&id)
        .cloned()
        .ok_or_else(denied)?;
    let (manifest, program) = approved_program;
    if contract.manifest_digest != manifest.digest() || contract.program_digest != program.digest()
    {
        return Err(invalid("CONTROLLED_PROGRAM_MISMATCH"));
    }
    let target = proof.uint_field("target")?;
    let approval = Consent {
        digest: Digest::of_json(&proof),
        proof,
        pending: None,
        queued: None,
        spent: false,
    };
    approval.check(rt, false)?;
    let mut file = std::fs::File::create_new(root.join("consumed.json")).map_err(|_| denied())?;
    file.write_all(approval.proof.canonical_string().as_bytes())
        .and_then(|_| file.sync_all())
        .map_err(|_| denied())?;
    drop(file);
    if jsonutil::load(&root.join("consumed.json"))? != approval.proof {
        return Err(denied());
    }
    rt.capital_owner.as_mut().unwrap().cold_sale = Some(approval);
    rt.core_mut().set_auth_generation(target);
    rt.gateway.set_auth_generation(target);
    launch(rt, &contract, true, true)
}

pub(in crate::service) fn ready(rt: &Runtime) -> Result<Option<(u64, u32)>> {
    check_worker(rt, true)
}

fn check_worker(rt: &Runtime, initial: bool) -> Result<Option<(u64, u32)>> {
    let id = StrategyId::new("C")?;
    let owner = rt.capital_owner.as_ref().ok_or_else(denied)?;
    let approval = owner.cold_sale.as_ref().ok_or_else(denied)?;
    let Some(worker) = owner.workers.get(&id) else {
        return Err(denied());
    };
    if worker.error.is_some() {
        return Err(denied());
    }
    let Some((sid, child)) = worker.ready.zip(worker.child.as_ref()) else {
        return Ok(None);
    };
    let Some(session) = rt.sessions.get(&sid) else {
        return Err(denied());
    };
    if session.ready_generation.is_none() {
        return Ok(None);
    }
    approval.check(rt, true)?;
    let lease = worker_send_lease(rt, owner, &id, sid).ok_or_else(denied)?;
    let grant = rt
        .core()
        .capital()
        .confirmed_contract(&id)
        .ok_or_else(denied)?;
    if session.manifest_digest != Some(grant.manifest_digest)
        || session.program_digest != Some(grant.program_digest)
        || session.installed_auth_generation != Some(rt.core().auth_generation())
        || session
            .reader_closed
            .load(std::sync::atomic::Ordering::Acquire)
        || session.role != PeerRole::Worker
        || rt.worker_by_strategy.get(&id) != Some(&sid)
    {
        return Err(denied());
    }
    if !rt.gateway.capital_lease_active(&id) {
        if !initial || approval.spent {
            return Err(denied());
        }
        rt.gateway
            .bind_capital_lease(&id, lease, approval.proof.int_field("expires_at_ns")?, None);
    }
    Ok(Some((sid, child.id())))
}

use independent_spot::recovered_watch::Projection;
use myrmeon_core::core::IndependentSpotEvidence;
use myrmeon_core::event::ApprovedOrderRef;

struct Pending {
    sid: u64,
    reader: u64,
    lease: Digest,
    reference: Digest,
    evidence: IndependentSpotEvidence,
    projection: Projection,
    order: ApprovedOrderRef,
}

pub(in crate::service) fn dispatch_lease(
    rt: &Runtime,
    id: &StrategyId,
    sid: u64,
) -> Option<Digest> {
    let owner = rt.capital_owner.as_ref()?;
    let approval = owner.cold_sale.as_ref()?;
    if id.as_str() != "C" || approval.spent || !rt.gateway.capital_lease_active(id) {
        return None;
    }
    worker_send_lease(rt, owner, id, sid)
}

fn source(rt: &Runtime, sid: u64) -> Result<(u64, &MarketCut)> {
    let worker = rt.sessions.get(&sid).ok_or_else(denied)?;
    if !fresh_execution_source(rt, worker) {
        return Err(invalid("COLD_SOURCE_UNAVAILABLE"));
    }
    let symbol = worker.execution_instrument.as_ref().ok_or_else(denied)?;
    let (id, until) = rt.execution_book_sources.get(symbol).ok_or_else(denied)?;
    let reader = rt.sessions.get(id).ok_or_else(denied)?;
    let book = rt.execution_books.get(symbol).ok_or_else(denied)?;
    if reader
        .reader_closed
        .load(std::sync::atomic::Ordering::Acquire)
        || *until <= Instant::now()
        || symbol.as_str() != "ETHUSDT"
        || book.venue.as_str() != "binance"
        || !book
            .bids
            .first()
            .zip(book.asks.first())
            .is_some_and(|(b, a)| b.price < a.price)
    {
        return Err(denied());
    }
    Ok((*id, book))
}

fn reserve(
    rt: &mut Runtime,
    sid: u64,
    p: &DecisionProposal,
    message: &Json,
) -> Result<DecisionReceipt> {
    let id = &p.strategy_instance;
    let owner = rt.capital_owner.as_ref().ok_or_else(denied)?;
    let consent = owner.cold_sale.as_ref().ok_or_else(denied)?;
    if consent.spent
        || consent.pending.is_some()
        || id.as_str() != "C"
        || consent.proof.str_field("head")? != rt.journal.durable_digest().hex()
        || consent.proof.uint_field::<u64>("sequence")? != rt.core().seq()
        || check_worker(rt, false)?.is_none_or(|(session, _)| session != sid)
    {
        return Err(invalid("COLD_PROPOSAL_UNAUTHORIZED"));
    }
    let lease = dispatch_lease(rt, id, sid).ok_or_else(denied)?;
    let auth = authenticated_session(&rt.config, sid, id, rt.core().auth_generation())?;
    if rt.domains.route_authenticated(&auth, p)? != rt.risk_domain {
        return Err(denied());
    }
    let validity =
        verified_deadline(rt, sid, p, message).ok_or_else(|| invalid("COLD_VALIDITY_REQUIRED"))?;
    let (reader, book) = source(rt, sid)?;
    let reference = protocol::execution_price_ref(book, Product::Spot);
    let price = book.bids[0].price;
    if validity.capital_send_lease != Some(lease)
        || validity.typed.is_some()
        || book.cut_ref != p.cut_ref
        || p.dependencies.as_slice() != [reference]
        || price != Price::parse(consent.proof.str_field("price")?)?
    {
        return Err(invalid("COLD_EXECUTION_INPUT_MISMATCH"));
    }
    let core = rt.core();
    let sequence = core.evidence_sequence();
    let counts = independent_spot::compare_recovered_counts(rt)?;
    let evidence =
        core.bind_recovered_spot_sale(&counts, consent.proof.uint_field("prior")?, consent.digest)?;
    let transport = crate::binance::BinanceTransport::new(
        &rt.config,
        rt.config.binance.as_ref().ok_or_else(denied)?,
        Arc::new(|_| panic!("unexpected watch event")),
        true,
    )?;
    let snapshot =
        transport.watch(&rt.config)(crate::account_watch::watch_input(core, BTreeSet::new()))?;
    consent.check(rt, true)?;
    if source(rt, sid)?.0 != reader || !rt.gateway.capital_lease_active(id) {
        return Err(denied());
    }
    let mono = rt.authority.now();
    let projection = Projection::before(core, p, &evidence, snapshot, sequence, &mono)?;
    if rt.protection.deny(core, p, &mono) {
        return Err(invalid("COLD_PROTECTION_BLOCKED"));
    }
    let logical = rt.visible_time(&mono, Some(&p.cut_ref.logical_time));
    let receipt = rt.core_mut().admit_independent_spot_sale(
        p,
        &logical,
        &mono,
        Some(price),
        validity.deadline_mono_ns,
        &evidence,
    )?;
    let [order] = receipt.order_refs.as_slice() else {
        return Err(denied());
    };
    let consent = rt
        .capital_owner
        .as_mut()
        .unwrap()
        .cold_sale
        .as_mut()
        .unwrap();
    consent.spent = true;
    consent.pending = Some(Pending {
        sid,
        reader,
        lease,
        reference,
        evidence,
        projection,
        order: order.clone(),
    });
    flush_core_events(rt);
    Ok(receipt)
}

pub(in crate::service) fn admit(
    rt: &mut Runtime,
    sid: u64,
    p: &DecisionProposal,
    message: &Json,
) -> Option<bool> {
    rt.capital_owner.as_ref()?.cold_sale.as_ref()?;
    let receipt = reserve(rt, sid, p, message).unwrap_or_else(|error| {
        panic!(
            "controlled reservation: {error}; actions={} dependencies={:?}",
            p.actions.len(),
            p.dependencies
        )
    });
    Some(send_to_id(
        &rt.sessions,
        sid,
        &protocol::receipt_message(&receipt),
    ))
}

pub(in crate::service) fn durable(rt: &mut Runtime) -> Result<Option<Json>> {
    let revision = rt.gateway.spot_revision();
    let Some(saved) = rt
        .capital_owner
        .as_ref()
        .and_then(|o| o.cold_sale.as_ref())
        .and_then(|c| c.pending.as_ref())
    else {
        return Ok(None);
    };
    if rt.journal.durable_prefix() < rt.core().seq() {
        return Ok(None);
    }
    let owner = rt.capital_owner.as_ref().unwrap();
    let id = &saved.order.strategy_instance;
    let (reader, book) = source(rt, saved.sid)?;
    let now = rt.authority.now();
    if check_worker(rt, false)?.is_none_or(|(sid, _)| sid != saved.sid)
        || reader != saved.reader
        || protocol::execution_price_ref(book, Product::Spot) != saved.reference
        || worker_send_lease(rt, owner, id, saved.sid) != Some(saved.lease)
        || !rt.gateway.capital_lease_active(id)
        || !protection::final_write_ready(rt, &saved.order, now.ticks_ns)
        || now.ticks_ns >= saved.evidence.valid_until_mono_ns()
    {
        return Err(denied());
    }
    let resources = saved.projection.after(rt.core(), &saved.order, &now)?;
    let row = Json::object()
        .set("client", Json::str(saved.order.client_order_id.as_str()))
        .set("sequence", Json::int(rt.core().seq() as i64))
        .set("head", Json::str(rt.journal.durable_digest().hex()));
    let sessions = [
        rt.sessions[&saved.sid].reader_closed.clone(),
        rt.sessions[&reader].reader_closed.clone(),
    ];
    let fresh_until = rt.execution_book_sources[&book.instrument].1;
    let saved = rt
        .capital_owner
        .as_mut()
        .unwrap()
        .cold_sale
        .as_mut()
        .unwrap()
        .pending
        .take()
        .unwrap();
    let order = saved.order.clone();
    rt.capital_owner
        .as_mut()
        .unwrap()
        .cold_sale
        .as_mut()
        .unwrap()
        .queued = Some(saved.evidence.clone());
    rt.core_mut()
        .take_independent_spot_sale(&order, &saved.evidence, &now)?;
    // Runtime::core_mut invalidates exactly one queue revision before
    // consuming the binding. Reject any other revision, including a change
    // between the first check and entry to the writer mutex.
    let permit = RecoveredPermit {
        files: ConsentFiles::capture(rt)?,
        saved,
        revision: revision.checked_add(1).ok_or_else(denied)?,
        resources,
        sessions,
        fresh_until,
    };
    let result = rt
        .gateway
        .submit_recovered_spot(permit)
        .ok_or_else(|| invalid("COLD_GATE_DENIED"))?;
    record_placement_handoff(rt, &order, now.ticks_ns, result);
    Ok(Some(row))
}

type SessionPair = [Arc<std::sync::atomic::AtomicBool>; 2];
pub(crate) struct RecoveredPermit {
    files: ConsentFiles,
    saved: Pending,
    revision: u64,
    resources: crate::account_watch::ResourceView,
    sessions: SessionPair,
    fresh_until: Instant,
}
impl RecoveredPermit {
    pub(crate) fn into_parts(
        self,
    ) -> (
        ApprovedOrderRef,
        Digest,
        i64,
        i64,
        u64,
        crate::account_watch::ResourceView,
        SessionPair,
        Instant,
        ConsentFiles,
    ) {
        (
            self.saved.order,
            self.saved.lease,
            self.saved.evidence.observed_ms(),
            self.saved.evidence.valid_until_mono_ns(),
            self.revision,
            self.resources,
            self.sessions,
            self.fresh_until,
            self.files,
        )
    }
}

thread_local! {
    pub(in crate::service) static BARRIER:std::cell::Cell<Option<Arc<dyn gateway::WriterBarrier>>>=const{std::cell::Cell::new(None)};
}

/// File readback is a last conservative check in the isolated test writer.
/// Operator STOP is serialized by the writer mutex. An external file edit is
/// not an acknowledged synchronous revocation protocol.
#[derive(Clone)]
pub(crate) struct ConsentFiles {
    root: PathBuf,
    configuration: Digest,
    peer: Digest,
    consent: Digest,
}
impl ConsentFiles {
    fn capture(rt: &Runtime) -> Result<Self> {
        let (configuration, root) = rt.config.capital_fixture.as_ref().ok_or_else(denied)?;
        let consent = rt
            .capital_owner
            .as_ref()
            .and_then(|o| o.cold_sale.as_ref())
            .ok_or_else(denied)?;
        Ok(Self {
            root: root.clone(),
            configuration: *configuration,
            peer: Digest::parse_hex(consent.proof.str_field("peer_profile")?)?,
            consent: consent.digest,
        })
    }
    pub(crate) fn current(&self) -> bool {
        let same = |name: &str, expected: Digest| {
            jsonutil::load(&self.root.join(name)).is_ok_and(|row| Digest::of_json(&row) == expected)
        };
        same("consent.json", self.consent)
            && same("consumed.json", self.consent)
            && same("service.json", self.configuration)
            && same("rc4-history-fixture.json", self.peer)
            && !self.root.join("stop.json").try_exists().unwrap_or(true)
    }
}

/// A new account observation retires the old evidence even when the account
/// was already blocked. Never convert an incomplete read to a renewed proof.
pub(in crate::service) fn refresh_queued(rt: &Runtime) -> Result<()> {
    rt.gateway.invalidate_independent_spot();
    let evidence = rt
        .capital_owner
        .as_ref()
        .and_then(|owner| owner.cold_sale.as_ref())
        .and_then(|consent| consent.queued.as_ref())
        .ok_or_else(denied)?;
    let transport = crate::binance::BinanceTransport::new(
        &rt.config,
        rt.config.binance.as_ref().ok_or_else(denied)?,
        Arc::new(|_| panic!("unexpected watch event")),
        true,
    )?;
    let snapshot = transport.watch(&rt.config)(crate::account_watch::watch_input(
        rt.core(),
        BTreeSet::new(),
    ))?;
    evidence
        .check_counted_watch(&snapshot.balances, &snapshot.locked, &snapshot.orders)
        .map_err(|_| invalid("COLD_WATCH_CHANGED"))
}
