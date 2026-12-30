//! A local PAPER writer can keep using the confirmed interval while the
//! Journal accepts a successor. Only a durable ACK and epoch pin activate it.
use super::{
    flush_core_events, jsonutil, Digest, DomainEvent, EconomicCore, Json, Mode, RestoreState,
    Runtime, ServiceConfig,
};
use crate::recovery::PaperRange;
use crate::journal::paper_namespace::{Owner, FIELD as OWNER};
use myrmeon_core::core::{ClientIdFormat, ClientRangeRequest};
use myrmeon_core::ids::{Product, CLIENT_ORDER_ID_MAX_LEN};
use myrmeon_core::time::AuthorityClock;

pub(super) const FIELD: &str = "paper_client_ids";

pub(super) mod native;

pub(super) fn identity(config: &ServiceConfig) -> super::Result<Owner> {
    if native::enabled(config) {
        native::validate(config)?;
        return Ok(Owner::new(
            &super::recovery::RecoveryConfig::stream_id_for_risk_domain(&config.risk_domain),
            &config.account, &config.venue_name, &config.client_namespace, &config.logical_run,
            config.account_origin, true,
        )?.native());
    }
    if config.mode != Mode::Paper || config.binance.is_some() || config.polymarket.is_some() {
        return Err(super::EconError::Unsupported("invalid PAPER namespace scope"));
    }
    Owner::new(
        &super::recovery::RecoveryConfig::stream_id_for_risk_domain(&config.risk_domain),
        &config.account, &config.venue_name, &config.client_namespace, &config.logical_run,
        config.account_origin, applies(config),
    )
}

pub(super) mod handoff;
pub(super) mod registration;

pub(super) fn applies(config: &ServiceConfig) -> bool {
    config.mode == Mode::Paper
        && config.product == Product::Spot
        && config.binance.is_none()
        && config.polymarket.is_none()
        && config
            .venue_addr
            .parse::<std::net::SocketAddr>()
            .is_ok_and(|s| s.ip().is_loopback())
        && config.recovery.as_ref().is_some_and(|r| {
            r.bool_field("ordinary_paper_restart") == Ok(true)
                && r.bool_field("paper_client_range") == Ok(true)
                && r.get("account_authority")
                    .is_none_or(|a| a.as_str() == Some("CLOSED_LOCAL_SIMULATOR"))
                && r.get("account_witness").is_none()
        })
}

#[derive(Clone, Copy)]
pub(super) enum Session {
    Disabled,
    Restricted,
    Preparing {
        writer: Digest,
        anchor: Digest,
        start: u64,
        end: u64,
    },
    Pending {
        id: Digest,
        sequence: u64,
        anchor: Digest,
        previous: Option<PaperRange>,
        // Nonzero only after this process received the exact durable ACK.
        pin_attempts: u8,
    },
    Confirmed(PaperRange),
    NativeConfirmed(u64),
    EndingMaintenance(native::restart::Pending),
}

// Begin early enough to absorb multiple ordinary batches. A busy outbox is
// retried on further ACKs or the next status interval, never by a placement.
const RENEW_AT: u64 = 65_536;

fn marker(writer: Digest, start: u64, end: u64) -> Json {
    Json::object()
        .set("schema", Json::str("myrmeon-paper-client-session/1"))
        .set("session_id", Json::str(writer.hex()))
        .set("start", Json::int(start as i64))
        .set("end_exclusive", Json::int(end as i64))
}

fn confirmed_marker(pin: PaperRange) -> Json {
    let legacy = marker(pin.session, pin.start, pin.end);
    match pin.receipt {
        None => legacy,
        Some((sequence, id)) => legacy
            .set("schema", Json::str("myrmeon-paper-client-session/2"))
            .set("sequence", Json::int(sequence as i64))
            .set("event_id", Json::str(id.hex()))
            .set("format", Json::str("DECIMAL")),
    }
}

// Preserve the original decimal encoding and the entire namespace. A short
// suffix gets a shorter last range. Never wrap or fall back to another ID.
fn limit(namespace: &str, start: u64) -> Option<u64> {
    let digits = CLIENT_ORDER_ID_MAX_LEN.checked_sub(namespace.len() + 1)?;
    let ceiling = 10_u64
        .checked_pow(digits as u32)
        .unwrap_or(u64::MAX)
        .min(i64::MAX as u64);
    let end = start.checked_add(1_000_000)?.min(ceiling);
    (!namespace.is_empty() && start > 0 && start < end).then_some(end)
}

