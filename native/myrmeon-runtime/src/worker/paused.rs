//! Offline qualification only. A trusted fixture owner pins the request by digest.
//! There is no Service socket, live feed or output grant. A separate terminal
//! comparison can evaluate one synthetic snapshot without submitting its draft.
use super::{build_engine, paused_batch, reinitialized_state_at, WorkerConfig, WorkerEngine};
use crate::recovery::{PersistedStrategyState, StrategyPrivateState};
use crate::worker_checkpoint::{self, PreparedCheckpoint, MANAGED_PRIVATE_STATE_FILE};
use crate::{jsonutil, protocol, python_worker};
use myrmeon_core::error::{EconError, Result};
use myrmeon_core::ids::{Digest, Mode};
use myrmeon_core::json::Json;
use myrmeon_core::strategy::WorkerState;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

#[path = "paused_builtin.rs"]
mod builtin;
#[cfg(test)]
#[path = "paused_capture.rs"]
pub(crate) mod capture;
#[path = "paused_decision.rs"]
mod decision;
#[path = "paused_prior.rs"]
mod prior;
#[path = "paused_publication.rs"]
mod publication;

const PINS: &[&str] = &[
    "stream_id",
    "history_generation",
    "worker_digest",
    "manifest_digest",
    "owner_digest",
    "lease_digest",
    "authorization_digest",
    "accepted_cursor",
    "input_cursor",
];

fn invalid() -> EconError {
    EconError::Conflict {
        what: "PAUSED_WORKER_IDENTITY_OR_BOUNDARY_MISMATCH",
    }
}

fn require(valid: bool) -> Result<()> {
    if valid {
        Ok(())
    } else {
        Err(invalid())
    }
}

fn private_dir(key: &str) -> Result<PathBuf> {
    let path = PathBuf::from(std::env::var_os(key).ok_or_else(invalid)?);
    require(path.is_absolute() && path.is_dir())?;
    path.canonicalize().map_err(|_| invalid())
}

// Serialize the prior-file check and replacement across independent processes.
fn guard(lane: &Path) -> Result<File> {
    let root = private_dir("MYRMEON_R1_TEST_ROOT")?;
    let profile = private_dir("MYRMEON_PAPER_CALLBACK_ROOT")?;
    require(
        root == std::env::temp_dir().canonicalize().map_err(|_| invalid())?
            && lane.is_absolute()
            && lane.is_dir()
            && profile.starts_with(&root),
    )?;
    let dir = lane.canonicalize().map_err(|_| invalid())?;
    require(dir.starts_with(&root) && dir != root)?;
    for name in [
        "worker.json",
        "header.json",
        "batch.json",
        MANAGED_PRIVATE_STATE_FILE,
        "paused.lock",
        "paused-barrier.json",
    ] {
        let file = dir.join(name);
        match fs::symlink_metadata(&file) {
            Ok(metadata) => {
                require(metadata.is_file() && file.canonicalize().map_err(|_| invalid())? == file)?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            _ => return Err(invalid()),
        }
    }
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("paused.lock"))
        .map_err(|_| invalid())?;
    lock.try_lock().map_err(|_| invalid())?;
    Ok(lock)
}

fn barrier(lane: &Path, stage: &str) -> Result<()> {
    if std::env::var("MYRMEON_RV5_PAUSE").as_deref() == Ok(stage) {
        let marker = lane.join("paused-barrier.json");
        require(!marker.try_exists().map_err(|_| invalid())?)?;
        jsonutil::save_durable(
            &marker,
            &Json::object()
                .set("stage", Json::str(stage))
                .set("pid", Json::int(i64::from(std::process::id()))),
        )?;
        std::thread::sleep(std::time::Duration::from_secs(20));
        return Err(EconError::Unsupported(
            "paused Worker interruption timed out",
        ));
    }
    Ok(())
}

fn pinned(lane: &Path, name: &str, digest: &str) -> Result<Json> {
    let value = jsonutil::load(&lane.join(name))?;
    require(Digest::of_json(&value).hex() == digest)?;
    Ok(value)
}

