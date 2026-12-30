//! A non-sending test owner after the original Worker and both Services exited.
//! The parent owns the disposable process tree. No caller-supplied destination.
use super::*;
use std::path::{Path, PathBuf};

fn io(_: std::io::Error) -> EconError {
    bad("detached PAPER file")
}

fn read(path: &Path) -> Result<Vec<u8>> {
    let meta = fs::symlink_metadata(path).map_err(io)?;
    require(
        meta.is_file() && meta.len() <= 2 * 1024 * 1024,
        "detached file type",
    )?;
    fs::read(path).map_err(io)
}

pub(super) struct Guard {
    files: Vec<(PathBuf, Digest)>,
    suffix: PathBuf,
}

impl Guard {
    pub(super) fn check(&self) -> Result<()> {
        for (path, expected) in &self.files {
            require(
                Digest::of(&read(path)?) == *expected,
                "detached evidence changed",
            )?;
        }
        require(
            fs::read_dir(&self.suffix).map_err(io)?.count() == 2,
            "extra detached input",
        )
    }
}

pub(super) fn open(
    pin: &str,
    raw: &[Vec<u8>],
    owner: &Json,
    closed: &Json,
    held: &Json,
    end: &Json,
) -> Result<copy::Slot> {
    let exe = std::env::current_exe()
        .map_err(io)?
        .canonicalize()
        .map_err(io)?;
    let root = exe.parent().ok_or_else(|| bad("missing fixture root"))?;
    require(
        exe.file_name().and_then(|s| s.to_str()) == Some("fixture-service.exe")
            && root
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.starts_with("shared-paper-")),
        "not a disposable PAPER process",
    )?;
    let permit = root.join("detached-witness.json");
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(root.join("detached-owner.lock"))
        .map_err(io)?;
    lock.try_lock().map_err(|_| bad("detached owner busy"))?;
    let bytes = read(&permit)?;
    let expected =
        std::env::var("MYRMEON_TEST_DETACHED_SHA256").map_err(|_| bad("missing parent"))?;
    require(Digest::of(&bytes).hex() == expected, "detached parent pin")?;
    let evidence = parse(&bytes)?;
    let observed = object(&evidence, "observation")?;
    let frame = object(held, "frame")?;
    let receipt = object(frame, "receipt")?;
    let private = object(closed, "resume")?;
    let key = receipt.str_field("decision_key")?;
    require(
        evidence.str_field("capture")? == pin
            && number(&evidence, "epoch")? == 4
            && evidence.get("owner") == Some(owner)
            && observed.str_field("reason")? == "PENDING_REFUSAL_ORIGINAL_REQUIRED"
            && observed.str_field("status")? == "BLOCKED"
            && observed.str_field("delivery")? == "UNKNOWN"
            && observed.get("send_authority") == Some(&Json::Bool(false))
            && observed.get("owner_session") == owner.get("worker_session")
            && observed.get("observed_frame_digest") == held.get("digest")
            && observed.str_field("decision_key")? == key
            && observed.get("checkpoint_payload_digest")
                == object(private, "pending_decisions")?.get(key)
            && observed.get("economic_event_id") == end.get("event_id")
            && observed.get("economic_cursor") == end.get("sequence")
            && observed.get("accepted_cursor") == private.get("accepted_cursor")
            && observed.get("input_cursor") == private.get("input_cursor")
            && observed.get("observed_input_cursor") == frame.get("worker_input_cursor")
            && number(observed, "service_epoch")? == 3
            && number(observed, "pending_decisions")? == 1
            && private.get("clean_close") == Some(&Json::Bool(false)),
        "detached observation",
    )?;
    let validation = owner.str_field("validation_digest")?;
    require(
        Digest::parse_hex(validation)?.hex() == validation,
        "validation identity",
    )?;
    let lane = root.join("prepared");
    let registry = lane.join("service-status.paper-registry.json");
    let config = lane.join("service-4.json");
    let checkpoint = registry
        .with_extension("workers")
        .join(validation)
        .join("resume-3");
    let suffix = checkpoint.join("input-suffix");
    require(
        suffix.canonicalize().map_err(io)? == suffix
            && parse(&read(&config)?)?.str_field("mode")? == "PAPER",
        "detached lane",
    )?;
    let original = read(&registry)?;
    require(
        evidence.str_field("registry")? == Digest::of(&original).hex(),
        "detached registry",
    )?;
    let store = parse(&original)?;
    let entry = object(object(&store, "entries")?, "example-paper")?;
    let attempt = object(entry, "resume_attempt")?;
    let request = object(attempt, "request")?;
    for key in [
        "manifest_digest",
        "install_id",
        "validation_digest",
        "resume_verified",
    ] {
        require(
            entry.get(key) == Some(object(owner, key)?),
            "detached installation",
        )?;
    }
    require(
        number(entry, "worker_resume_epoch")? == 3
            && number(request, "service_epoch")? == 3
            && request.get("target_auth_generation") == owner.get("generation")
            && request.get("stream_id") == evidence.get("stream")
            && request.str_field("strategy_id")? == "example-paper"
            && request.str_field("schema")? == "myrmeon-paper-resume/4",
        "detached launch",
    )?;
    let guard = Guard {
        files: vec![
            (permit, Digest::of(&bytes)),
            (registry, Digest::of(&original)),
            (config, Digest::parse_hex(evidence.str_field("config")?)?),
            (
                lane.join("approvals.json"),
                Digest::parse_hex(evidence.str_field("approvals")?)?,
            ),
            (
                suffix.join("seg-00000000000000000005.mws"),
                Digest::of(&raw[6]),
            ),
            (suffix.join("suffix-meta.json"), Digest::of(&raw[7])),
        ],
        suffix,
    };
    guard.check()?;
    require(
        std::env::var("MYRMEON_TEST_CHECKPOINT_SHA256").is_ok(),
        "missing checkpoint pin",
    )?;
    copy::Slot::checked(
        checkpoint.join("private-state.json"),
        lock,
        Some(guard),
        &raw[1],
        closed,
    )
}
