//! Extra restrictions for the disposable shared owner. A successful observer
//! comparison has no authority to replace a pause, settlement or either review.
use super::*;
use crate::recovery::paper_settlement::partial as settlement;
use crate::worker::managed_observer;
use std::sync::atomic::AtomicBool;

static SNAPSHOT: AtomicBool = AtomicBool::new(false);
static REQUIRE: AtomicBool = AtomicBool::new(false);
static FILLS: AtomicBool = AtomicBool::new(false);
static PARTIAL: AtomicBool = AtomicBool::new(false);
static FEE: AtomicBool = AtomicBool::new(false);
static INTERLEAVED: AtomicBool = AtomicBool::new(false);
static FIRST_FEE: AtomicBool = AtomicBool::new(false);

// Freeze the profile before starting either owner. Re-reading a marker may
// veto a later handoff or admission, never switch the accounting contract.
pub(super) fn first_fee_profile() -> Result<bool> {
    let selected = FIRST_FEE.load(Ordering::SeqCst);
    if selected != settlement::first_marker()
        || (selected && (!interleaved_selected() || !settlement::first_fee()))
    {
        return Err(mismatch());
    }
    Ok(selected)
}

pub(super) fn interleaved_selected() -> bool {
    INTERLEAVED.load(Ordering::SeqCst)
}

pub(super) fn fee_selected() -> bool {
    FEE.load(Ordering::SeqCst)
}

pub(super) fn partial_selected() -> bool {
    PARTIAL.load(Ordering::SeqCst)
}

// The sibling settlement layout is independent of event subscription.
// Both owner processes must select the same disjoint test profile.
fn snapshot_lane() -> bool {
    let marker = Path::new("fixture-builtin-snapshot");
    if !marker.try_exists().unwrap() {
        return false;
    }
    assert!(marker.is_file() && marker.metadata().unwrap().len() == 0);
    for name in ["fixture-observe", "fixture-fill-policy"] {
        assert!(!Path::new(name).try_exists().unwrap());
    }
    assert!(Path::new("fixture-repeat-reports").is_file());
    assert!(Path::new("fixture-overlap").is_file());
    assert!(crate::recovery::paper_settlement::partial::interleaved());
    true
}

pub(super) fn snapshot_selected() -> bool {
    SNAPSHOT.load(Ordering::SeqCst)
}

pub(super) fn start_collection() {
    SNAPSHOT.store(snapshot_lane(), Ordering::SeqCst);
    FILLS.store(
        Path::new("fixture-observe").is_file() && Path::new("fixture-fill-policy").is_file(),
        Ordering::SeqCst,
    );
    PARTIAL.store(
        (fills_selected() || snapshot_selected()) && Path::new("fixture-partial").is_file(),
        Ordering::SeqCst,
    );
    FEE.store(
        partial_selected() && Path::new("fixture-fee-confirmation").is_file(),
        Ordering::SeqCst,
    );
    INTERLEAVED.store(
        fee_selected() && settlement::interleaved(),
        Ordering::SeqCst,
    );
    FIRST_FEE.store(settlement::first_marker(), Ordering::SeqCst);
    first_fee_profile().unwrap();
}

pub(in crate::service::lifecycle) fn fills_selected() -> bool {
    FILLS.load(Ordering::SeqCst)
}

fn enroll(base: Json) -> Json {
    let base = if interleaved_selected() {
        base.set(
            "coverage_policy",
            Json::str(managed_observer::SIBLING_COVERAGE),
        )
    } else {
        base
    };
    if fills_selected() {
        base.set(
            "callback",
            crate::worker::paused_fills::policy_for(partial_selected()),
        )
    } else {
        base
    }
}

fn profile_pin(pin: &str, marked: bool, valid: bool) -> Result<&str> {
    let first = pin.strip_suffix("-first-fee");
    if first.is_some() != marked
        || marked != valid
        || first.is_some_and(|prefix| !prefix.ends_with("-sibling"))
    {
        return Err(mismatch());
    }
    Ok(first.unwrap_or(pin))
}

#[test]
fn shared_paper_first_fee_profile_requires_own_pin_and_valid_marker() {
    for mode in ["snapshot", "fills"] {
        let old = format!("digest-{mode}-partial-fee-sibling");
        let new = format!("{old}-first-fee");
        assert_eq!(profile_pin(&old, false, false).unwrap(), old);
        assert_eq!(profile_pin(&new, true, true).unwrap(), old);
        assert!(profile_pin(&old, true, true).is_err());
        assert!(profile_pin(&new, false, false).is_err());
        assert!(profile_pin(&new, true, false).is_err());
        assert!(profile_pin(&format!("{new}-first-fee"), true, true).is_err());
    }
    assert!(profile_pin("digest-fills-partial-fee-first-fee", true, true).is_err());
}