fn settings(lane: &Path, header: &Json) -> Result<WorkerConfig> {
    let raw = pinned(lane, "worker.json", header.str_field("worker_digest")?)?;
    // Only inline fixture artifacts. In particular, no external manifest pathname.
    require(raw.get("manifest").and_then(Json::as_object).is_some())?;
    let config = WorkerConfig::from_document(raw)?;
    require(
        config.mode == Mode::Paper
            && config.service_addr == "127.0.0.1:0"
            && config.token == "fixture"
            && config.state_path == lane.join(MANAGED_PRIVATE_STATE_FILE)
            && config.engine_mode == "component-plan"
            && config.manifest.strategy_id.as_str() == config.strategy_id
            && config.manifest.digest().hex() == header.str_field("manifest_digest")?
            && config.component_plan.is_some()
            && config.manifest.native_program_digest.is_none()
            && config.manifest.mode_compat == ["BACKTEST", "PAPER"]
            && config.manifest.order_deadline_ns.is_some()
            && !config.require_restore
            && config.reinitialize_approval.is_none(),
    )?;
    if config.program.requires_external_strategy() {
        require(
            config
                .component_plan
                .as_ref()
                .is_some_and(|p| p.instances.is_empty()),
        )?;
    } else {
        require(
            header.int_field("input_cursor")? == 1 && header.int_field("accepted_cursor")? > 0,
        )?;
        builtin::validate(&config)?;
    }
    Ok(config)
}

fn validate_header(header: &Json) -> Result<()> {
    header.config_fields(
        "paused observations",
        &[
            "operation",
            "stream_id",
            "history_generation",
            "worker_digest",
            "manifest_digest",
            "owner_digest",
            "lease_digest",
            "authorization_digest",
            "accepted_cursor",
            "input_cursor",
            "after",
            "through",
            "prior_file_digest",
            "publication",
            "batch_digest",
            "previous_header_digest",
            "decision_input",
        ],
    )?;
    for key in [
        "history_generation",
        "worker_digest",
        "manifest_digest",
        "owner_digest",
        "lease_digest",
        "authorization_digest",
        "batch_digest",
    ] {
        let digest = header.str_field(key)?;
        require(
            digest.len() == 64
                && digest != Digest::ZERO.hex()
                && digest
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        )?;
    }
    publication::enabled(header)?;
    let comparison = matches!(header.str_field("operation")?, "DECIDE" | "APPLY_DECIDE");
    require(
        comparison == header.get("decision_input").is_some()
            && comparison == header.get("previous_header_digest").is_some(),
    )?;
    require(
        !header.str_field("stream_id")?.is_empty()
            && matches!(
                (
                    header.int_field("input_cursor")?,
                    header.int_field("accepted_cursor")?
                ),
                (0, 0) | (1, 1..)
            )
            && matches!(
                (
                    header.str_field("operation")?,
                    header.get("prior_file_digest")
                ),
                ("ANCHOR", Some(Json::Null))
                    | ("APPLY" | "DECIDE" | "APPLY_DECIDE", Some(Json::Str(_)))
            ),
    )?;
    Ok(())
}

// Economic progress is the full, authenticated through anchor in paused_header.
// Neither callback count nor Journal sequence advances the two ordinary cursors.
fn metadata(config: &WorkerConfig, header: &Json, observed_ns: i64) -> Result<Json> {
    let private = StrategyPrivateState {
        strategy_instance: config.strategy_id.clone(),
        manifest_digest: Some(config.manifest.digest()),
        state_schema: "myrmeon-state/1".into(),
        state_digest: Digest::ZERO,
        warmup_samples: header.uint_field("input_cursor")?,
        accepted_cursor: header.uint_field("accepted_cursor")?,
        raw_state: Vec::new(),
    };
    let resume = Json::object()
        .set("scope", Json::str(header.str_field("stream_id")?))
        .set(
            "paper_recovery_policy",
            Json::str("PAUSED_OBSERVATIONS_FIXTURE"),
        )
        .set("program_digest", Json::str(config.program.digest().hex()))
        .set(
            "service_epoch",
            Json::int(
                header
                    .get("through")
                    .ok_or_else(invalid)?
                    .int_field("epoch")?,
            ),
        )
        .set("clean_close", Json::Bool(false))
        .set("input_cursor", Json::int(header.int_field("input_cursor")?))
        .set(
            "accepted_cursor",
            Json::int(header.int_field("accepted_cursor")?),
        );
    Ok(private
        .to_metadata_json()
        .set("resume", resume)
        .set("max_observation_ns", Json::int(observed_ns))
        .set("paused_header", header.clone())
        .set("header_digest", Json::str(Digest::of_json(header).hex())))
}

