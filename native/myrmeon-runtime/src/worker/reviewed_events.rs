//! Bounded, deterministic PAPER callback contracts. The Service derives
//! committed state without executing user programs or repeating orders.
use super::*;
use myrmeon_core::{fixed::Cash, strategy::custom::Spec};

const HOST: &str = "bad05fbcb9ee9a1b16ef6b69265269d1b9e56095b54918532259fad16081f79c";
const SDK: &str = "e03ba25483b0bcc4fa52d87ca75a210bc716e9bca4f62fded92b65461b79027b";

// The approved program binds the reviewed reducer and every runtime pin.
// Hold each Windows read handle through child creation. No hash cache.
pub(crate) fn pin_profile(spec: &Spec) -> Result<Vec<std::fs::File>> {
    let profile = spec.paper_replay.as_ref().ok_or_else(mismatch)?;
    let runtime = profile.get("runtime").ok_or_else(mismatch)?;
    let dir = PathBuf::from(std::env::var_os("MYRMEON_PAPER_CALLBACK_ROOT").ok_or_else(mismatch)?);
    if !dir.is_absolute() {
        return Err(mismatch());
    }
    let dir = dir.canonicalize().map_err(|_| mismatch())?;
    if dir.join("operator-profile.json").exists() {
        return Err(mismatch());
    }
    let mut files = Vec::new();
    let mut verify = |path: PathBuf, expected: &str| -> Result<()> {
        let (file, hash) = fill_history::pin(&path)?;
        if hash.hex() != expected {
            return Err(mismatch());
        }
        files.push(file);
        Ok(())
    };
    let ext = if spec.rust_process { "exe" } else { "py" };
    let source = spec.digest.hex();
    verify(dir.join(format!("strategies/{source}.{ext}")), &source)?;
    if !spec.rust_process {
        let settings = dir.join("python-profile.json");
        verify(settings.clone(), runtime.str_field("profile")?)?;
        let settings = crate::jsonutil::load(&settings)?;
        let python = PathBuf::from(settings.str_field("python")?);
        if !python.is_absolute() || runtime.str_field("host")? != HOST || runtime.str_field("sdk")? != SDK {
            return Err(mismatch());
        }
        verify(python.canonicalize().map_err(|_| mismatch())?, runtime.str_field("interpreter")?)?;
        let scripts = dir.join("program/tools/research");
        verify(scripts.join("myrmeon_callback_host.py"), HOST)?;
        verify(scripts.join("myrmeon_strategy.py"), SDK)?;
    }
    Ok(files)
}

const PYTHON: &str = "1a04c4675a4a043a657cb10f30a991a0f6114c0a23e4c67146c6c59f66ca32a8";

fn mismatch() -> EconError {
    EconError::Conflict {
        what: "PAPER_CALLBACK_RECOVERY_UNPROVEN",
    }
}

pub(crate) fn reviewed(program: &Program, manifest: &StrategyManifest) -> bool {
    manifest.mode_compat == ["BACKTEST", "PAPER"]
        && manifest.order_deadline_ns.is_some()
        && manifest.native_program_digest.is_none()
        && manifest
            .calculation_plan
            .as_ref()
            .is_some_and(|p| p.instances.is_empty())
        && program.verify(manifest).is_ok()
        && program.custom().is_some_and(|s| {
            if s.paper_replay.is_some() {
                return s.events && s.external() && pin_profile(s).is_ok();
            }
            s.external()
                && s.events
                && s.version == 1
                && s.name == "paused_fills"
                && s.inputs == BTreeMap::from([("bid".into(), Operand::BestBid)])
                && s.outputs == BTreeSet::from(["count".into()])
                && if s.rust_process {
                    fill_history::staged(s).is_ok()
                } else {
                    s.digest.hex() == PYTHON
                }
        })
}

pub(super) fn authorized(config: &WorkerConfig) -> bool {
    if config.mode != Mode::Paper
        || config.engine_mode != "component-plan"
        || !reviewed(&config.program, &config.manifest)
    {
        return false;
    }
    if config.program.custom().is_some_and(|s| s.rust_process || s.paper_replay.is_some()) {
        return true;
    }
    let Some(root) = std::env::var_os("MYRMEON_PAPER_CALLBACK_ROOT") else {
        return false;
    };
    let dir = PathBuf::from(root).join("program/tools/research");
    [
        (
            "myrmeon_callback_host.py",
            HOST,
        ),
        (
            "myrmeon_strategy.py",
            SDK,
        ),
    ]
    .iter()
    .all(|(name, pin)| {
        std::fs::read(dir.join(name)).is_ok_and(|bytes| Digest::of(&bytes).hex() == *pin)
    })
}