pub(super) fn select(pin: &str) -> &str {
    let first = settlement::first_marker();
    let pin = profile_pin(pin, first, settlement::first_fee()).unwrap();
    FIRST_FEE.store(first, Ordering::SeqCst);
    let snapshot = pin.strip_suffix("-snapshot-partial-fee-sibling");
    assert_eq!(snapshot.is_some(), snapshot_lane());
    if let Some(digest) = snapshot {
        SNAPSHOT.store(true, Ordering::SeqCst);
        PARTIAL.store(true, Ordering::SeqCst);
        FEE.store(true, Ordering::SeqCst);
        INTERLEAVED.store(true, Ordering::SeqCst);
        return digest;
    }
    let pin = if let Some(prefix) = pin.strip_suffix("-sibling") {
        assert!(prefix.ends_with("-fills-partial-fee"));
        assert!(crate::recovery::paper_settlement::partial::interleaved());
        INTERLEAVED.store(true, Ordering::SeqCst);
        prefix
    } else {
        pin
    };
    if let Some(digest) = pin.strip_suffix("-fills-partial-fee") {
        FEE.store(true, Ordering::SeqCst);
        PARTIAL.store(true, Ordering::SeqCst);
        REQUIRE.store(true, Ordering::SeqCst);
        FILLS.store(true, Ordering::SeqCst);
        return digest;
    }
    let (fill_pin, partial) = match pin.strip_suffix("-fills-partial") {
        Some(pin) => (Some(pin), true),
        None => (pin.strip_suffix("-fills"), false),
    };
    if let Some(pin) = fill_pin {
        PARTIAL.store(partial, Ordering::SeqCst);
        REQUIRE.store(true, Ordering::SeqCst);
        FILLS.store(true, Ordering::SeqCst);
        pin
    } else if let Some(pin) = pin.strip_suffix("-observe") {
        REQUIRE.store(true, Ordering::SeqCst);
        pin
    } else {
        pin
    }
}

fn registration(pause: &Json) -> Result<Json> {
    Ok(enroll(managed_observer::contract(
        object(pause, "book")?.str_field("stream_id")?,
        pause.str_field("strategy_id")?,
        pause.str_field("manifest_digest")?,
        pause.str_field("program_digest")?,
        pause.uint_field("owner_session")?,
        pause.uint_field("service_epoch")?,
    )))
}

pub(super) fn check_original(rt: &Runtime, id: &StrategyId, pause: &Json) -> Result<()> {
    if !Path::new("fixture-observe").is_file() {
        return Ok(());
    }
    let root = rt
        .lifecycle
        .as_ref()
        .and_then(|m| m.worker_state_root(id.as_str()))
        .ok_or_else(mismatch)?;
    let proof = load_final_stop_proof(&root)?.ok_or_else(mismatch)?;
    let bytes = std::fs::read(root.join(crate::worker_checkpoint::MANAGED_PRIVATE_STATE_FILE))
        .map_err(|_| mismatch())?;
    if proof.get("seal") != pause.get("proof_digest")
        || Digest::of(&bytes).hex() != proof.str_field("checkpoint_file_digest")?
    {
        return Err(mismatch());
    }
    let header = crate::worker_checkpoint::decode(bytes, id.as_str())?
        .0
        .ok_or_else(mismatch)?;
    if header.get("paused_observer") != Some(&registration(pause)?) {
        return Err(mismatch());
    }
    Ok(())
}

fn projection(rt: &Runtime, id: &StrategyId) -> Result<(Json, Json)> {
    let Some(Role::Resume(pin)) = ROLE.get() else {
        return Err(mismatch());
    };
    let row = rt
        .lifecycle
        .as_ref()
        .and_then(|m| m.row(id.as_str()))
        .ok_or_else(mismatch)?;
    let pause = object(row, "pause")?;
    let contract = registration(pause)?;
    // Use the exact value compared against the SQL replay. Do not load a
    // second file between validation and filtering for the Worker.
    let history = validate(rt, pause, *pin)?;
    let mut projected = Vec::new();
    let mut excluded = Vec::new();
    for (index, row) in jsonutil::array(&history, "events")?.iter().enumerate() {
        let e = envelope(row)?;
        if interleaved_selected() && matches!(index, 1 | 2) {
            // validate() already checked the stopped owner's exact order,
            // fill and terminal against both the ledger and the pinned SQL tail.
            if e.strategy_instance.as_ref().is_none_or(|owner| owner == id) {
                return Err(mismatch());
            }
            excluded.push(
                Json::object()
                    .set("sequence", Json::int(e.sequence as i64))
                    .set("event_id", Json::str(e.event_id.hex()))
                    .set("kind", object(row, "type")?.clone()),
            );
            continue;
        }
        if e.strategy_instance.as_ref() != Some(id) {
            return Err(mismatch());
        }
        let event = crate::python_worker::observation(&e).ok_or_else(mismatch)?;
        projected.push(
            Json::object()
                .set("event_id", Json::str(e.event_id.hex()))
                .set("event", event),
        );
    }
    let batch = Json::object()
        .set("contract", contract.clone())
        .set("pause_seal", object(pause, "seal")?.clone())
        .set("closure_digest", Json::str(pin.hex()))
        .set("after", object(&history, "after")?.clone())
        .set("through", object(&history, "through")?.clone())
        .set("rows", Json::array(projected));
    let batch = if interleaved_selected() {
        batch.set("excluded", Json::array(excluded))
    } else {
        batch
    };
    Ok((contract, batch))
}