// Reconstruct the exact commit extension after an ACK loss without rewriting the
// state file. These tiny, empty-plan fixtures only accept the canonical v1 envelope.
fn read_back(config: &WorkerConfig) -> Result<(Json, Json, Vec<u8>, i64)> {
    let path = &config.state_path;
    let (Some(envelope), PersistedStrategyState::Present(private)) =
        worker_checkpoint::read(path, &config.strategy_id)
    else {
        return Err(invalid());
    };
    let header = envelope.get("paused_header").ok_or_else(invalid)?;
    validate_header(header)?;
    // A completed comparison cannot become a new observation or decision base.
    require(header.get("decision_input").is_none())?;
    let generation = envelope.int_field("checkpoint_generation")?;
    require(generation > 0 && (generation == 1) == (header.str_field("operation")? == "ANCHOR"))?;
    let observed_ns = envelope.int_field("max_observation_ns")?;
    require(
        observed_ns >= 0
            && (generation != 1 || (observed_ns > 0) == (header.int_field("input_cursor")? > 0)),
    )?;
    let mut body = metadata(config, header, observed_ns)?
        .set("checkpoint_generation", Json::int(generation))
        .set("state_digest", Json::str(private.state_digest.hex()))
        .set(
            "state_bytes",
            envelope.get("state_bytes").ok_or_else(invalid)?.clone(),
        );
    let seal = Json::str(Digest::of_json(&body).hex());
    body = body.set("checkpoint_digest", seal.clone());
    require(body == envelope)?;
    let bytes = body.canonical_bytes();
    let resume = body.get("resume").ok_or_else(invalid)?;
    let mut ack = protocol::message("WORKER_CHECKPOINT_COMMITTED")
        .set("schema", Json::str(worker_checkpoint::COMMITTED_SCHEMA))
        .set("manifest_digest", Json::str(config.manifest.digest().hex()))
        .set("strategy", Json::str(&config.strategy_id))
        .set("checkpoint_generation", Json::int(generation))
        .set("checkpoint_digest", seal.clone())
        .set("payload_seal", seal)
        .set("file_name", Json::str(MANAGED_PRIVATE_STATE_FILE))
        .set("file_size", Json::int(bytes.len() as i64))
        .set("file_digest", Json::str(Digest::of(&bytes).hex()));
    for key in [
        "scope",
        "service_epoch",
        "program_digest",
        "owner_session",
        "auth_generation",
        "input_cursor",
        "accepted_cursor",
        "clean_close",
        "pending_digest",
        "receipt_digest",
    ] {
        ack = ack.set(key, resume.get(key).cloned().unwrap_or(Json::Null));
    }
    worker_checkpoint::verify_committed_file(path, &ack)?;
    Ok((header.clone(), ack, private.raw_state, observed_ns))
}

fn reply(status: &str, header: &Json, ack: Json, state: &str, callbacks: usize) -> Result<Json> {
    Ok(Json::object()
        .set("status", Json::str(status))
        .set("callbacks", Json::int(callbacks as i64))
        .set("state", Json::str(state))
        .set("file_digest", Json::str(ack.str_field("file_digest")?))
        .set(
            "checkpoint_generation",
            Json::int(ack.int_field("checkpoint_generation")?),
        )
        .set("header_digest", Json::str(Digest::of_json(header).hex()))
        .set("batch_digest", Json::str(header.str_field("batch_digest")?))
        .set(
            "through",
            header.get("through").ok_or_else(invalid)?.clone(),
        )
        .set("checkpoint", ack))
}

fn callback_state<'a>(engine: &'a WorkerEngine, header: &Json, events: &[Json]) -> Result<&'a str> {
    let WorkerEngine::Component(component) = engine else {
        return Err(invalid());
    };
    if component.event_spec().is_none() {
        require(component.callback_memory.is_none())?;
        return Ok("");
    }
    let memory = component.callback_memory.as_ref().ok_or_else(invalid)?;
    let state = memory.str_field("state")?;
    let sequence = memory.uint_field::<u64>("sequence")?;
    let epoch = memory.uint_field::<u64>("epoch")?;
    let through = header.get("through").ok_or_else(invalid)?;
    require(
        sequence <= through.uint_field::<u64>("sequence")?
            && epoch <= through.uint_field::<u64>("epoch")?,
    )?;
    if header.str_field("operation")? == "ANCHOR" {
        if header.int_field("input_cursor")? == 0 {
            require(sequence == 0 && epoch == 0 && state.is_empty())?;
        } else {
            require(sequence > 0 && epoch > 0 && !state.is_empty())?;
        }
    } else if let Some(last) = events.last() {
        // last_event identifies the projected callback input. The original
        // Journal payload digest is a different field of the pinned batch.
        require(
            sequence == last.uint_field::<u64>("sequence")?
                && epoch == last.uint_field::<u64>("epoch")?
                && memory.str_field("last_event")? == Digest::of_json(last).hex(),
        )?;
    } else {
        let after = header.get("after").ok_or_else(invalid)?;
        require(
            sequence <= after.uint_field::<u64>("sequence")?
                && epoch <= after.uint_field::<u64>("epoch")?,
        )?;
    }
    Ok(state)
}