// Retain the projection only when the whole bounded history is available.
// Economic replay and settlement independently validate every source event.
pub(crate) fn history(epochs: &[recovery::DurableEpoch], proof: &Json) -> Option<Json> {
    // Store only owners eligible at a verified cut. Unrelated long histories
    // cannot exhaust the target callback's bounded event budget.
    let mut owners = BTreeSet::new();
    if let Some(cuts) = proof.get("cuts").and_then(Json::as_array) {
        for cut in cuts {
            owners.insert(cut.str_field("strategy_id").ok()?);
        }
    } else {
        let pending = proof.get("pending_order")?;
        let first = pending
            .get("orders")
            .and_then(Json::as_array)
            .and_then(|a| a.first())
            .unwrap_or(pending);
        owners.insert(first.str_field("strategy").ok()?);
    }
    let mut rows = Vec::new();
    for e in epochs.iter().flat_map(|epoch| &epoch.events) {
        if !e
            .strategy_instance
            .as_ref()
            .is_some_and(|id| owners.contains(id.as_str()))
        {
            continue;
        }
        if let Some(row) = observation(e) {
            if rows.len() == 64 {
                return None;
            }
            rows.push(row);
        }
    }
    let rows = Json::array(rows);
    (rows.canonical_bytes().len() <= 65536).then_some(rows)
}

pub(crate) fn observation(e: &myrmeon_core::event::DomainEvent) -> Option<Json> {
    let event = crate::python_worker::observation(e)?;
    Some(
        Json::object()
            .set(
                "strategy",
                Json::str(e.strategy_instance.as_ref()?.as_str()),
            )
            .set("generation", Json::int(e.auth_generation as i64))
            .set("event_id", Json::str(e.event_id.hex()))
            .set(
                "payload_digest",
                Json::str(Digest::of_json(&e.payload).hex()),
            )
            .set(
                "envelope_digest",
                Json::str(Digest::of_json(&e.to_json()).hex()),
            )
            .set("event", event),
    )
}

// The empty checkpoint denotes all zeros until the first matching rule.
// Registers use canonical 8-place fixed point, never floating point.
pub(crate) fn reduce(profile: &Json, state: &str, event: &Json) -> Result<String> {
    let rules = profile.get("registers").and_then(Json::as_array).ok_or_else(mismatch)?;
    let mut values = if state.is_empty() {
        vec![0i128; rules.len()]
    } else {
        state.split(',').map(|v| {
            let parsed = Cash::parse(v)?;
            if parsed.to_canonical() != v { return Err(mismatch()); }
            Ok(parsed.raw())
        }).collect::<Result<Vec<_>>>()?
    };
    if values.len() != rules.len() {
        return Err(mismatch());
    }
    let kind = event.str_field("kind")?;
    let mut matched = false;
    for (reg, slot) in rules.iter().zip(&mut values) {
        let Some(rule) = reg.get(kind) else { continue };
        matched = true;
        let value = rule.str_field("value")?;
        let operand = match value {
            "price" | "qty" | "fee" | "gross_quote" | "filled_qty" | "released" =>
                event.get("report").ok_or_else(mismatch)?.str_field(value)?,
            _ => value,
        };
        let amount = Cash::parse(operand)?.raw();
        *slot = match rule.str_field("op")? {
            "sum" => slot.checked_add(amount).filter(|v| *v != i128::MIN).ok_or_else(mismatch)?,
            "set" => amount,
            "min" => (*slot).min(amount),
            "max" => (*slot).max(amount),
            _ => return Err(mismatch()),
        };
    }
    if !matched { return Ok(state.to_owned()); }
    Ok(values.into_iter().map(|v| Cash::from_raw(v).to_canonical()).collect::<Vec<_>>().join(","))
}

pub(crate) fn advance(memory: &Json, event: &Json, profile: Option<&Json>) -> Result<Json> {
    let epoch = event.int_field("epoch")?;
    let sequence = event.int_field("sequence")?;
    if epoch <= 0
        || epoch < memory.int_field("epoch")?
        || sequence <= memory.int_field("sequence")?
    {
        return Err(mismatch());
    }
    let kind = event.str_field("kind")?;
    let mut state = memory.str_field("state")?.to_owned();
    if let Some(profile) = profile {
        state = reduce(profile, &state, event)?;
    } else if matches!(kind, "FILL_APPLIED" | "ORDER_TERMINAL") {
        if !state.is_empty() {
            state.push(',');
        }
        state.push_str(&format!("{kind}:{epoch}:{sequence}"));
        if kind == "FILL_APPLIED" {
            let id = event.str_field("fill_ref")?;
            if Digest::parse_hex(id)?.hex() != id || state.contains(id) {
                return Err(mismatch());
            }
            state.push(':');
            state.push_str(id);
        }
    }
    if state.len() > 4096 {
        return Err(mismatch());
    }
    Ok(memory
        .clone()
        .set("state", Json::str(state))
        .set("epoch", Json::int(epoch))
        .set("sequence", Json::int(sequence))
        .set("last_event", Json::str(Digest::of_json(event).hex())))
}

