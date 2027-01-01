//! Revalidate the scope selected before the Service publishes a restore.
use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Cut {
    epoch: u64,
    authority: u64,
    economics: u64,
    range: Option<Digest>,
    registrations: usize,
}

impl Cut {
    pub(super) fn capture(core: &EconomicCore, epoch: u64) -> Self {
        let registrations = core.personal_markets().len();
        #[cfg(feature = "interval")]
        let registrations = registrations + core.rolling_proofs().len();
        Self {
            epoch,
            authority: core.auth_generation(),
            economics: core.evidence_sequence(),
            range: core.client_range_head().map(|event| event.event_id),
            registrations,
        }
    }
}

pub(super) fn still_current(rt: &Runtime) -> bool {
    let core = rt.core();
    rt.restore.pending_cut == Some(Cut::capture(core, rt.restore.epoch))
        && !rt.backpressure
        && !rt.gateway_disconnected
        && !rt.shutdown.rejected_input()
        && !rt.historical_read_pending
        && core.held_historical_input().is_none()
        && !core.has_unresolved_settlement()
        && core.pending_installations() == 0
        && !core.has_pending_prediction_redemptions()
        && core.external_order_obligations().len() == 0
        && (core.client_range_head().is_none()
            || client_session::applies(&rt.config)
                && !core.client_range_pending()
                && rt
                    .restore
                    .diagnostics
                    .as_ref()
                    .is_some_and(|d| d.bool_field("local_paper_range_covered") == Ok(true))
            || client_session::native::enabled(&rt.config)
                && !core.client_range_pending()
                && rt.stopped
                && rt.gateway.is_stopped()
                && rt
                    .restore
                    .diagnostics
                    .as_ref()
                    .and_then(|d| d.get("recovery_proof"))
                    .is_some_and(|p| {
                        [
                            "reverse_inventory",
                            "local_order_coverage",
                            "account_history",
                        ]
                        .iter()
                        .all(|key| p.bool_field(key) == Ok(true))
                    }))
        && (!rt.restore.personal_liability_only || rt.config.managed_personal_resource_scope())
}

/// Only closed diagnostic codes and ordinal references cross the status boundary.
/// A reference is meaningful only within the current immutable review cut.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Failure {
    pub(crate) code: &'static str,
    stage: &'static str,
    field: &'static str,
    scope: &'static str,
    local_ref: Option<String>,
    retryable: bool,
    position: Option<InstrumentId>,
    pub(crate) external: BTreeSet<Digest>,
}

impl Failure {
    pub(crate) fn read(stage: &'static str, code: &'static str, field: &'static str) -> Self {
        Self { code, stage, field, scope: "ACCOUNT", local_ref: None, retryable: true, position: None, external: BTreeSet::new() }
    }

    pub(crate) fn at(mut self, scope: &'static str, reference: String) -> Self {
        self.scope = scope;
        self.local_ref = Some(reference);
        self
    }

    pub(crate) fn inventory(mut self, instrument: &InstrumentId) -> Self {
        self.scope = "POSITION";
        self.position = Some(instrument.clone());
        self
    }

    pub(crate) fn local(mut self) -> Self {
        self.retryable = false;
        self
    }

    pub(crate) fn project(&self, doc: Json) -> Json {
        doc.set("last_failure", Json::str(self.code))
            .set("stage", Json::str(self.stage))
            .set("field", Json::str(self.field))
            .set("scope", Json::str(self.scope))
            .set("local_ref", self.local_ref.as_deref().map_or(Json::Null, Json::str))
            .set("retryable", Json::Bool(self.retryable))
    }
}

pub(super) use scoped::{initialize, observed_partial, poll, position_conflict, project, refresh, shared_conflict, Review};

fn contradictory(code: &str) -> bool {
    matches!(code,
        "HISTORY_IDENTITY_CONFLICT" | "HISTORY_ID_COLLISION" |
        "HISTORY_AMOUNT_CONFLICT" | "HISTORY_FEE_DENOMINATION" |
        "HISTORY_AMOUNT_INVALID" | "EXTERNAL_WALLET_FILL_UNRESOLVED")
}

// Proof construction has no dispatch, revoke or resume authority. The only
// reader of the result is this writer, on the original durable journal cut.
mod scoped {
    use super::*;
    #[cfg(feature = "polymarket-native")]
    use crate::polymarket::transport::recovery_history::Book;
    use myrmeon_core::oms::{OrderEntry, OrderState};

    #[derive(Default)]
    pub(in crate::service) struct Review {
        pending: Option<thread::JoinHandle<std::result::Result<Verified, Failure>>>,
        // The monitor can finish before the startup hold set is published.
        partials: BTreeMap<String, (u64, Digest, Option<VenueReport>)>,
        // Bounded reason codes only. Never project transport errors or account identifiers.
        last_failure: Option<Failure>,
        blocked: Option<Cut>,
        legacy_missing_position: usize,
        legacy_missing_gross: usize,
        history: History,
        #[cfg(feature = "polymarket-native")]
        funding: Option<(Cut, Instant, thread::JoinHandle<bool>)>,
        retry_at: Option<Instant>,
        failures: u8,
        attempts: u32,
        changed: bool,
    }

    #[derive(Default)]
    struct History {
        pending: Option<(Cut, thread::JoinHandle<std::result::Result<Json, Failure>>)>,
        problem: Option<Failure>,
        conflict: bool,
        positions: BTreeSet<InstrumentId>,
        required: BTreeSet<Digest>,
        release: Option<u64>,
        // Scheduling hints only. Never use an attempt as positive evidence.
        #[cfg(feature = "polymarket-native")]
        attempted: Option<Digest>,
        #[cfg(feature = "polymarket-native")]
        combined: Option<Cut>,
        explicit: bool,
        blocked: Option<Cut>,
        attempts: u32,
        complete: bool,
    }