fn freeze(
    config: &WorkerConfig,
    header: &Json,
    generation: u64,
    engine: &WorkerEngine,
    state: &WorkerState,
    decision: Option<&Json>,
    observed_ns: i64,
) -> Result<worker_checkpoint::EncodedCheckpoint> {
    let mut meta = metadata(config, header, observed_ns)?;
    if let Some(result) = decision {
        let resume = meta
            .get("resume")
            .ok_or_else(invalid)?
            .clone()
            .set("input_cursor", Json::int(result.int_field("input_cursor")?))
            .set(
                "paper_recovery_policy",
                Json::str("TERMINAL_COMPARISON_FIXTURE"),
            );
        meta = meta
            .set("decision", result.clone())
            .set("resume", resume)
            .set("warmup_samples", Json::int(state.samples as i64));
    }
    let prepared = PreparedCheckpoint::new(meta, engine.snapshot(state));
    prepared.encode_generation(generation)
}

/// Run one controlled transaction without opening a Service or Gateway connection.
pub fn run(lane: &Path, header_digest: &str, retry_file: Option<&str>) -> Result<Json> {
    let _lock = guard(lane)?;
    let header = pinned(lane, "header.json", header_digest)?;
    validate_header(&header)?;
    let step = publication::enabled(&header)?;
    require(retry_file.is_none() || step)?;
    let config = settings(lane, &header)?;
    let batch = pinned(lane, "batch.json", header.str_field("batch_digest")?)?;
    let events = paused_batch::validate(&header, &batch, &config.strategy_id)?;
    let operation = header.str_field("operation")?;
    let anchor = operation == "ANCHOR";
    let comparison = header.get("decision_input").is_some();
    require(
        !anchor
            || (events.is_empty()
                && batch.get("prior").is_some() == (header.int_field("input_cursor")? > 0)),
    )?;
    let (mut engine, _, _) = build_engine(&config, &[], false)?;
    let WorkerEngine::Component(component) = &engine else {
        return Err(invalid());
    };
    let spec = component.event_spec().cloned();
    let snapshot_only = !config.program.requires_external_strategy();
    require(spec.is_none() == snapshot_only)?;

    let (mut state, generation, mut observed_ns) = if config
        .state_path
        .try_exists()
        .map_err(|_| invalid())?
    {
        let (old, ack, raw, observed_ns) = read_back(&config)?;
        require(PINS.iter().all(|key| old.get(key) == header.get(key)))?;
        // A step retry is strictly read-only. Its trusted expected digest
        // came from the original writer before the possible ACK loss.
        if let Some(expected) = retry_file {
            require(old == header && ack.str_field("file_digest")? == expected)?;
        } else if step {
            require(old != header && publication::enabled(&old)?)?;
        } else if publication::enabled(&old)? {
            // Only a terminal comparison may leave the step protocol.
            require(operation == "DECIDE")?;
        }
        let accepted = header.uint_field::<u64>("accepted_cursor")?;
        let inputs = header.uint_field::<u64>("input_cursor")?;
        let state = engine.restore(&raw, accepted)?;
        require(
            state.samples == inputs
                && state.last_apply_sequence == inputs
                && state.last_source_generation == inputs
                && state.accepted_cursor == accepted
                && engine.snapshot(&state) == raw,
        )?;
        if snapshot_only {
            builtin::verify(&engine, &state)?;
        }
        if old == header {
            return reply(
                "IDEMPOTENT",
                &header,
                ack,
                callback_state(&engine, &header, &events)?,
                0,
            );
        }
        require(
            !anchor && ack.str_field("file_digest")? == header.str_field("prior_file_digest")?,
        )?;
        if comparison {
            require(header.str_field("previous_header_digest")? == Digest::of_json(&old).hex())?;
        }
        if operation == "DECIDE" {
            // Revalidate the same evidence without redelivering any observations.
            require(
                old.str_field("operation")? == "APPLY"
                    && old.get("batch_digest") == header.get("batch_digest")
                    && old.get("after") == header.get("after")
                    && old.get("through") == header.get("through"),
            )?;
        } else {
            require(
                old.get("through") == header.get("after")
                    && (operation != "APPLY_DECIDE" || old.str_field("operation")? == "ANCHOR"),
            )?;
        }
        let next = ack
            .int_field("checkpoint_generation")?
            .checked_add(1)
            .ok_or_else(invalid)?;
        (state, next as u64, observed_ns)
    } else {
        require(anchor && retry_file.is_none())?;
        let mut state = reinitialized_state_at(&mut engine, 0)?;
        let floor = match batch.get("prior") {
            Some(source) => prior::initialize(&config, &header, source, &mut engine, &mut state)?,
            None => 0,
        };
        if snapshot_only {
            builtin::verify(&engine, &state)?;
        }
        (state, 1, floor)
    };

    // Empty suffixes still advance the economic boundary. Retain the previous
    // time floor so an older book cannot appear fresh after such a handoff.
    for event in &events {
        observed_ns = observed_ns.max(event.int_field("time_ns")?);
    }
    let fresh = comparison
        .then(|| decision::input(&config, &header, &state, observed_ns))
        .transpose()?;
    // Snapshot strategies consume one final account view at the next input.
    // Validate every suffix, but never manufacture event callbacks for them.
    let observations = if operation == "DECIDE" || snapshot_only {
        &[][..]
    } else {
        events.as_slice()
    };
    if !observations.is_empty() {
        barrier(lane, "BEFORE_CALLBACK")?;
        let WorkerEngine::Component(component) = &mut engine else {
            return Err(invalid());
        };
        let spec = spec.as_ref().ok_or_else(invalid)?;
        let memory = component.callback_memory.as_mut().ok_or_else(invalid)?;
        for event in observations {
            // Reject any overlap here as well as at the Journal boundary. The
            // ordinary callback adapter accepts an identical last event as a no-op.
            require(event.int_field("sequence")? > memory.int_field("sequence")?)?;
            python_worker::observe(spec, true, memory, event)?;
        }
    }
    let decision = if let Some(input) = fresh {
        let before = callback_state(&engine, &header, &events)?.to_owned();
        let draft = decision::evaluate(&mut engine, &mut state, &input)?;
        if snapshot_only {
            builtin::verify(&engine, &state)?;
            let account = header
                .get("decision_input")
                .and_then(|r| r.get("account"))
                .ok_or_else(invalid)?;
            Some(draft.set("account_digest", Json::str(Digest::of_json(account).hex())))
        } else {
            require(callback_state(&engine, &header, &events)? != before)?;
            Some(draft)
        }
    } else {
        None
    };
    let callback = callback_state(&engine, &header, &events)?;
    barrier(lane, "BEFORE_SAVE")?;
    let candidate = freeze(
        &config, &header, generation, &engine, &state, decision.as_ref(), observed_ns,
    )?;
    if step {
        publication::request(&header, generation, &candidate)?;
    }
    // A changed lease, request or prior file while the callback ran invalidates
    // this candidate. No partial callback state has been published yet.
    pinned(lane, "header.json", header_digest)?;
    pinned(lane, "worker.json", header.str_field("worker_digest")?)?;
    pinned(lane, "batch.json", header.str_field("batch_digest")?)?;
    if anchor {
        require(!config.state_path.try_exists().map_err(|_| invalid())?)?;
    } else {
        let (_, prior, _, _) = read_back(&config)?;
        require(prior.str_field("file_digest")? == header.str_field("prior_file_digest")?)?;
    }
    let committed = candidate.commit(&config.state_path)?;
    let ack = committed.ack.ok_or_else(invalid)?;
    worker_checkpoint::verify_committed_file(&config.state_path, &ack)?;
    barrier(lane, "AFTER_SAVE")?;
    if let Some(draft) = decision {
        return Ok(
            reply("DECIDED", &header, ack, callback, observations.len())?.set("decision", draft),
        );
    }
    reply(
        if anchor { "ANCHORED" } else { "APPLIED" },
        &header,
        ack,
        callback,
        observations.len(),
    )
}