// A reused label cannot select events. The caller verified the original
// accepted receipt, grant, exact open set, immutable install and settlement.
pub(crate) fn project(pause: &Json, history: &Json, snapshot: &Json, program: &Program) -> Result<Json> {
    if program.digest().hex() != pause.str_field("program_digest")? { return Err(mismatch()); }
    let spec = program.custom().ok_or_else(mismatch)?;
    let profile = spec.paper_replay.as_ref();
    if profile.is_some() { pin_profile(spec)?; }
    let pending = pause.get("pending_order").ok_or_else(mismatch)?;
    let rows = pending
        .get("orders")
        .and_then(Json::as_array)
        .map_or(std::slice::from_ref(pending), |a| a.as_slice());
    let mut orders = BTreeSet::new();
    for row in rows {
        orders.insert(row.str_field("order_ref")?);
    }
    let prefix = pause.int_field("durable_prefix")?;
    let installed = pause
        .get("book")
        .ok_or_else(mismatch)?
        .int_field("after_sequence")?;
    let mut memory = Json::object()
        .set("schema", Json::str("external/1"))
        .set("state", Json::str(""))
        .set("program", Json::str(pause.str_field("program_digest")?))
        .set("epoch", Json::int(0))
        .set("sequence", Json::int(0));
    let mut suffix = Vec::new();
    let mut acknowledged = BTreeSet::new();
    let mut closed = BTreeSet::new();
    for row in history.as_array().ok_or_else(mismatch)? {
        if row.str_field("strategy")? != pause.str_field("strategy_id")? {
            continue;
        }
        let event = row.get("event").ok_or_else(mismatch)?;
        let order = event.str_field("order_id")?;
        let seq = event.int_field("sequence")?;
        if seq <= installed {
            continue;
        }
        if !orders.contains(order) {
            // A previous closed order contributes only to the independently
            // reconstructed original checkpoint. Never deliver it again.
            if seq > prefix {
                return Err(mismatch());
            }
            memory = advance(&memory, event, profile)?;
            continue;
        }
        if row.get("generation") != pause.get("expected_auth_generation") || closed.contains(order)
        {
            return Err(mismatch());
        }
        if seq <= prefix {
            if event.str_field("kind")? == "ORDER_TERMINAL" {
                return Err(mismatch());
            }
            if event.str_field("kind")? == "ORDER_ACKNOWLEDGED" {
                acknowledged.insert(order);
            }
            memory = advance(&memory, event, profile)?;
        } else {
            if event.str_field("kind")? == "ORDER_TERMINAL" {
                closed.insert(order);
            }
            suffix.push(row.clone());
        }
    }
    if acknowledged != orders
        || closed != orders
        || suffix.is_empty()
        || snapshot.get("callback_memory") != Some(&memory)
    {
        return Err(mismatch());
    }
    let before = Digest::of_json(&memory);
    for row in &suffix {
        memory = advance(&memory, row.get("event").ok_or_else(mismatch)?, profile)?;
    }
    Ok(Json::object()
        .set("rows", Json::array(suffix))
        .set("before", Json::str(before.hex()))
        .set("memory_digest", Json::str(Digest::of_json(&memory).hex()))
        .set(
            "state_digest",
            Json::str(Digest::of_json(&snapshot.clone().set("callback_memory", memory)).hex()),
        ))
}

pub(super) fn deliver(
    config: &WorkerConfig,
    engine: &mut WorkerEngine,
    batch: &Json,
) -> Result<()> {
    if !authorized(config) {
        return Err(mismatch());
    }
    let WorkerEngine::Component(engine) = engine else {
        return Err(mismatch());
    };
    let spec = engine.event_spec().ok_or_else(mismatch)?.clone();
    let memory = engine.callback_memory.as_mut().ok_or_else(mismatch)?;
    if Digest::of_json(memory).hex() != batch.str_field("before")? {
        return Err(mismatch());
    }
    let mut candidate = memory.clone();
    for row in jsonutil::array(batch, "rows")? {
        let event = row.get("event").ok_or_else(mismatch)?;
        let expected = advance(&candidate, event, spec.paper_replay.as_ref())?;
        crate::python_worker::observe(&spec, true, &mut candidate, event)?;
        if candidate != expected {
            return Err(mismatch());
        }
    }
    if Digest::of_json(&candidate).hex() != batch.str_field("memory_digest")? {
        return Err(mismatch());
    }
    *memory = candidate;
    Ok(())
}

#[test]
fn paper_profile_decimal_transition_and_failure_boundaries() {
    let profile = Json::parse(r#"{"registers":[
        {"FILL_APPLIED":{"op":"min","value":"fee"}},
        {"FILL_APPLIED":{"op":"max","value":"price"}},
        {"FILL_APPLIED":{"op":"sum","value":"qty"}},
        {"FILL_APPLIED":{"op":"set","value":"-0.1"}}
    ]}"#).unwrap();
    let row = Json::parse(r#"{"kind":"FILL_APPLIED","report":{"fee":"-0.01","price":"2.1","qty":"0.01"}}"#).unwrap();
    assert_eq!(reduce(&profile, "", &row).unwrap(), "-0.01,2.1,0.01,-0.1");
    assert_eq!(reduce(&profile, "-1,4,1,0", &row).unwrap(), "-1,4,1.01,-0.1");
    for state in ["-1,4,1", "-1,4,1.0,0", "-1,4,1701411834604692317316873037158.84105727,0"] {
        assert!(reduce(&profile, state, &row).is_err());
    }
    assert!(reduce(&profile, "", &row.set("report", Json::object())).is_err());
}