    const HISTORY: &str = "polymarket-history";

    fn recorded(rt: &Runtime) -> Option<&Json> {
        rt.core().risk_record(HISTORY)?.get("value")
    }

    pub(in crate::service) fn shared_conflict(rt: &Runtime) -> bool {
        rt.recovery_review.history.conflict
            || recorded(rt).is_some_and(|v| v.bool_field("shared_conflict") != Ok(false))
    }

    pub(in crate::service) fn position_conflict(rt: &Runtime, instrument: &InstrumentId) -> bool {
        rt.recovery_review.history.positions.contains(instrument)
            || recorded(rt).and_then(|v| v.get("positions")).and_then(Json::as_array)
                .is_some_and(|rows| rows.iter().any(|id| id.as_str() == Some(instrument.as_str())))
    }

    pub(in crate::service) fn initialize(rt: &mut Runtime) {
        let Some(value) = recorded(rt) else { return; };
        let shared = value.bool_field("shared_conflict") != Ok(false);
        let positions: BTreeSet<_> = value.get("positions").and_then(Json::as_array)
            .into_iter().flatten().filter_map(|id| InstrumentId::new(id.as_str()?).ok()).collect();
        let required: BTreeSet<_> = value.get("unattributed").and_then(Json::as_array)
            .into_iter().flatten().filter_map(|id| Digest::parse_hex(id.as_str()?).ok()).collect();
        let history = &mut rt.recovery_review.history;
        history.conflict |= shared;
        history.required.extend(required);
        history.positions.extend(positions);
        rt.gateway.set_history_conflict(history.conflict, history.positions.clone());
    }

    // Record negative evidence only in the existing economic Journal. A
    // release does not take effect for the Service until its acknowledgement.
    #[cfg(feature = "polymarket-native")]
    fn record_restrictions(rt: &mut Runtime, reason: &'static str, release: bool) -> Result<u64> {
        let state = &rt.recovery_review.history;
        let positions = if release { Vec::new() } else {
            state.positions.iter().map(|id| Json::str(id.as_str())).collect()
        };
        let required: Vec<_> = if release { Vec::new() } else {
            state.required.iter().map(|id| Json::str(id.hex())).collect()
        };
        let mut value = Json::object()
            .set("shared_conflict", Json::Bool(!release && state.conflict))
            .set("positions", Json::array(positions))
            .set("reason", Json::str(reason));
        if !required.is_empty() {
            value = value.set("unattributed", Json::array(required));
        }
        let expected = rt.core().risk_record(HISTORY)
            .map(|row| row.uint_field::<u64>("sequence")).transpose()?.unwrap_or(0);
        if recorded(rt) == Some(&value) {
            return Ok(expected);
        }
        let seq = rt.record_fenced_observation(HISTORY, expected, reason, value)?;
        flush_core_events(rt);
        Ok(seq)
    }

    struct Verified {
        cut: Cut,
        sequence: u64,
        digest: Digest,
        gateway_generation: u64,
        started: Instant,
        orders: Vec<OrderEntry>,
        held: BTreeSet<String>,
        personal_only: bool,
        history: Json,
    }

    /// An ordinary ACK or a fill alone never reaches this path. The restored
    /// monitor must prove an open remainder and an exact set of executions.
    pub(in crate::service) fn observed_partial(rt: &mut Runtime, proof: recovery::PartialOpen) {
        use myrmeon_core::event::VenueReportKind;
        let core = rt.core();
        let Some(order) = core.order(&proof.id) else { return; };
        let client = order.client_order_id.as_str();
        let Some(native) = order.venue_order_id.as_deref().filter(|id| !id.is_empty()) else { return; };
        if !(rt.restore.personal_review_ready && rt.restore.held_orders.contains(client)
            || !rt.restore.personal_review_ready && order_isolation::candidate(&rt.config, &rt.restore))
            || !order.writer_started || order.attempt_id.is_none()
            || !matches!(order.state, OrderState::PartiallyFilled | OrderState::Unknown | OrderState::Acked)
            || order.terminal_cumulative_qty.is_some() || !order.can_start_cancel_attempt()
            || core.order_by_venue_id(&order.instrument, native).is_none_or(|o| o.id != proof.id)
            || !order.filled_qty.is_positive() || order.filled_qty >= order.qty
            || Cash::from(proof.cumulative) != order.filled_qty || order.fills.len() != proof.fills.len()
            || core.order_by_client_id(client).is_none_or(|o| o.id != proof.id)
        { return; }
        let mut booked: BTreeMap<_, _> = order.fills.iter()
            .map(|fill| (fill.native_trade_id.as_str(), fill)).collect();
        let mut total = Cash::ZERO;
        for row in &proof.fills {
            let Some(fill) = row.native_trade_id.as_deref().and_then(|id| booked.remove(id)) else { return; };
            if row.kind != VenueReportKind::PartiallyFilled || row.account != core.config().descriptor.account
                || row.venue != order.venue || row.instrument != order.instrument
                || row.client_order_id != client || row.venue_order_id != native || fill.venue_order_id != native
                || !row.qty.is_positive() || Cash::from(row.qty) != fill.qty || row.price != fill.price
                || row.fee != fill.fee || row.fee_asset != fill.fee_asset
                || fill.claim_position.is_some() && row.claim_position != fill.claim_position
                || fill.trade_occurrence_ns.is_some_and(|time| row.time.ticks_ns != time)
            { return; }
            let mut amount = fill.gross_quote;
            #[cfg(feature = "polymarket-native")]
            if order.product == Product::PredictionClaim {
                amount = crate::polymarket::transport::recovery_history::posted_amount(order.side, fill).ok();
                if amount.is_none() { return; }
            }
            if amount != row.gross_quote { return; }
            let Ok(next) = total.checked_add(fill.qty) else { return; };
            total = next;
        }
        if !booked.is_empty() || total != order.filled_qty { return; }
        // A resumed tracker can leave an old identity-only ACK on a booked
        // partial. Reuse the Core's state correction after all checks below.
        let correction = (order.state != OrderState::PartiallyFilled).then(|| VenueReport {
            kind: VenueReportKind::Accepted, native_trade_id: None, gross_quote: None, claim_position: None,
            price: Price::ZERO, qty: Qty::ZERO, fee: Cash::ZERO,
            provenance: myrmeon_core::oms::RECOVERED_PARTIAL_OPEN.into(), ..proof.fills[0].clone()
        });
        let key = client.to_owned();
        let entry = (core.seq(), Digest::of_json(&order.to_state_json()), correction);
        rt.recovery_review.partials.insert(key, entry);
        publish_partials(rt);
    }