pub(in crate::service) fn welcome(rt: &Runtime, id: &StrategyId, welcome: Json) -> Result<Json> {
    if matches!(ROLE.get(), Some(Role::Collect))
        && Path::new("fixture-observe").is_file()
        && Path::new("fixture-arm").is_file()
    {
        let contract = managed_observer::contract(
            rt.journal.stream_id(),
            id.as_str(),
            welcome.str_field("manifest_digest")?,
            welcome.str_field("program_digest")?,
            welcome.uint_field("session")?,
            rt.restore.epoch,
        );
        return Ok(welcome.set("paused_observer", enroll(contract)));
    }
    if !REQUIRE.load(Ordering::SeqCst) {
        return Ok(welcome);
    }
    if !welcome.bool_field("paused_paper_resume")? {
        return Err(mismatch());
    }
    let (contract, batch) = projection(rt, id)?;
    Ok(welcome.set("paused_observer", contract).set(
        "observer_batch_digest",
        Json::str(Digest::of_json(&batch).hex()),
    ))
}

pub(in crate::service::lifecycle) fn prepare(
    rt: &Runtime,
    id: &StrategyId,
    account: &Json,
    input: u64,
    accepted: u64,
) -> Result<Option<(Json, Json)>> {
    if !REQUIRE.load(Ordering::SeqCst) {
        return Ok(None);
    }
    let (prior, batch) = projection(rt, id)?;
    let expected = managed_observer::apply(
        &prior,
        &batch,
        Digest::of_json(&batch),
        account,
        input,
        accepted,
    )?;
    Ok(Some((batch, expected)))
}

pub(in crate::service::lifecycle) fn verified_digest(
    rt: &Runtime,
    id: &StrategyId,
    sid: u64,
    verified: Json,
) -> Result<Json> {
    if !REQUIRE.load(Ordering::SeqCst) {
        return Ok(verified);
    }
    let verified = match callback_state(rt, id)? {
        Some((_, memory)) => verified.set("callback_memory_digest", Json::str(memory.hex())),
        None => verified,
    };
    let owner = durable_supervisor_for_session(rt, sid).ok_or_else(mismatch)?;
    let owner = owner.lock().map_err(|_| mismatch())?;
    let state = owner.paused_observer.as_ref().ok_or_else(mismatch)?;
    Ok(verified.set("observer_digest", Json::str(Digest::of_json(state).hex())))
}

pub(super) fn verify_file(state: &Json, verified: &Json, report: Json) -> Result<Json> {
    if snapshot_selected()
        && (REQUIRE.load(Ordering::SeqCst)
            || fills_selected()
            || verified.get("observer_digest").is_some()
            || verified.get("callback_memory_digest").is_some())
    {
        return Err(mismatch());
    }
    if !REQUIRE.load(Ordering::SeqCst) {
        if state.get("paused_observer").is_some() {
            return Err(mismatch());
        }
        return Ok(report);
    }
    let observer = object(state, "paused_observer")?;
    if Digest::of_json(observer).hex() != verified.str_field("observer_digest")? {
        return Err(mismatch());
    }
    Ok(report.set("paused_observer", observer.clone()))
}

pub(in crate::service::lifecycle) fn source_observer(pause: &Json) -> Result<Option<Digest>> {
    if REQUIRE.load(Ordering::SeqCst) {
        Ok(Some(Digest::of_json(&registration(pause)?)))
    } else {
        Ok(None)
    }
}

// The candidate may publish fresh market inputs before its proposal reaches
// the owner. That changes market cursors, never the stopped observation.
pub(in crate::service::lifecycle) fn check_current(
    m: &Manager,
    name: &str,
    state: &Json,
    private: &crate::recovery::PersistedStrategyState,
) -> Result<()> {
    if !REQUIRE.load(Ordering::SeqCst) {
        return Ok(());
    }
    let row = m.row(name).ok_or_else(mismatch)?;
    let verified = object(row, "resume_verified")?;
    if fills_selected() {
        let snapshot = engine(private)?;
        if verified.str_field("callback_memory_digest")?
            != Digest::of_json(object(&snapshot, "callback_memory")?).hex()
        {
            return Err(mismatch());
        }
    }
    let observer = object(state, "paused_observer")?;
    if verified.str_field("observer_digest")? != Digest::of_json(observer).hex() {
        return Err(mismatch());
    }
    Ok(())
}

