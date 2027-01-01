//! Volatile eligibility only. Replay restores obligations, never permission to dispatch.
use super::*;
use myrmeon_core::event::ApprovedOrderRef;
use myrmeon_core::oms::{OrderEntry, OrderState};

struct Queued {
    id: String,
    order: ApprovedOrderRef,
    ticket: Option<MarketTicket>,
    queued: i64,
    wallet_epoch: Option<u64>,
    isolated: bool,
    original: gateway::PersonalFence,
}

#[derive(Default)]
pub(super) struct Pending(std::collections::BTreeMap<u64, Queued>);

/// Constructed only on the durable release path. The writer receives this exact
/// placement, never a boolean authorizing a strategy or a whole account.
pub(crate) struct Permit {
    original: gateway::PersonalFence,
    order: ApprovedOrderRef,
    epoch: u64,
    delivery: Arc<super::shutdown::Delivery>,
    applied: u64,
    lease: Option<Digest>,
}

impl std::fmt::Debug for Permit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PersonalPermit").field("order", &self.order.logical_order_id)
            .field("epoch", &self.epoch).finish_non_exhaustive()
    }
}

impl Permit {
    fn checked(rt: &Runtime, id: &str, order: &ApprovedOrderRef, original: gateway::PersonalFence, retained: bool)
        -> std::result::Result<Self, &'static str> {
        let epoch = rt.gateway.personal_proof_epoch(&rt.config.account, order, &original)
            .ok_or("PLACEMENT_REVIEW_INVALIDATED")?;
        let applied = rt.shutdown.applied_reports();
        if !rt.shutdown.delivery.intact_at(applied) { return Err("VENUE_REPORTS_PENDING"); }
        if rt.restore.held_orders.contains(order.client_order_id.as_str()) { return Err("RETAINED_ORDER_HOLD_UNVERIFIED"); }
        if !super::order_isolation::personal_permit(rt, order, retained, id) { return Err("RISK_RESTRICTED"); }
        Ok(Self {
            original, order: order.clone(), epoch, delivery: rt.shutdown.delivery.clone(), applied, lease: None,
        })
    }

    pub(super) fn worker(rt: &Runtime, order: &ApprovedOrderRef,
        original: gateway::PersonalFence, lease: Digest) -> Option<Self> {
        Self::strategy(rt, order, original, Some(lease))
    }

    pub(super) fn strategy(rt: &Runtime, order: &ApprovedOrderRef,
        original: gateway::PersonalFence, lease: Option<Digest>) -> Option<Self> {
        let epoch = rt.gateway.personal_proof_epoch(&rt.config.account, order, &original)?;
        let applied = rt.shutdown.applied_reports();
        // The writer uses the original applied count. A concurrent input
        // can only delay the first byte until the review is published.
        if rt.shutdown.rejected_input()
            || original.follows_hold() && original.leased_source().is_some_and(|(sid, expected)|
                lease != Some(expected) || !order_isolation::worker_permit(rt, order, sid, expected, original.resolved_hold()))
            || original.resolved_hold() && (lease.is_none() || !capital::resolved_worker(rt, order))
        {
            return None;
        }
        Some(Self {original, order: order.clone(), epoch,
            delivery: rt.shutdown.delivery.clone(), applied, lease})
    }

    pub(crate) fn lease(&self) -> Option<Digest> { self.lease }

    pub(crate) fn order(&self) -> &ApprovedOrderRef { &self.order }

    pub(crate) fn fence(&self) -> &gateway::PersonalFence { &self.original }

    pub(crate) fn pending(&self, order: &ApprovedOrderRef, epoch: u64) -> bool {
        self.order == *order && self.epoch == epoch
            && self.delivery.ahead_of(self.applied.max(self.original.reviewed_reports()))
    }

    pub(crate) fn current(&self, order: &ApprovedOrderRef, first_epoch: Option<u64>) -> bool {
        // WouldBlock has no prefix and must still match the original economic cut.
        // After a positive prefix, applying this very order's WriterStarted changes
        // Core. Every fragment still checks delivery, authority, STOP and resources.
        self.order == *order && first_epoch.is_none_or(|epoch| self.epoch == epoch)
            && self.delivery.intact_at(self.applied.max(self.original.reviewed_reports()))
    }
}

pub(super) fn drain_pending(rt: &Runtime) -> bool { !rt.personal_gateway.0.is_empty() }

fn unavailable() -> EconError {
    EconError::Unsupported("PERSONAL_ORDER_UNAVAILABLE")
}

fn bound<'a>(rt: &'a Runtime, id: &str) -> Option<&'a OrderEntry> {
    let a = rt.core().personal_order_ref(id)?;
    let o = rt.core().order(&a.logical_order_id)?;
    (rt.config.manual_orders_authorized()
        && o.strategy == a.strategy_instance
        && o.client_order_id == a.client_order_id
        && o.instrument == a.instrument
        && o.venue == a.venue
        && o.product == a.product
        && o.side == a.side
        && o.auth_generation == a.auth_generation)
        .then_some(o)
}