    fn publish_partials(rt: &mut Runtime) {
        if !rt.restore.personal_review_ready || rt.recovery_review.partials.is_empty()
            || rt.journal_integrity_fault.is_some() || rt.journal_invalid_batch
            || rt.shutdown.rejected_input() || rt.shutdown.reports_pending() || rt.historical_read_pending
        { return; }
        let durable = rt.journal.durable_prefix();
        let mut pending = std::mem::take(&mut rt.recovery_review.partials);
        pending.retain(|client, (sequence, revision, correction)| {
            if !rt.restore.held_orders.contains(client) { return false; }
            if *sequence > durable { return true; }
            let Some(order) = rt.core().order_by_client_id(client) else { return false; };
            if Digest::of_json(&order.to_state_json()) != *revision { return false; }
            if order.product == Product::Perpetual && !rt.protection.reverse_open(rt, order) {
                return true;
            }
            if let Some(mut report) = correction.take() {
                let mono = rt.authority.now();
                let logical = rt.visible_time(&mono, None);
                report.time = logical.clone();
                if order_isolation::update_core(rt, |core| core.apply_report(&report, &logical, &mono)).is_err() {
                    return false;
                }
                flush_core_events(rt);
                let Some(current) = rt.core().order_by_client_id(client) else { return false; };
                *sequence = rt.core().seq();
                *revision = Digest::of_json(&current.to_state_json());
                return current.state == OrderState::PartiallyFilled;
            }
            if order.state == OrderState::PartiallyFilled {
                // No balance, fee, grant, STOP, cancellation or independent
                // watch restriction is changed by this observation.
                rt.restore.held_orders.remove(client);
            }
            false
        });
        rt.recovery_review.partials = pending;
    }

    fn eligible(rt: &Runtime) -> bool {
        order_isolation::candidate(&rt.config, &rt.restore)
            && !rt.restore.personal_review_ready
            && !rt.restore.reconciled_in_memory
            && order_isolation::current(rt)
            && rt.stopped
            && rt.gateway.is_stopped()
            && shutdown::durable_head(rt)
    }

    fn snapshot(rt: &Runtime, blocker: &mut Option<&'static str>) -> Option<Verified> {
        let core = rt.core();
        // This projection is created in memory by the current verified replay.
        // Files published for external diagnostics never flow back into it.
        let ids = rt
            .restore
            .diagnostics
            .as_ref()?
            .get("liability_recovery")?
            .get("expected_order_ids")?
            .as_array()?;
        let original: BTreeSet<_> = ids.iter().map(Json::as_str).collect::<Option<_>>()?;
        if original.is_empty()
            || original.len() != ids.len()
            || core
                .recovery_obligations()
                .any(|o| !original.contains(o.client_order_id.as_str()))
        {
            return None;
        }
        let diagnostics = rt.restore.diagnostics.as_ref()?;
        let rows = diagnostics
            .get("liability_recovery")?
            .get("orders")?
            .as_array()?;
        let mut missing = BTreeSet::new();
        let mut seen = BTreeSet::new();
        for row in rows {
            let id = row.str_field("client_order_id").ok()?;
            if !original.contains(id) || !seen.insert(id) {
                return None;
            }
            match row.str_field("status").ok()? {
                "UNKNOWN" => {
                    missing.insert(id);
                }
                "OPEN" | "TERMINAL" => (),
                _ => return None,
            }
        }
        if original != seen {
            return None;
        }
        let prediction = rt.config.managed_personal_resource_scope();
        let mut held = BTreeSet::new();
        let mut orders = Vec::with_capacity(ids.len());
        for id in original {
            let order = core.order_by_client_id(id)?;
            if order.client_order_id.as_str() != id
                || order.is_open() && prediction && !order.writer_started
                || !order.is_open() && recovery::order_needs_recovery_observation(core, order)
            {
                return None;
            }
            if order.is_open()
                && (missing.contains(id)
                    || !matches!(order.state, OrderState::Acked | OrderState::PartiallyFilled))
            {
                held.insert(id.to_owned());
            }
            orders.push(order.clone());
        }
        if let Err(reason) = rt.core().checked_order_scope(&held) {
            *blocker = Some(reason);
            return None;
        }
        let personal_only = !prediction
            || !held.is_empty()
            || diagnostics.bool_field("can_recheck_personal") != Ok(true);
        if prediction && personal_only {
            let holds = core.prediction_recovery_holds()?;
            if !held
                .iter()
                .all(|id| holds.iter().any(|h| h.client_order_id == *id))
            {
                return None;
            }
        }
        Some(Verified {
            held,
            personal_only,
            cut: Cut::capture(core, rt.restore.epoch),
            sequence: core.seq(),
            digest: core.last_event_id()?,
            gateway_generation: rt.gateway.auth_generation(),
            started: Instant::now(),
            orders,
            history: Json::Null,
        })
    }