fn engine(private: &crate::recovery::PersistedStrategyState) -> Result<Json> {
    let crate::recovery::PersistedStrategyState::Present(saved) = private else {
        return Err(mismatch());
    };
    let text = std::str::from_utf8(&saved.raw_state).map_err(|_| mismatch())?;
    let value = Json::parse_persisted_worker_state(text)?;
    if value.canonical_bytes() != saved.raw_state || Digest::of_json(&value) != saved.state_digest {
        return Err(mismatch());
    }
    Ok(value)
}

// Derive the entire post-callback engine digest without invoking the plugin or
// trusting its reported count. Only the callback register can change here.
pub(in crate::service::lifecycle) fn callback_state(
    rt: &Runtime,
    id: &StrategyId,
) -> Result<Option<(Digest, Digest)>> {
    if !fills_selected() {
        return Ok(None);
    }
    let m = rt.lifecycle.as_ref().ok_or_else(mismatch)?;
    let row = m.row(id.as_str()).ok_or_else(mismatch)?;
    let pause = object(row, "pause")?;
    let old = row.str_field("validation_digest")?;
    if !trace_digest(old) {
        return Err(mismatch());
    }
    let root = m.path.with_extension("workers").join(old);
    let proof = load_final_stop_proof(&root)?.ok_or_else(mismatch)?;
    let (contract, batch) = projection(rt, id)?;
    if proof.get("seal") != pause.get("proof_digest") {
        return Err(mismatch());
    }
    let path = root.join(crate::worker_checkpoint::MANAGED_PRIVATE_STATE_FILE);
    let (header, saved) = crate::worker_checkpoint::read(&path, id.as_str());
    let header = header.ok_or_else(mismatch)?;
    if header.get("checkpoint_digest") != proof.get("checkpoint_payload_seal")
        || header.get("paused_observer") != Some(&contract)
        || header.get("manifest_digest") != pause.get("manifest_digest")
    {
        return Err(mismatch());
    }
    let snapshot = engine(&saved)?;
    let prior = rt
        .restore
        .diagnostics
        .as_ref()
        .and_then(|diag| diag.get("fixture_callback_prior"))
        .ok_or_else(mismatch)?;
    let before = Json::object()
        .set("schema", Json::str("external/1"))
        .set("state", Json::str(""))
        .set("program", object(pause, "program_digest")?.clone())
        .set("epoch", object(prior, "epoch")?.clone())
        .set("sequence", object(prior, "sequence")?.clone())
        .set("last_event", Json::str(Digest::of_json(prior).hex()));
    if object(&snapshot, "callback_memory")? != &before
        || prior.get("epoch") != pause.get("service_epoch")
        || prior.int_field("sequence")? > pause.int_field("durable_prefix")?
    {
        return Err(mismatch());
    }
    let events = jsonutil::array(&batch, "rows")?;
    let first = first_span();
    if events.len() != first + 2 {
        return Err(mismatch());
    }
    let (left, right) = events.split_at(first);
    let mut seen = std::collections::BTreeSet::new();
    let mut trace = Vec::new();
    for rows in [left, right] {
        let (terminal, fills) = rows.split_last().ok_or_else(mismatch)?;
        let terminal = object(terminal, "event")?;
        if terminal.str_field("kind")? != "ORDER_TERMINAL" {
            return Err(mismatch());
        }
        for row in fills {
            let fill = object(row, "event")?;
            let identity = fill.str_field("fill_ref")?;
            if fill.str_field("kind")? != "FILL_APPLIED"
                || fill.str_field("order_id")? != terminal.str_field("order_id")?
                || !seen.insert(identity)
            {
                return Err(mismatch());
            }
            trace.push(format!(
                "FILL_APPLIED:{}:{}:{identity}",
                fill.int_field("epoch")?,
                fill.int_field("sequence")?
            ));
        }
        trace.push(format!(
            "ORDER_TERMINAL:{}:{}",
            terminal.int_field("epoch")?,
            terminal.int_field("sequence")?
        ));
    }
    let last = object(events.last().ok_or_else(mismatch)?, "event")?;
    let after = before
        .set("state", Json::str(trace.join(",")))
        .set("epoch", object(last, "epoch")?.clone())
        .set("sequence", object(last, "sequence")?.clone())
        .set("last_event", Json::str(Digest::of_json(last).hex()));
    let memory_pin = Digest::of_json(&after);
    let next = snapshot.set("callback_memory", after);
    Ok(Some((Digest::of_json(&next), memory_pin)))
}