#[derive(Clone, Copy)]
pub(super) struct Prefix {
    epoch: u64,
    durable: u64,
    digest: Digest,
    pub(super) range: Option<PaperRange>,
}

impl Prefix {
    // No ordinal may be issued until a durable ACK replaces this no-use
    // record. A failed start can carry only an unchanged, exact old cut.
    fn fenced(self, writer: Digest) -> Json {
        Json::object()
            .set("schema", Json::str("myrmeon-paper-client-fence/1"))
            .set("writer", Json::str(writer.hex()))
            .set("prior_epoch", Json::int(self.epoch as i64))
            .set("prior_prefix", Json::int(self.durable as i64))
            .set("prior_digest", Json::str(self.digest.hex()))
            .set(
                "range",
                self.range.map_or(Json::Null, confirmed_marker),
            )
    }
}

fn read_pin(opening: Digest, epoch: u64, pin: &Json) -> Option<PaperRange> {
    let session = Digest::parse_hex(pin.str_field("session_id").ok()?).ok()?;
    let start = pin.uint_field("start").ok()?;
    let end = pin.uint_field("end_exclusive").ok()?;
    let receipt = match pin.str_field("schema").ok()? {
        "myrmeon-paper-client-session/1" => None,
        "myrmeon-paper-client-session/2" => {
            let sequence = pin.uint_field("sequence").ok()?;
            let id = Digest::parse_hex(pin.str_field("event_id").ok()?).ok()?;
            if sequence < 2 || id == Digest::ZERO {
                return None;
            }
            Some((sequence, id))
        }
        _ => return None,
    };
    let range = PaperRange { opening, epoch, session, start, end, receipt };
    (session != Digest::ZERO && start > 0 && start < end && *pin == confirmed_marker(range))
        .then_some(range)
}

fn checked_cut(
    opening: Digest,
    previous_epoch: u64,
    owner: Digest,
    saved: Option<&Json>,
    mut cut: Prefix,
) -> Option<Prefix> {
    if owner == Digest::ZERO || cut.epoch == 0 || cut.durable == 0 || cut.digest == Digest::ZERO {
        return None;
    }
    if previous_epoch == cut.epoch {
        if let Some(pin) = saved {
            let range = read_pin(opening, cut.epoch, pin)?;
            if range.session != owner {
                return None;
            }
            cut.range = Some(range);
        }
    } else {
        let record = saved?;
        if let Some(pin) = record.get("range").filter(|v| **v != Json::Null) {
            cut.range = Some(read_pin(opening, cut.epoch, pin)?);
        }
        if previous_epoch <= cut.epoch || *record != cut.fenced(owner) {
            return None;
        }
    }
    if cut.range.and_then(|r| r.receipt).is_some_and(|(seq, _)| seq > cut.durable) {
        return None;
    }
    Some(cut)
}

pub(super) fn previous(
    config: &ServiceConfig,
    head: &Json,
    claimed: bool,
    previous_epoch: u64,
    prior_writer: Option<Digest>,
) -> Option<Prefix> {
    if !applies(config) || !claimed {
        return None;
    }
    let cut = Prefix {
        epoch: head.uint_field("last_epoch").ok()?,
        durable: head.uint_field("durable_prefix").ok()?,
        digest: Digest::parse_hex(head.str_field("durable_digest").ok()?).ok()?,
        range: None,
    };
    if previous_epoch == 0 {
        return (prior_writer.is_none()
            && cut.epoch == 0
            && cut.durable == 0
            && cut.digest == Digest::ZERO
            && !config.stop_file.try_exists().ok()?)
        .then_some(cut);
    }
    let old = jsonutil::load(&config.status_file.with_extension("epoch")).ok()?;
    if old.uint_field::<u64>("epoch").ok()? != previous_epoch
        || old.str_field("origin").ok()? != config.account_origin.hex()
    {
        return None;
    }
    checked_cut(
        config.account_origin,
        previous_epoch,
        prior_writer?,
        old.get(FIELD),
        cut,
    )
}