    fn confirm(rt: &mut Runtime, verified: Verified) -> bool {
        if !eligible(rt)
            || verified.started.elapsed() > Duration::from_secs(30)
            || verified.cut != Cut::capture(rt.core(), rt.restore.epoch)
            || verified.sequence != rt.core().seq()
            || Some(verified.digest) != rt.core().last_event_id()
            || verified.gateway_generation != rt.gateway.auth_generation()
        {
            return false;
        }
        #[cfg(feature = "polymarket-native")]
        if rt.config.managed_personal_resource_scope() {
            capital::confirm_rechecked_funding(rt);
        }
        if verified.personal_only {
            if rt.config.managed_personal_resource_scope()
                && (shared_conflict(rt) || !rt.protection.restart_matched(rt)
                    || !rt.protection.holds_verified(rt, None))
            {
                return false;
            }
            if !still_bound(rt, &verified) || protection::prepare_personal_review(rt).is_err() {
                return false;
            }
            // Keep the old order unchanged. Manual resumption requires its own
            // approval. A Worker needs its separate predecessor and grant proof.
            rt.restore.held_orders = verified.held;
            rt.restore.personal_review_ready = true;
            rt.restore.reason = "ORDER_RESERVES_RETAINED".into();
            let before = rt.restore.diagnostics.take().unwrap();
            let detail = rt
                .restore
                .with_proof(project(rt, before))
                .set("status", Json::str(rt.restore.recovery_status()))
                .set("reason", Json::str(&rt.restore.reason))
                .set(
                    "recheck_durable_prefix",
                    Json::int(verified.sequence as i64),
                )
                .set("recheck_digest", Json::str(verified.digest.hex()))
                .set("recheck_current_history", verified.history);
            rt.restore.diagnostics = Some(detail.clone());
            capital::restore_workers(rt);
            rt.diagnostics.snapshot(
                rt.config.status_file.with_extension("recovery.json"),
                &detail,
            );
            write_status(rt);
            return true;
        }
        // Retain startup failures as historical facts. Only the current order
        // proof changes. Account history and reverse inventory remain unproved.
        let Some(before) = rt.restore.diagnostics.take() else {
            return false;
        };
        let open = verified.orders.iter().filter(|row| row.is_open()).count();
        let rows = verified
            .orders
            .iter()
            .map(|row| {
                recovery::RecoveryOrderObservation {
                    client_order_id: row.client_order_id.as_str().to_owned(),
                    venue_order_id: row.venue_order_id.clone(),
                    native_trade_ids: row
                        .fills
                        .iter()
                        .map(|f| f.native_trade_id.clone())
                        .collect(),
                    state: if row.is_open() {
                        recovery::RecoveryOrderState::Open
                    } else {
                        recovery::RecoveryOrderState::Terminal
                    },
                    issue: None,
                }
                .to_json()
            })
            .collect();
        let first = before
            .get("liability_recovery")
            .cloned()
            .unwrap_or_else(Json::object);
        // The original attempt remains inspectable. Report only outstanding
        // account differences in the current view after verifying every id.
        let previous_differences = before
            .get("witness_differences")
            .cloned()
            .unwrap_or_else(|| Json::array(Vec::new()));
        let resolved: BTreeSet<_> = first
            .get("issues")
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
            .filter_map(Json::as_str)
            .collect();
        let differences = previous_differences
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| !row.as_str().is_some_and(|s| resolved.contains(s)))
            .cloned()
            .collect();
        let proof = before
            .get("recovery_proof")
            .cloned()
            .unwrap_or_else(Json::object)
            .set("local_order_coverage", Json::Bool(true));
        let liability = first
            .clone()
            .set("status", Json::str("RECOVERED"))
            .set("complete", Json::Bool(true))
            .set("narrow_personal_recovery_eligible", Json::Bool(true))
            .set("open_count", Json::int(open as i64))
            .set(
                "terminal_count",
                Json::int((verified.orders.len() - open) as i64),
            )
            .set("unknown_count", Json::int(0))
            .set("issues", Json::array(Vec::new()))
            .set("orders", Json::array(rows));
        rt.restore.personal_liability_only = true;
        rt.restore.pending_cut = Some(verified.cut);
        rt.restore.correction_end = verified.sequence;
        rt.restore.reconciled_in_memory = true;
        let startup_history = before
            .get("wallet_fill_history")
            .cloned()
            .unwrap_or(Json::Null);
        let before = before
            .set("startup_wallet_fill_history", startup_history)
            .set("wallet_fill_history", verified.history);
        let startup = before
            .get("wallet_open_inventory")
            .cloned()
            .unwrap_or(Json::Null);
        let current = recovery::WalletOpenInventory::Observed {
            open_count: open,
            external: Vec::new(),
        };
        let before = current.diagnostics(before.set("startup_wallet_open_inventory", startup), 0);
        rt.restore.diagnostics = Some(
            rt.restore
                .with_proof(before)
                .set("startup_liability_recovery", first)
                .set("startup_witness_differences", previous_differences)
                .set("witness_differences", Json::array(differences))
                .set("unknown_open_orders", Json::int(0))
                .set("can_recheck_personal", Json::Bool(false))
                .set("liability_recovery", liability)
                .set("liability_recovered", Json::Bool(true))
                .set("narrow_personal_recovery_eligible", Json::Bool(true))
                .set("recovery_proof", proof)
                .set(
                    "recheck_durable_prefix",
                    Json::int(verified.sequence as i64),
                )
                .set("recheck_digest", Json::str(verified.digest.hex())),
        );
        publish_recovery_progress(rt);
        rt.economic_restore_complete
    }

    fn still_bound(rt: &Runtime, verified: &Verified) -> bool {
        snapshot(rt, &mut None).is_some_and(|again| {
            again.held == verified.held && again.personal_only == verified.personal_only
        })
    }

    pub(in crate::service) fn project(rt: &Runtime, value: Json) -> Json {
        let state = &rt.recovery_review;
        if !rt.restore.personal_review_ready
            && state.attempts == 0
            && !shared_conflict(rt)
            && state.history.positions.is_empty()
            && !order_isolation::candidate(&rt.config, &rt.restore)
        {
            return value;
        }
        let retained = rt
            .restore
            .held_orders
            .iter()
            .filter(|id| {
                rt.core()
                    .order_by_client_id(id)
                    .is_some_and(|o| o.is_open())
            })
            .count();
        let delay = state
            .retry_at
            .map(|at| at.saturating_duration_since(Instant::now()).as_millis() as i64)
            .unwrap_or(0);
        let result = if shared_conflict(rt) {
            "SHARED_PROOF_REQUIRED"
        } else if rt.restore.personal_review_ready {
            "RESERVES_RETAINED"
        } else if rt.economic_restore_complete {
            "RECONCILED"
        } else if state.pending.is_some() {
            "CHECKING"
        } else if state.blocked.is_some() {
            "AWAITING_EVIDENCE"
        } else if state.changed {
            "EVIDENCE_CHANGED"
        } else if delay > 0 {
            "RETRY_PENDING"
        } else {
            "SHARED_PROOF_REQUIRED"
        };
        let reviewed = rt.restore.personal_review_ready || rt.economic_restore_complete;
        let dependency = if result == "SHARED_PROOF_REQUIRED" {
            order_isolation::shared_dependency(rt)
        } else { None };
        let summary = Json::object()
            .set("shared_dependency", dependency.map_or(Json::Null, Json::str))
            .set("held_count", Json::int(retained as i64))
            .set("retrying", Json::Bool(state.pending.is_some() || delay > 0))
            .set("attempts", Json::int(i64::from(state.attempts)))
            .set("retry_after_ms", Json::int(delay))
            .set("legacy_missing_position", Json::int(state.legacy_missing_position as i64))
            .set("legacy_missing_gross", Json::int(state.legacy_missing_gross as i64))
            .set("last_result", Json::str(result));
        let history = &state.history;
        let history_status = if shared_conflict(rt) || !history.positions.is_empty() { "CONFLICT" }
            else if history.complete { "VERIFIED" }
            else if history.pending.is_some() { "CHECKING" }
            else if history.blocked.is_some() { "AWAITING_EVIDENCE" }
            else { "PENDING" };
        let summary = summary
            .set("history_status", Json::str(history_status))
            .set("history_attempts", Json::int(i64::from(history.attempts)))
            .set("history_retry_after_ms", Json::int(0))
            .set("history_shared_conflict", Json::Bool(shared_conflict(rt)));
        let problem = if reviewed || history.conflict {
            history.problem.as_ref()
        } else {
            state.last_failure.as_ref().filter(|_| state.pending.is_none())
        };
        let summary = match problem {
            Some(failure) => failure.project(summary),
            _ => summary.set("last_failure", Json::Null).set("stage", Json::Null)
                .set("field", Json::Null).set("scope", Json::Null).set("local_ref", Json::Null)
                .set("retryable", Json::Bool(false)),
        };
        value.set("order_isolation", summary)
    }

    // A caller must have passed the existing read-only writer-instance check.
    // Do not allow a polling status reader to defeat transient error backoff.
    pub(in crate::service) fn refresh(rt: &mut Runtime) {
        rt.recovery_review.blocked = None;
        let history = &mut rt.recovery_review.history;
        if rt.recovery_review.pending.is_none() && history.pending.is_none()
            && history.release.is_none() && !history.complete {
            history.blocked = None;
            history.explicit = true;
        }
    }

    impl Review {
        #[cfg(all(test, feature = "polymarket-native"))]
        pub(in crate::service) fn completed_history(&mut self, cut: Cut, result: std::result::Result<Json, Failure>) {
            let job = thread::spawn(move || result);
            while !job.is_finished() {
                thread::yield_now();
            }
            self.history.pending = Some((cut, job));
        }

        #[cfg(all(test, feature = "polymarket-native"))]
        pub(in crate::service) fn completed_funding(&mut self, cut: Cut, verified: bool) {
            let job = thread::spawn(move || verified);
            while !job.is_finished() {
                thread::yield_now();
            }
            self.funding = Some((cut, Instant::now(), job));
        }

        fn failed(&mut self, failure: Failure) {
            if failure.retryable {
                self.defer();
            }
            self.last_failure = Some(failure);
        }

        fn waiting(&mut self, cut: Cut) -> bool {
            if self.blocked == Some(cut) {
                return true;
            }
            self.blocked = None;
            false
        }

        fn defer(&mut self) {
            self.failures = self.failures.saturating_add(1);
            self.retry_at = Some(Instant::now() + Duration::from_secs(1 << self.failures.min(5)));
        }
    }

    // A startup wallet timeout can occur even on an otherwise complete
    // replay. Repeat the same read without reopening a stopped writer.
    #[cfg(feature = "polymarket-native")]
    fn poll_funding(rt: &mut Runtime) {
        if let Some((_, _, job)) = &rt.recovery_review.funding {
            if !job.is_finished() {
                return;
            }
            let (cut, start, job) = rt.recovery_review.funding.take().unwrap();
            if matches!(job.join(), Ok(true))
                && start.elapsed() <= Duration::from_secs(30)
                && cut == Cut::capture(rt.core(), rt.restore.epoch)
                && capital::needs_funding_check(rt)
                && !rt.shutdown.active()
                && rt.journal_integrity_fault.is_none()
                && !rt.gateway_disconnected
            {
                capital::confirm_rechecked_funding(rt);
                rt.recovery_review.retry_at = None;
                write_status(rt);
            } else {
                rt.recovery_review.defer();
            }
            return;
        }
        if !capital::needs_funding_check(rt)
            || rt.shutdown.active()
            || rt
                .recovery_review
                .retry_at
                .is_some_and(|at| Instant::now() < at)
        {
            return;
        }
        let Some(venue) = rt.prediction_transport.clone() else {
            return;
        };
        let cut = Cut::capture(rt.core(), rt.restore.epoch);
        let start = Instant::now();
        if let Ok(job) = thread::Builder::new()
            .name("wallet-proof".into())
            .spawn(move || venue.verify_funding_inventory().is_ok())
        {
            rt.recovery_review.funding = Some((cut, start, job));
        } else {
            rt.recovery_review.defer();
        }
    }

    #[cfg(feature = "polymarket-native")]
    fn history_failure(rt: &mut Runtime, cut: Cut, issue: Failure) {
        let shared = contradictory(issue.code);
        if shared || issue.position.is_some() {
            let history = &mut rt.recovery_review.history;
            let position_added = issue.position.clone().is_some_and(|id| history.positions.insert(id));
            let previous = history.required.len();
            history.required.extend(issue.external.iter().copied());
            let changed = (shared && !history.conflict) || position_added || previous != history.required.len();
            history.conflict |= shared;
            if changed {
                rt.gateway.set_history_conflict(history.conflict, history.positions.clone());
                if record_restrictions(rt, issue.code, false).is_err() {
                    observe_journal_failure(rt, "HISTORY_RESTRICTION_RECORD_FAILED");
                }
            }
        }
        let history = &mut rt.recovery_review.history;
        history.blocked = Some(cut);
        // Never replace a known conflict with a later read failure.
        if !history.conflict || contradictory(issue.code) {
            history.problem = Some(issue);
        }
    }

    // Only posted fills and held order bindings can change the input to
    // the background audit. A restart, status read, new grant or a new
    // unrelated unfilled order must not buy another wallet-wide scan.
    #[cfg(feature = "polymarket-native")]
    fn history_key(rt: &Runtime, held_ids: &BTreeSet<String>) -> Digest {
        // Journal fills are append-only within one account origin. Avoid
        // walking settled history every time unrelated economics change.
        let rows = rt.core().recovery_obligations().filter_map(|order| {
            let held = order.is_open() && (order.state == OrderState::Unknown
                || held_ids.contains(order.client_order_id.as_str()));
            held.then(|| Json::object().set("id", Json::str(order.id.hex()))
                .set("venue", order.venue_order_id.as_deref().map_or(Json::Null, Json::str)))
        }).collect();
        Digest::of_json(&Json::object()
            .set("account", Json::str(&rt.config.account))
            .set("origin", Json::str(rt.config.account_origin.hex()))
            .set("fills", Json::int(rt.core().metrics().fills as i64))
            .set("held_v1", Json::array(rows)))
    }

    #[cfg(feature = "polymarket-native")]
    impl History {
        fn begin(&mut self, cut: Cut, path: &Path, key: Digest) -> bool {
            if self.attempted.is_none() {
                self.attempted = jsonutil::load(path).ok()
                    .and_then(|doc| Digest::parse_hex(doc.str_field("attempt").ok()?).ok());
            }
            if !self.explicit && self.attempted == Some(key) {
                self.blocked = Some(cut);
                return false;
            }
            self.explicit = false;
            self.blocked = None;
            self.attempted = Some(key);
            self.attempts = self.attempts.saturating_add(1);
            true
        }

        fn remember(path: &Path, key: Digest) -> std::result::Result<(), Failure> {
            jsonutil::save_durable(path, &Json::object().set("attempt", Json::str(key.hex())))
                .map_err(|_| Failure::read("LOCAL_HISTORY", "HISTORY_ATTEMPT_UNAVAILABLE", "evidence").local())
        }
    }

    /// A separate audit cannot release a reserve, mark an order terminal,
    /// install a grant or complete economic restoration. Only a proved
    /// contradiction can veto an otherwise independent current decision.
    #[cfg(feature = "polymarket-native")]
    fn poll_history(rt: &mut Runtime) {
        let cut = Cut::capture(rt.core(), rt.restore.epoch);
        let state = &mut rt.recovery_review.history;
        if let Some(seq) = state.release {
            if rt.journal.durable_prefix() >= seq {
                state.release = None;
                state.conflict = false;
                state.positions.clear();
                state.required.clear();
                rt.gateway.set_history_conflict(false, BTreeSet::new());
                state.complete = true;
                state.problem = None;
            }
            return;
        }
        if let Some((_, job)) = &state.pending {
            if !job.is_finished() {
                return;
            }
            let (original, job) = state.pending.take().unwrap();
            let result = job.join();
            if cut != original {
                return;
            }
            match result {
                Ok(Ok(doc)) => {
                    if state.conflict || !state.positions.is_empty() {
                        match record_restrictions(rt, "HISTORY_RECHECK_MATCHED", true) {
                            Ok(seq) => rt.recovery_review.history.release = Some(seq),
                            Err(_) => observe_journal_failure(rt, "HISTORY_RESTRICTION_RELEASE_FAILED"),
                        }
                    } else {
                        state.complete = true;
                        state.problem = None;
                    }
                    if let Some(before) = rt.restore.diagnostics.take() {
                        rt.restore.diagnostics = Some(before.set("recheck_wallet_fill_history", doc));
                    }
                }
                Ok(Err(issue)) => history_failure(rt, cut, issue),
                Err(_) => history_failure(rt, cut,
                    Failure::read("CHAIN_RECEIPTS", "REVIEW_WORKER_FAILED", "worker")),
            }
            return;
        }
        if state.complete || state.blocked == Some(cut) || rt.shutdown.active() {
            return;
        }
        let Some(venue) = rt.prediction_transport.clone() else { return; };
        let path = rt.config.status_file.with_extension("history-attempt.json");
        let key = history_key(rt, &rt.restore.held_orders);
        if !rt.recovery_review.history.begin(cut, &path, key) { return; }
        let book = match Book::snapshot(rt.core()) {
            Ok(book) => book,
            Err(failure) => return history_failure(rt, cut, failure),
        };
        rt.recovery_review.legacy_missing_position = book.missing_position;
        rt.recovery_review.legacy_missing_gross = book.missing_gross;
        let reserved: Vec<_> = rt.core().recovery_obligations()
            .filter(|order| order.is_open() && (order.state == OrderState::Unknown
                || rt.restore.held_orders.contains(order.client_order_id.as_str())))
            .cloned().collect();
        let required = rt.recovery_review.history.required.clone();
        match thread::Builder::new().name("recovery-history".into())
            .spawn(move || {
                History::remember(&path, key)?;
                venue.audit_history(book, &reserved, &required)
            })
        {
            Ok(job) => rt.recovery_review.history.pending = Some((cut, job)),
            Err(_) => history_failure(rt, cut,
                Failure::read("CHAIN_RECEIPTS", "REVIEW_WORKER_FAILED", "worker")),
        }
    }

    pub(in crate::service) fn poll(rt: &mut Runtime) {
        publish_partials(rt);
        #[cfg(feature = "polymarket-native")]
        if rt.config.managed_personal_resource_scope() {
            if shared_conflict(rt) || rt.recovery_review.history.release.is_some()
                || (rt.economic_restore_complete && !rt.recovery_review.history.positions.is_empty())
            {
                poll_history(rt);
                return;
            }
        }
        #[cfg(feature = "polymarket-native")]
        if rt.economic_restore_complete && rt.restore.epoch > 1 {
            poll_funding(rt);
            return;
        }
        #[cfg(feature = "polymarket-native")]
        if rt.restore.personal_review_ready && rt.config.managed_personal_resource_scope() {
            poll_history(rt);
            return;
        }
        if let Some(job) = &rt.recovery_review.pending {
            if !job.is_finished() {
                return;
            }
            let job = rt.recovery_review.pending.take().unwrap();
            #[cfg(feature = "polymarket-native")]
            let combined = rt.recovery_review.history.combined.take();
            match job.join() {
                Ok(Ok(candidate)) => {
                    if confirm(rt, candidate) {
                        rt.recovery_review.last_failure = None;
                    } else {
                        rt.recovery_review.changed = true;
                        rt.recovery_review.failed(Failure::read("FINAL_REVALIDATION", "REVIEW_BINDING_CHANGED", "evidence"));
                    }
                }
                #[cfg(feature = "polymarket-native")]
                Ok(Err(issue)) if combined.is_some() => {
                    let cut = combined.unwrap();
                    rt.recovery_review.blocked = Some(cut);
                    rt.recovery_review.last_failure = Some(issue.clone());
                    history_failure(rt, cut, issue);
                }
                Ok(Err(code)) => rt.recovery_review.failed(code),
                Err(_) => rt.recovery_review.failed(Failure::read("FINAL_REVALIDATION", "REVIEW_WORKER_FAILED", "worker")),
            }
            return;
        }
        if rt
            .recovery_review
            .retry_at
            .is_some_and(|at| Instant::now() < at)
            || !eligible(rt)
        {
            return;
        }
        let cut = Cut::capture(rt.core(), rt.restore.epoch);
        if rt.recovery_review.waiting(cut) {
            return;
        }
        rt.recovery_review.retry_at = None;
        rt.recovery_review.changed = false;
        rt.recovery_review.legacy_missing_position = 0;
        rt.recovery_review.legacy_missing_gross = 0;
        rt.recovery_review.attempts = rt.recovery_review.attempts.saturating_add(1);
        let mut blocker = None;
        let Some(mut candidate) = snapshot(rt, &mut blocker) else {
            rt.recovery_review.blocked = Some(cut);
            rt.recovery_review.failed(Failure::read("ORDER_BINDING", blocker.unwrap_or("ORDER_HOLDS_UNVERIFIED"), "order_holds").local());
            return;
        };
        if rt.config.binance.is_some() {
            if !rt.protection.binance_liabilities_matched(rt) {
                rt.recovery_review.failed(Failure::read("OPEN_INVENTORY", "ACCOUNT_RESOURCES_UNVERIFIED", "funding_inventory"));
            } else if !confirm(rt, candidate) {
                rt.recovery_review.changed = true;
                rt.recovery_review.failed(Failure::read("FINAL_REVALIDATION", "REVIEW_BINDING_CHANGED", "evidence"));
            } else {
                rt.recovery_review.last_failure = None;
            }
            return;
        }
        #[cfg(feature = "polymarket-native")]
        {
            let Some(venue) = rt.prediction_transport.clone() else {
                rt.recovery_review.failed(Failure::read("OPEN_INVENTORY", "REVIEW_SOURCE_UNAVAILABLE", "worker"));
                return;
            };
            // The startup report is an immutable, internally generated
            // witness. Absence is not a contradiction. An observed conflict
            // still needs full proof before the current-only lane can open.
            let startup = rt.restore.diagnostics.as_ref()
                .and_then(|doc| doc.get("wallet_fill_history"))
                .and_then(|doc| doc.get("last_failure")).and_then(Json::as_str);
            let conflict = startup.is_some_and(contradictory);
            if startup.is_some_and(|code| matches!(code, "HISTORY_POSITION_INVALID" |
                "HISTORY_POSITION_CONFLICT" | "HISTORY_PRICE_MISMATCH"))
                && rt.recovery_review.history.positions.is_empty()
            {
                if let Err(failure) = Book::snapshot(rt.core()) {
                    history_failure(rt, cut, failure);
                    return;
                }
            }
            let book = if candidate.personal_only && !conflict {
                None
            } else {
                // A full review also includes a wallet-wide history read.
                // Apply the same once-per-evidence rule before starting it.
                let path = rt.config.status_file.with_extension("history-attempt.json");
                let key = history_key(rt, &candidate.held);
                if !rt.recovery_review.history.begin(cut, &path, key) {
                    rt.recovery_review.blocked = Some(cut);
                    return;
                }
                let book = match Book::snapshot(rt.core()) {
                    Ok(book) => book,
                    Err(failure) => {
                        rt.recovery_review.blocked = Some(cut);
                        rt.recovery_review.failed(failure);
                        return;
                    }
                };
                rt.recovery_review.legacy_missing_position = book.missing_position;
                rt.recovery_review.legacy_missing_gross = book.missing_gross;
                Some((book, path, key))
            };
            rt.recovery_review.history.combined = book.as_ref().map(|_| cut);
            rt.recovery_review.pending = thread::Builder::new()
                .name("recovery-proof".into())
                .spawn(move || {
                    candidate.history = match book {
                        Some((book, path, key)) => {
                            History::remember(&path, key)?;
                            venue.review_wallet(&candidate.orders, book, &candidate.held)?
                        }
                        None => venue.review_current(&candidate.orders, &candidate.held)?,
                    };
                    Ok(candidate)
                })
                .ok();
        }
        if rt.recovery_review.pending.is_none() {
            rt.recovery_review.failed(Failure::read("FINAL_REVALIDATION", "REVIEW_WORKER_FAILED", "worker"));
        }
    }

    #[cfg(feature = "polymarket-native")]
    #[test]
    fn recovery_review_history_once_per_evidence_even_after_restart() {
        let path = std::env::temp_dir().join(format!("myrmeon-attempt-{}-{}.json",
            std::process::id(), jsonutil::now_ns()));
        let cut = Cut { epoch: 4, authority: 7, economics: 8, range: None, registrations: 0 };
        let key = Digest::of(b"held");
        let mut history = History::default();
        assert!(history.begin(cut, &path, key));
        History::remember(&path, key).unwrap();
        let other = Cut { epoch: 5, authority: 8, economics: 10, ..cut };
        assert!(!history.begin(other, &path, key));
        let mut replay = History::default();
        assert!(!replay.begin(other, &path, key));
        assert_eq!(replay.blocked, Some(other));
        replay.explicit = true;
        assert!(replay.begin(other, &path, key));
        assert!(!replay.begin(other, &path, key));
        assert!(replay.begin(other, &path, Digest::of(b"new fill")));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn recovery_review_only_proved_shared_disputes_can_veto_independent_cash() {
        for code in ["HISTORY_IDENTITY_CONFLICT", "HISTORY_ID_COLLISION", "HISTORY_AMOUNT_CONFLICT",
            "HISTORY_FEE_DENOMINATION", "EXTERNAL_WALLET_FILL_UNRESOLVED"] {
            assert!(contradictory(code));
        }
        for code in ["ORDER_BINDING_UNVERIFIED", "HISTORY_POSITION_INVALID", "HISTORY_POSITION_CONFLICT",
            "HISTORY_PRICE_MISMATCH", "HISTORY_RECEIPT_MISSING", "TRADE_PAGES_INCOMPLETE",
            "WALLET_EXECUTION_CONFLICT", "WALLET_LOGS_UNVERIFIED", "HISTORY_CAPACITY"] {
            assert!(!contradictory(code));
        }
        let bad = Failure::read("CHAIN_RECEIPTS", "HISTORY_POSITION_CONFLICT", "claim_position")
            .inventory(&InstrumentId::new("pm.private").unwrap());
        assert!(!bad.project(Json::object()).canonical_string().contains("pm.private"));
        assert_eq!(bad.scope, "POSITION");
    }

    #[test]
    fn recovery_review_local_failure_waits_for_new_cut_and_reads_back_off() {
        let cut = Cut { epoch: 4, authority: 7, economics: 8, range: None, registrations: 0 };
        let mut review = Review { blocked: Some(cut), ..Default::default() };
        review.failed(Failure::read("LOCAL_HISTORY", "HISTORY_ID_COLLISION", "native_trade_id").local());
        assert!(review.waiting(cut));
        assert!(review.retry_at.is_none());
        assert!(!review.waiting(Cut { economics: 9, ..cut }));
        assert!(review.blocked.is_none());
        review.failed(Failure::read("TRADE_PAGES", "TRADE_PAGES_INCOMPLETE", "next_cursor"));
        let first = review.retry_at.unwrap();
        review.failed(Failure::read("TRADE_PAGES", "TRADE_PAGES_INCOMPLETE", "next_cursor"));
        assert!(review.retry_at.unwrap() > first);
    }
}