// Only the fresh successful admission branch may call this, before draining the outbox.
pub(super) fn enqueue(
    rt: &mut Runtime,
    id: &str,
    order: ApprovedOrderRef,
    ticket: Option<MarketTicket>,
) -> Result<()> {
    let seq = rt.core().seq();
    if rt.core().personal_order_sequence(id) != Some(seq)
        || rt.core().pending_event_count() == 0
        || seq <= rt.journal.durable_prefix()
        || rt.core().personal_order_ref(id) != Some(&order)
        || !bound(rt, id).is_some_and(|o| o.state == OrderState::Installed)
        || rt.personal_gateway.0.contains_key(&seq)
    {
        return Err(unavailable());
    }
    let queued = rt.authority.now().ticks_ns;
    let wallet_epoch = if order.product == Product::Perpetual {
        rt.gateway.usdm_scope_epoch()
    } else { None };
    let isolated = super::order_isolation::required(rt);
    // Bind the queue to the post-install projection, as for Worker orders.
    // A risk update during the Journal wait must already see this hold.
    protection::refresh_resource(rt);
    let original = rt.gateway.review_fence(&order, gateway::PlacementSource::Personal { retained: isolated, request: Arc::from(id) });
    rt.personal_gateway.0.insert(seq, Queued {
        id: id.to_owned(), order, ticket, queued, wallet_epoch, isolated, original,
    });
    Ok(())
}

pub(super) fn release_confirmed(rt: &mut Runtime) {
    let durable = rt.journal.durable_prefix();
    while rt
        .personal_gateway
        .0
        .first_key_value()
        .is_some_and(|(seq, _)| *seq <= durable)
    {
        let (seq, Queued { id, order, ticket, queued, wallet_epoch, isolated, original }) =
            rt.personal_gateway.0.pop_first().unwrap();
        let mono = rt.authority.now();
        if !bound(rt, &id).is_some_and(|o| {
            o.state == OrderState::Installed && !o.writer_started && o.venue_order_id.is_none()
        }) || rt.core().personal_order_ref(&id) != Some(&order)
        {
            rt.backpressure = true;
            continue;
        }
        let owner = &order.strategy_instance;
        rt.diagnostics.append(rt.config.status_file.with_extension("personal-timing.jsonl"),
            &Json::object().set("stage",Json::str("durable"))
                .set("logical_order_id",Json::str(order.logical_order_id.hex()))
                .set("journal_wait_ns",Json::int(mono.ticks_ns.saturating_sub(queued)))
                .set("remaining_at_gateway_ns",Json::int(order.deadline_mono_ns.saturating_sub(mono.ticks_ns))));
        // A cleared hold must not silently promote a queued isolated order to
        // the ordinary path after a stop, revocation or replacement of the lane.
        let isolated = isolated || super::order_isolation::required(rt);
        let mut permit = None;
        let mut permit_denied = false;
        let reason = if mono.ticks_ns >= order.deadline_mono_ns {
            Some("DEADLINE_EXPIRED")
        } else if !rt.economic_restore_complete && !rt.restore.personal_review_ready {
            Some("RECOVERY_REVIEW_REQUIRED")
        } else if rt.stopped || rt.core().is_stopped() || rt.gateway.is_stopped()
            || rt.stopped_strategies.contains(owner)
        {
            Some("STOP_CLOSED")
        } else if rt.core().strategy_identity_conflicted(owner) {
            Some("DECISION_IDENTITY_CONFLICT")
        } else if !matches!(rt.send_control, "AUTHORIZED" | "SCOPED_RESTART_AUTHORIZED") {
            Some("AUTHORITY_INVALIDATED")
        } else if order.auth_generation != rt.core().auth_generation()
            || order.auth_generation != rt.gateway.auth_generation()
        {
            Some("STALE_AUTH_GENERATION")
        } else if order.product == Product::Perpetual
            && (wallet_epoch.is_none() || wallet_epoch != rt.gateway.usdm_scope_epoch()) {
            Some("CAPITAL_USDM_WALLET_BINDING")
        } else if rt.backpressure {
            Some("SERVICE_BACKPRESSURE")
        } else if rt.gateway_disconnected {
            Some("GATEWAY_DISCONNECTED")
        } else if journal_admission_blocked(rt) {
            Some("JOURNAL_ADMISSION_BLOCKED")
        } else if rt.protection.uncertain(rt) {
            Some(rt.protection.wait_reason(rt))
        } else {
            let reduction = bound(rt, &id).zip(rt.core().personal_terms(&id)).is_some_and(|(entry, terms)| {
                rt.core().personal_reduction_available(owner, terms, Some(entry)).unwrap_or(false)
            });
            if order.perp_options.reduce_only && !reduction {
                Some("REDUCTION_NOT_PROVEN")
            } else if let Some(reason) = rt.protection.personal_restriction(rt, owner, reduction) {
                Some(reason)
            } else if let Some(reason) = super::order_isolation::installed_dependency(rt, &order) {
                Some(reason)
            } else {
                match Permit::checked(rt, &id, &order, original.clone(), isolated) {
                    Ok(value) => { permit = Some(value); None }
                    Err(reason) => { permit_denied = true; Some(reason) }
                }
            }
        };
        if let Some(reason) = reason {
            if (permit_denied || reason == "RISK_RESTRICTED") && super::defer_selected(rt, &order) {
                rt.personal_gateway.0.insert(seq, Queued { id, order, ticket, queued, wallet_epoch, isolated, original });
                return;
            }
            // Removed exactly once, never handed to the writer. Seal before releasing.
            rt.gateway.seal_order(order.logical_order_id);
            let logical = rt.visible_time(&mono, None);
            let evidence = Json::object()
                .set("request_id", Json::str(id))
                .set("reason", Json::str(reason));
            if order_isolation::update_core(rt, |core| core.install_local_not_sent(
                &order.logical_order_id,
                myrmeon_core::core::LocalNotSentReason::SealedBeforeHandoff,
                &evidence, &logical, &mono,
            )).is_err()
            {
                rt.backpressure = true;
            }
            rt.observe_scoped_responsibility(order.logical_order_id);
        } else {
            let result = rt.gateway.submit_reviewed_placement(
                permit.expect("checked personal placement"), ticket, mono.ticks_ns);
            record_placement_handoff(rt, &order, mono.ticks_ns, result);
        }
        flush_core_events(rt);
    }
}