// The simulator creates its paired logs and writes BASELINE before listening.
// At bind time the Service has already completed the adapter handshake.
// A zero-byte trade tape alone cannot rule out a zero-fill cancellation.
fn fresh_baseline(
    header: Option<&Json>,
    account: &str,
    venue: &str,
    instrument: &str,
    trades: usize,
    terminals: usize,
) -> bool {
    trades == 0
        && terminals == 0
        && header.is_some_and(|h| {
            h.str_field("kind") == Ok("BASELINE")
                && h.str_field("model") == Ok(myrmeon_core::simulation::LIQUIDITY_MODEL)
                && h.str_field("account") == Ok(account)
                && h.str_field("venue") == Ok(venue)
                && h.str_field("instrument") == Ok(instrument)
                && h.str_field("product") == Ok(Product::Spot.as_str())
                && h.int_field("trade_prefix") == Ok(0)
                && h.str_field("trade_digest") == Ok(Digest::ZERO.hex().as_str())
        })
}

fn verify_fresh_history(config: &ServiceConfig) -> super::Result<()> {
    let tape = config
        .recovery
        .as_ref()
        .and_then(|r| r.get("venue_tape"))
        .and_then(Json::as_str)
        .ok_or(super::EconError::Unsupported(
            "PAPER client range requires simulator history",
        ))?;
    let (trades, terminals, header) = crate::venue::read_venue_history(std::path::Path::new(tape))?;
    if !fresh_baseline(
        header.as_ref(),
        &config.account,
        &config.venue_name,
        &config.instrument,
        trades.len(),
        terminals.len(),
    ) {
        return Err(super::EconError::Conflict {
            what: "fresh PAPER client range requires an empty matching simulator history",
        });
    }
    Ok(())
}

pub(super) fn bind(
    config: &ServiceConfig,
    core: &mut EconomicCore,
    restore: &RestoreState,
    prior: Option<Prefix>,
    owner: Option<&Json>,
    epoch_record: Json,
) -> super::Result<(Session, Json)> {
    if !applies(config) {
        return Ok((Session::Disabled, epoch_record));
    }
    if restore.epoch == 1 {
        // Reject before publishing either the epoch or the next lease owner.
        verify_fresh_history(config)?;
    }
    core.fence_paper_client_ids()?;
    if core.client_range_head().is_some() && prior.and_then(|cut| cut.range).is_none() {
        // A replayed reservation cannot be migrated as a legacy unnumbered
        // account, even if the rest of the local epoch still parses.
        return Err(super::EconError::Conflict { what: "PAPER client range pin missing" });
    }
    let (Some(cut), Some(owner)) = (prior, owner) else {
        return Ok((Session::Restricted, epoch_record.set(FIELD, Json::Null)));
    };
    let writer = Digest::of_json(owner);
    let fence = cut.fenced(writer);
    let plan = || -> Option<Session> {
        if !restore.reconciled_in_memory
            || restore.personal_liability_only
            || core.stream_epoch() != restore.epoch
            || cut.durable != restore.durable_prefix
        {
            return None;
        }
        let start = if restore.epoch == 1 {
            if cut.epoch != 0
                || core.client_range_head().is_some()
                || core.next_client_ordinal() != core.config().next_client_ordinal
            {
                return None;
            }
            core.next_client_ordinal()
        } else {
            if restore.previous_writer.as_deref()?.trim().is_empty()
                || restore.durable_digest.as_deref()? != cut.digest.hex()
            {
                return None;
            }
            match (cut.range, core.client_range_head()) {
                (Some(pin), Some(event))
                    if pin.matches(event)
                        && pin.receipt.is_some() == core.client_range_is_extension()
                        && event.sequence <= cut.durable
                        && core.reserved_client_upper_bound() == Some(pin.end) =>
                {
                    pin.end
                }
                (None, None) => core.closed_paper_client_bound(cut.epoch, cut.durable)?,
                _ => return None,
            }
        };
        let end = limit(&config.client_namespace, start)?;
        let anchor = Digest::of_json(&fence);
        Some(Session::Preparing {
            writer,
            anchor,
            start,
            end,
        })
    };
    let session = plan().unwrap_or(Session::Restricted);
    Ok((session, epoch_record.set(FIELD, fence)))
}

// Only the ACK handler supplies a released event. Persist the successor
// before raising the in-memory ceiling, once for the entire interval.
fn seal(
    runtime: &Runtime,
    anchor: Digest,
    previous: Option<PaperRange>,
    event: &DomainEvent,
    retry: bool,
) -> super::Result<Option<PaperRange>> {
    let conflict = || super::EconError::Conflict { what: "PAPER client writer changed" };
    let core = runtime.core();
    let extension = previous.is_some();
    if core.client_range_head() != Some(event)
        || !core.client_range_pending()
        || core.client_range_is_extension() != extension
        || event.stream_epoch != runtime.restore.epoch
        || event.sequence > runtime.journal.durable_prefix()
        || event.payload.str_field("recovery_anchor")? != anchor.hex()
    {
        return Err(conflict());
    }
    let marker = EconomicCore::paper_client_marker(event, extension)?;
    let pin = read_pin(runtime.config.account_origin, event.stream_epoch, &marker)
        .filter(|pin| pin.matches(event))
        .ok_or_else(conflict)?;
    let path = runtime.config.status_file.with_extension("epoch");
    let old = match std::fs::read_to_string(&path) {
        Ok(bytes) => Json::parse(&bytes)?,
        Err(err) if matches!(err.kind(), std::io::ErrorKind::PermissionDenied
            | std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock) => return Ok(None),
        Err(_) => return Err(conflict()),
    };
    let epoch = runtime.config.epoch_record(runtime.restore.epoch)
        .set(OWNER, identity(&runtime.config)?.pin());
    let saved = old.get(FIELD).ok_or_else(conflict)?;
    let matches = match previous {
        None => saved.str_field("writer") == Ok(pin.session.hex().as_str()),
        Some(prior) => prior.session == pin.session && prior.epoch == pin.epoch
            && prior.opening == pin.opening && prior.end == pin.start
            && *saved == confirmed_marker(prior),
    };
    // A failed readback can leave the exact new file in place. Re-publish
    // and verify those same bytes. An unrelated or absent pin stays fenced.
    let target = epoch.clone().set(FIELD, marker);
    if !(retry && old == target)
        && (!matches || Digest::of_json(saved) != anchor || old != epoch.set(FIELD, saved.clone()))
    {
        return Err(conflict());
    }
    if jsonutil::save_durable(&path, &target).is_err() {
        return Ok(None);
    }
    Ok(Some(pin))
}

pub(super) fn denial(runtime: &Runtime, placements: usize) -> Option<&'static str> {
    if placements == 0 {
        return None;
    }
    match runtime.client_session {
        Session::Disabled => None,
        Session::EndingMaintenance(_) => Some("NATIVE_CLIENT_ID_RANGE_UNCONFIRMED"),
        Session::NativeConfirmed(end) => (end.saturating_sub(runtime.core().next_client_ordinal()) < placements as u64)
            .then_some("NATIVE_CLIENT_ID_RANGE_EXHAUSTED"),
        Session::Restricted if native::enabled(&runtime.config) => Some("NATIVE_CLIENT_ID_BOUND_UNVERIFIED"),
        Session::Pending { .. } if native::enabled(&runtime.config) && runtime.core().client_range_is_extension()
            && !runtime.core().client_range_is_rotation() => {
            let end = runtime.core().reserved_client_upper_bound().unwrap_or(0);
            (end.saturating_sub(runtime.core().next_client_ordinal()) < placements as u64)
                .then_some("NATIVE_CLIENT_ID_RANGE_EXHAUSTED")
        }
        Session::Preparing { .. } | Session::Pending { .. } if native::enabled(&runtime.config) =>
            Some("NATIVE_CLIENT_ID_RANGE_UNCONFIRMED"),
        Session::Restricted => Some("PAPER_CLIENT_ID_BOUND_UNVERIFIED"),
        Session::Preparing { .. } | Session::Pending { previous: None, .. } => {
            Some("PAPER_CLIENT_ID_RANGE_UNCONFIRMED")
        }
        Session::Confirmed(_) | Session::Pending { previous: Some(_), .. } => {
            (runtime.core().paper_client_ids_remaining().unwrap_or(0) < placements as u64)
                .then_some("PAPER_CLIENT_ID_RANGE_EXHAUSTED")
        }
    }
}

// An existing key consumes no new ordinal. Route the proposal through the
// original identity, payload and duplicate checks without reserving it twice.
pub(super) fn proposal_denial(
    runtime: &Runtime,
    proposal: &super::DecisionProposal,
    placements: usize,
) -> Option<&'static str> {
    let reason = denial(runtime, placements)?;
    if matches!(reason, "PAPER_CLIENT_ID_RANGE_EXHAUSTED" | "NATIVE_CLIENT_ID_RANGE_EXHAUSTED")
        && runtime.core().decision(&proposal.decision_key.as_string()).is_some()
    {
        return None;
    }
    Some(reason)
}