// A replayed ACK is history, not a fresh venue confirmation. Keep its fills,
// identifiers and revision available for reconciliation without reviving it.
fn retained(rt: &Runtime, o: &OrderEntry) -> bool {
    o.is_open() && super::order_isolation::retained(rt, o.client_order_id.as_str())
}

fn can_cancel(rt: &Runtime, o: &OrderEntry) -> bool {
    !retained(rt, o)
        && matches!(o.state, OrderState::Acked | OrderState::PartiallyFilled)
        && operator::cancellable(o, rt.core().auth_generation())
        && rt.operator_cancel.is_none()
        && risk_dispatch::available(rt)
        && operator::cancellation_allowed(rt, &o.strategy, true)
}

pub(super) fn activity_order(rt: &Runtime, o: &OrderEntry, allow_cancel: bool) -> Json {
    let held = retained(rt, o);
    operator::order_view(rt.core(), o, allow_cancel && !held)
        .set("state", Json::str(if held { "UNKNOWN" } else { o.state.as_str() }))
        .set("client_order_id", Json::str(o.client_order_id.as_str()))
        .set(
            "venue_order_id",
            o.venue_order_id.as_deref().map_or(Json::Null, Json::str),
        )
        .set("venue", Json::str(o.venue.as_str()))
        .set("product", Json::str(o.product.as_str()))
        .set("created_ns", Json::str(o.created_logical_ns.to_string()))
        .set(
            "fills",
            Json::array(o.fills.iter().map(|f| f.to_state_json()).collect()),
        )
}

pub(super) fn orders(rt: &Runtime, id: &str) -> Json {
    Json::array(
        bound(rt, id)
            .map(|o| activity_order(rt, o, can_cancel(rt, o)))
            .into_iter()
            .collect(),
    )
}

fn request_delivery(rt: &Runtime, o: &OrderEntry) -> (&'static str, &'static str, bool) {
    let waiting = rt
        .personal_gateway
        .0
        .values()
        .any(|pending| pending.order.logical_order_id == o.id);
    let (s, d) = match o.state {
        _ if retained(rt, o) => ("UNKNOWN", "POSSIBLY_SENT"),
        OrderState::Installed if waiting => ("INSTALLED", "NOT_STARTED"),
        OrderState::Installed | OrderState::Unknown => ("UNKNOWN", "POSSIBLY_SENT"),
        OrderState::Sent if o.handed_off => ("UNKNOWN", "HANDED_OFF"),
        OrderState::Sent => ("UNKNOWN", "POSSIBLY_SENT"),
        OrderState::ProvenNotSent => ("PROVEN_NOT_SENT", "PROVEN_NOT_SENT"),
        _ => (o.state.as_str(), "CONFIRMED"),
    };
    (s, d, waiting)
}