pub(super) fn pin_pending(runtime: &Runtime) -> bool {
    matches!(runtime.client_session, Session::Pending { pin_attempts: 1.., .. })
}

pub(super) fn status(runtime: &Runtime) -> Json {
    let core = runtime.core();
    let native_renewal = native::enabled(&runtime.config) && core.client_range_is_extension()
        && !core.client_range_is_rotation()
        && matches!(runtime.client_session, Session::Pending { .. });
    let state = match runtime.client_session {
        Session::Disabled => return Json::Null,
        Session::EndingMaintenance(_) => "AWAITING_MAINTENANCE_END",
        Session::NativeConfirmed(end) if core.next_client_ordinal() >= end => "EXHAUSTED",
        Session::Restricted => "BOUND_UNVERIFIED",
        Session::Preparing { .. } => "AWAITING_PREFIX",
        Session::Pending { pin_attempts: 1.., .. } => "AWAITING_EPOCH_PIN",
        Session::Pending { .. } if native_renewal => {
            if core.reserved_client_upper_bound().is_some_and(|end| end > core.next_client_ordinal()) {
                "CONFIRMED"
            } else { "EXHAUSTED" }
        }
        Session::Pending { previous: None, .. } => "AWAITING_JOURNAL",
        _ if core.paper_client_ids_remaining() == Some(0) => "EXHAUSTED",
        _ => "CONFIRMED",
    };
    let status = if native::enabled(&runtime.config) {
        Json::object().set("format", native::wire_format(&runtime.config).map(Json::str).unwrap_or(Json::Null))
    } else { Json::object() };
    status.set("state", Json::str(state))
        .set("renewal_pending", Json::Bool(native_renewal || matches!(runtime.client_session,
            Session::Pending { previous: Some(_), .. })))
        .set("next_ordinal", Json::int(core.next_client_ordinal() as i64))
        .set(
            "reserved_end_exclusive",
            core.reserved_client_upper_bound()
                .map_or(Json::Null, |n| Json::int(n as i64)),
        )
}

fn restrict(runtime: &mut Runtime) {
    // Cover manual and internal Core issuers as well as strategy admission.
    if native::enabled(&runtime.config) {
        let _ = runtime.core_mut().fence_native_client_ids();
    } else {
        let _ = runtime.core_mut().fence_paper_client_ids();
    }
    runtime.client_session = Session::Restricted;
}