// Mirror STATUS and activity_order, including retained ACKs and unavailable
// bindings. Do not serialize a timeline or calculate actions for skipped rows.
pub(super) fn pending_review(rt: &Runtime, id: &str, strategy: Option<myrmeon_core::ids::LogicalOrderId>) -> bool {
    if let Some(order) = strategy {
        return rt.core().order(&order).is_none_or(|o| retained(rt, o) || o.state == OrderState::Unknown);
    }
    let Some(sequence) = rt.core().personal_sequence(id) else { return true; };
    if sequence > rt.journal.durable_prefix() { return false; }
    if !rt.config.manual_orders_authorized() { return true; }
    rt.core().personal_order_ref(id).is_some()
        && bound(rt, id).is_none_or(|o| request_delivery(rt, o).0 == "UNKNOWN")
}

pub(super) fn review_queue(rt: &Runtime) -> Json {
    Json::array(rt.personal_gateway.0.keys().map(|seq| Json::str(seq.to_string())).collect())
}

pub(super) fn status(rt: &Runtime, id: &str) -> Result<Json> {
    if !rt.config.manual_orders_authorized() {
        return Err(unavailable());
    }
    let mut row = rt.core().personal_request(id).ok_or_else(unavailable)?;
    let mut actions = Vec::new();
    let request = row.str_field("request")?.to_owned();
    let mut state = request.as_str();
    let mut phase = "REQUEST";
    let mut delivery = row.str_field("write")?.to_owned();
    let mut reserved = false;
    if rt.core().personal_order_ref(id).is_some() {
        let o = bound(rt, id).ok_or_else(unavailable)?;
        let (s, d, waiting) = request_delivery(rt, o);
        state = s;
        delivery = d.into();
        phase = if waiting {
            "JOURNAL"
        } else if s == "UNKNOWN" {
            "RECONCILIATION"
        } else {
            "ORDER"
        };
        reserved = o.reserved_cash.is_positive() || o.reserved_qty.is_positive() || o.reserved_fee.is_positive();
        row = row
            .set("order", Json::str(state))
            .set("order_id", Json::str(o.id.hex()))
            .set(
                "reason",
                match state {
                    "UNKNOWN" => Json::str("RECONCILIATION_PENDING"),
                    "PROVEN_NOT_SENT" => Json::str("PROVEN_NOT_SENT"),
                    _ => Json::Null,
                },
            );
        if can_cancel(rt, o) {
            actions.push(Json::str("CANCEL"));
        }
    } else if state == "WAITING" {
        actions.push(Json::str("WITHDRAW"));
    } else if matches!(state, "REJECTED" | "EXPIRED") {
        let failure = crate::history::admission_failure(row.str_field("reason")?);
        row = row.set("failure", failure);
    }
    Ok(row
        .set("status", Json::str("OK"))
        .set("phase", Json::str(phase))
        .set("state", Json::str(state))
        .set("delivery", Json::str(&delivery))
        .set("write", Json::str(delivery))
        .set("funds_reserved", Json::Bool(reserved))
        .set("actions", Json::array(actions))
        .set("orders", orders(rt, id))
        .set(
            "journal_sequence",
            Json::int(rt.journal.durable_prefix() as i64),
        ))
}

pub(super) fn cancel(rt: &mut Runtime, msg: &Json) -> Result<Json> {
    let req = msg.get("request").ok_or_else(unavailable)?;
    req.config_fields(
        "personal cancel",
        &["operation", "request_id", "order", "order_revision"],
    )?;
    if msg.str_field("principal")? != "private-operator" || req.str_field("operation")? != "CANCEL"
    {
        return Err(unavailable());
    }
    let id = req.str_field("request_id")?;
    let o = bound(rt, id).ok_or_else(unavailable)?;
    if req.str_field("order")? != o.id.hex() {
        return Err(unavailable());
    }
    let revision = Digest::parse_hex(req.str_field("order_revision")?)?;
    let digest = Digest::of_json(req);
    let key = format!("personal-cancel-{}", digest.hex());
    if rt.core().risk_receipt(&key).is_some() {
        return Ok(status(rt, id)?.set("replayed", Json::Bool(true)));
    }
    if !can_cancel(rt, o) {
        return Err(unavailable());
    }
    let (target, owner, generation) = (o.id, o.strategy.clone(), o.auth_generation);
    let mono = rt.authority.now();
    let logical = rt.visible_time(&mono, None);
    let deadline = mono
        .ticks_ns
        .checked_add(rt.config.order_deadline_ns)
        .ok_or_else(unavailable)?;
    let (seq, intent) = order_isolation::update_core(rt, |core| core.operator_cancel(
        &owner, target, generation, revision, &key, digest, deadline, &logical, &mono,
    ))?;
    rt.operator_cancel = intent.map(|v| (seq, v, true));
    risk_dispatch::request(rt, seq);
    flush_core_events(rt);
    Ok(status(rt, id)?.set("submitted_sequence", Json::int(seq as i64)))
}