/// The outbox retains the exact event across disconnects. A pending ACK
/// must still be consumed during STOP so the final boundary can name it.
pub(super) fn advance(runtime: &mut Runtime, released: &[DomainEvent]) {
    let (writer, start, end, anchor, previous) = match runtime.client_session {
        Session::Pending { id, sequence, anchor, previous, pin_attempts } => {
            let retry = pin_attempts != 0;
            let event = if retry {
                // Retry only the metadata write on the idle/status callback.
                // No reservation, Journal append or gateway work is replayed.
                if !released.is_empty() { return; }
                runtime.core().client_range_head()
                    .filter(|r| r.sequence == sequence && r.event_id == id)
            } else {
                let Some(row) = released.iter().find(|r| r.sequence == sequence && r.event_id == id)
                else { return };
                Some(row)
            };
            let Some(row) = event.cloned() else { return restrict(runtime) };
            if runtime.journal_integrity_fault.is_some() || runtime.journal_invalid_batch {
                return restrict(runtime);
            }
            if native::enabled(&runtime.config) {
                match native::seal(runtime, anchor, &row) {
                    Ok(end) => runtime.client_session = Session::NativeConfirmed(end),
                    // An account observer can hold the catalogue lock during
                    // the exact ACK. Retry only this idempotent pin operation,
                    // without reserving more IDs or replaying an order.
                    Err(super::EconError::InvalidInput(code))
                        if code == "CREDENTIAL_CATALOGUE_BUSY" && pin_attempts < 2 =>
                    {
                        runtime.client_session = Session::Pending {
                            id, sequence, anchor, previous, pin_attempts: pin_attempts + 1,
                        };
                    }
                    Err(_) => restrict(runtime),
                }
                return;
            }
            match seal(runtime, anchor, previous, &row, retry) {
                Ok(Some(pin)) => {
                    let confirmed = if previous.is_some() {
                        runtime.core_mut().confirm_paper_client_extension(&row)
                    } else {
                        runtime.core_mut().confirm_paper_client_ids(&row)
                    };
                    if confirmed.is_ok() {
                        runtime.client_session = Session::Confirmed(pin);
                    } else {
                        restrict(runtime);
                    }
                }
                Ok(None) if pin_attempts < 2 => {
                    runtime.client_session = Session::Pending {
                        id, sequence, anchor, previous, pin_attempts: pin_attempts + 1,
                    };
                }
                _ => restrict(runtime),
            }
            return;
        }
        Session::Preparing { writer, start, end, anchor } => (writer, start, end, anchor, None),
        Session::Confirmed(pin) => {
            if runtime.stopped || runtime.core().is_stopped()
                || !runtime.core().paper_client_ids_remaining().is_some_and(|n| n <= RENEW_AT)
                || super::journal_admission_blocked(runtime)
            {
                return;
            }
            let Some(end) = limit(&runtime.config.client_namespace, pin.end) else { return };
            (pin.session, pin.end, end, Digest::of_json(&confirmed_marker(pin)), Some(pin))
        }
        Session::EndingMaintenance(pending) => {
            if !native::restart::finish(runtime, pending, released) { return; }
            // A fresh generation must retire the former allocation table.
            return advance(runtime, &[]);
        }
        Session::NativeConfirmed(start) => {
            if runtime.stopped && !super::capital::restart::any(runtime) || runtime.core().is_stopped()
                || super::journal_admission_blocked(runtime)
                || runtime.journal.durable_prefix() != runtime.core().seq()
                || runtime.core().native_client_allocation_restricted()
            {
                return;
            }
            // A range extension mutates the economic cut. Do not retire a
            // just-released scoped order's proof during its normal first write.
            if runtime.core().recovery_obligations().any(|o|
                o.state == myrmeon_core::oms::OrderState::Installed
                    && super::capital::restart::released(runtime, &o.strategy)) {return;}
            let rotate = native::changed(runtime);
            if !rotate && start.saturating_sub(runtime.core().next_client_ordinal()) > native::threshold(&runtime.config) {
                return;
            }
            let size = if rotate { native::threshold(&runtime.config) + 1 } else { 1_000_000 };
            let Some(end) = native::limit(&runtime.config, start, size) else {
                if rotate { restrict(runtime); }
                return;
            };
            let Some(head) = runtime.core().client_range_head() else { return restrict(runtime) };
            let Ok(writer) = head.payload.str_field("session_id").and_then(Digest::parse_hex)
                else { return restrict(runtime) };
            (writer, start, end, head.event_id, None)
        }
        Session::Disabled | Session::Restricted => return,
    };
    if !runtime.economic_restore_complete
        || !runtime.restore.reconciled_in_memory
        || runtime.shutdown.active()
        || runtime.journal_integrity_fault.is_some()
        || runtime.journal_invalid_batch
        || runtime.journal.durable_prefix() != runtime.core().seq()
        || runtime.journal.durable_digest() != runtime.core().last_event_id().unwrap_or_default()
        || runtime.core().pending_event_count() != 0
        || runtime.core().pending_installations() != 0
    {
        return;
    }
    let request = ClientRangeRequest {
        opening_digest: runtime.config.account_origin,
        recovery_anchor: anchor,
        session_id: writer,
        writer_epoch: runtime.restore.epoch,
        stream_id: myrmeon_core::multidomain::journal_stream_id(&runtime.risk_domain),
        predecessor: runtime.core().client_range_head().map_or(Digest::ZERO, |e| e.event_id),
        durable_prefix: runtime.journal.durable_prefix(),
        durable_digest: runtime.journal.durable_digest(),
        verified_upper_bound: Some(start),
        start,
        end_exclusive: end,
        format: ClientIdFormat::Decimal,
        slots: vec![],
    };
    let mono = runtime.authority.now();
    let logical = runtime.visible_time(&mono, None);
    let staged = if native::enabled(&runtime.config) {
        native::reserve(runtime, request)
    } else if previous.is_some() {
        runtime.core_mut().extend_paper_client_ids(request, &logical, &mono)
    } else {
        runtime.core_mut().reserve_paper_client_ids(request, &logical, &mono)
    };
    match staged {
        Ok(event) => {
            runtime.client_session = Session::Pending {
                id: event.event_id,
                sequence: event.sequence,
                anchor,
                previous,
                pin_attempts: 0,
            };
            flush_core_events(runtime);
        }
        Err(_) => restrict(runtime),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn b1_paper_first_writer_requires_matching_empty_simulator_history() {
        let header = Json::object()
            .set("kind", Json::str("BASELINE"))
            .set(
                "model",
                Json::str(myrmeon_core::simulation::LIQUIDITY_MODEL),
            )
            .set("account", Json::str("paper"))
            .set("venue", Json::str("sim"))
            .set("instrument", Json::str("BTCUSDT"))
            .set("product", Json::str("SPOT"))
            .set("trade_prefix", Json::int(0))
            .set("trade_digest", Json::str(Digest::ZERO.hex()));
        let check = |h: Option<&Json>, trades, terminals| {
            fresh_baseline(h, "paper", "sim", "BTCUSDT", trades, terminals)
        };
        assert!(check(Some(&header), 0, 0));
        assert!(!check(None, 0, 0));
        assert!(!check(Some(&header), 0, 1));
        assert!(!check(Some(&header), 1, 0));
        for field in [
            "account",
            "venue",
            "instrument",
            "product",
            "kind",
            "model",
            "trade_digest",
        ] {
            assert!(!check(
                Some(&header.clone().set(field, Json::str("other"))),
                0,
                0
            ));
        }
        assert!(!check(
            Some(&header.set("trade_prefix", Json::int(1))),
            0,
            0
        ));
    }

    #[test]
    fn b1_paper_extension_pin_survives_only_an_exact_fenced_restart() {
        let opening = Digest::of(b"opening");
        let owner = Digest::of(b"writer");
        let replacement = Digest::of(b"replacement");
        let range = PaperRange {
            opening, session: owner, epoch: 3, start: 101, end: 201,
            receipt: Some((7, Digest::of(b"extension"))),
        };
        let saved = confirmed_marker(range);
        let head = Prefix { epoch: 3, durable: 9, digest: Digest::of(b"close"), range: None };
        let cut = checked_cut(opening, 3, owner, Some(&saved), head).unwrap();
        let fence = cut.fenced(replacement);
        let retry = checked_cut(opening, 4, replacement, Some(&fence), head).unwrap();
        assert_eq!(confirmed_marker(retry.range.unwrap()), saved);
        for invalid in [
            saved.clone().set("sequence", Json::int(10)),
            saved.clone().set("event_id", Json::str(Digest::ZERO.hex())),
            saved.clone().set("format", Json::str("TAGGED_V1")),
            saved.set("schema", Json::str("myrmeon-paper-client-session/1")),
        ] {
            assert!(checked_cut(opening, 3, owner, Some(&invalid), head).is_none());
        }
    }

    #[test]
    fn b1_paper_writer_skips_only_exact_no_use_generations() {
        let opening = Digest::of(b"opening");
        let owner = Digest::of(b"writer-one");
        let next = Digest::of(b"writer-two");
        let pin = marker(owner, 1, 101);
        let head = Prefix {
            epoch: 1,
            durable: 8,
            digest: Digest::of(b"close"),
            range: None,
        };
        let original = checked_cut(opening, 1, owner, Some(&pin), head).unwrap();
        assert_eq!(original.range.unwrap().end, 101);
        assert!(checked_cut(opening, 1, next, Some(&pin), head).is_none());
        assert!(checked_cut(opening, 2, next, Some(&pin), head).is_none());
        let interrupted = original.fenced(next);
        let held = checked_cut(opening, 2, next, Some(&interrupted), head).unwrap();
        let retry = Digest::of(b"writer-three");
        let restarted = checked_cut(opening, 3, retry, Some(&held.fenced(retry)), head).unwrap();
        assert_eq!(restarted.range.unwrap().session, owner);
        for bad in [
            Prefix { durable: 7, ..head },
            Prefix {
                digest: Digest::of(b"other"),
                ..head
            },
        ] {
            assert!(checked_cut(opening, 2, next, Some(&interrupted), bad).is_none());
        }
        assert!(checked_cut(opening, 2, next, None, head).is_none());
        assert!(checked_cut(opening, 1, owner, Some(&Json::Null), head).is_none());
        assert_eq!(limit(&"a".repeat(CLIENT_ORDER_ID_MAX_LEN - 2), 1), Some(10));
        assert_eq!(limit(&"a".repeat(CLIENT_ORDER_ID_MAX_LEN - 2), 10), None);
    }
}
