//! Reviewed RUST_PROCESS callback carried by the ordinary Worker binary.
//! The child only reads bounded strategy-step frames and writes responses.
//! Its output is independently checked by the Worker and the Service.
use super::*;
use myrmeon_core::strategy::custom::Spec;
use std::io::{BufRead, Read, Write};

pub const FLAG: &str = "--paper-fill-history-v1";
const MAX_IMAGE: u64 = 64 << 20;
const MAX_LINE: usize = 16_384;

fn invalid() -> EconError {
    EconError::Conflict {
        what: "PAPER_FILL_HISTORY_REFUSED",
    }
}

fn worker_name() -> String {
    format!("myrmeon-strategy-worker{}", std::env::consts::EXE_SUFFIX)
}

pub(crate) fn contract(spec: &Spec) -> bool {
    spec.external()
        && spec.events
        && spec.rust_process
        && spec.paper_replay.is_none()
        && spec.name == "paused_fills"
        && spec.version == 1
        && spec.inputs == BTreeMap::from([("bid".into(), Operand::BestBid)])
        && spec.outputs == BTreeSet::from(["count".into()])
}

// Deny substitution through Windows process creation. The staging directory
// never supplies the executable path of the built-in callback.
pub(crate) fn pin(path: &Path) -> Result<(std::fs::File, Digest)> {
    let mut options = std::fs::File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1);
    }
    let mut file = options.open(path).map_err(|_| invalid())?;
    let meta = file.metadata().map_err(|_| invalid())?;
    if !meta.is_file()
        || meta.len() == 0
        || meta.len() > MAX_IMAGE
        || path.canonicalize().map_err(|_| invalid())? != path
    {
        return Err(invalid());
    }
    // Use ring's accelerated SHA-256 via the existing rustls dependency.
    // Hash the complete file on every check, even when the path is unchanged.
    let provider = rustls::crypto::ring::cipher_suite::TLS13_AES_128_GCM_SHA256
        .tls13()
        .ok_or_else(invalid)?
        .common
        .hash_provider;
    if provider.algorithm() != rustls::crypto::hash::HashAlgorithm::SHA256 {
        return Err(invalid());
    }
    let mut sha = provider.start();
    let mut count = 0u64;
    let mut bytes = [0u8; 32768];
    loop {
        let n = file.read(&mut bytes).map_err(|_| invalid())?;
        if n == 0 {
            break;
        }
        count += n as u64;
        if count > MAX_IMAGE {
            return Err(invalid());
        }
        sha.update(&bytes[..n]);
    }
    if count != meta.len() {
        return Err(invalid());
    }
    let bytes = sha.finish();
    let digest = bytes.as_ref().try_into().map_err(|_| invalid())?;
    Ok((file, Digest::from_bytes(digest)))
}

fn current() -> Result<PathBuf> {
    std::env::current_exe()
        .and_then(|path| path.canonicalize())
        .map_err(|_| invalid())
}

pub(crate) fn staged(spec: &Spec) -> Result<()> {
    let here = current()?;
    let worker = here.with_file_name(worker_name());
    let root = PathBuf::from(std::env::var_os("MYRMEON_PAPER_CALLBACK_ROOT").ok_or_else(invalid)?);
    if !contract(spec) || !root.is_absolute() {
        return Err(invalid());
    }
    let staged = root
        .canonicalize()
        .map_err(|_| invalid())?
        .join("strategies")
        .join(format!("{}.exe", spec.digest.hex()));
    let (_worker, digest) = pin(&worker)?;
    if digest != spec.digest || pin(&staged)?.1 != digest {
        return Err(invalid());
    }
    Ok(())
}

pub(crate) fn command(spec: &Spec) -> Result<Option<(std::process::Command, std::fs::File)>> {
    if !contract(spec) {
        return Ok(None);
    }
    let here = current()?;
    if here.file_name() != Some(std::ffi::OsStr::new(&worker_name())) {
        return Ok(None);
    }
    let (file, digest) = pin(&here)?;
    if digest != spec.digest {
        return Ok(None);
    }
    let mut cmd = std::process::Command::new(here);
    cmd.arg(FLAG);
    Ok(Some((cmd, file)))
}

fn positive(text: &str) -> Result<i64> {
    let value = text.parse::<i64>().map_err(|_| invalid())?;
    if value <= 0 || value.to_string() != text {
        return Err(invalid());
    }
    Ok(value)
}

// Reparse the complete supplied history on each call. No process-local state
// survives a failed response and no caller can advance a hidden cursor.
fn validate(state: &str) -> Result<usize> {
    if state.len() > 4096 {
        return Err(invalid());
    }
    if state.is_empty() {
        return Ok(0);
    }
    let mut seen = BTreeSet::new();
    let mut previous = (0, 0);
    for item in state.split(',') {
        let mut parts = item.split(':');
        let kind = parts.next().ok_or_else(invalid)?;
        let epoch = positive(parts.next().ok_or_else(invalid)?)?;
        let sequence = positive(parts.next().ok_or_else(invalid)?)?;
        if epoch < previous.0 || sequence <= previous.1 {
            return Err(invalid());
        }
        previous = (epoch, sequence);
        match kind {
            "FILL_APPLIED" => {
                let id = parts.next().ok_or_else(invalid)?;
                if Digest::parse_hex(id)?.hex() != id || !seen.insert(id) {
                    return Err(invalid());
                }
            }
            "ORDER_TERMINAL" => (),
            _ => return Err(invalid()),
        }
        if parts.next().is_some() {
            return Err(invalid());
        }
    }
    Ok(seen.len())
}

fn step(frame: &Json, digest: Digest) -> Result<Json> {
    frame.config_fields(
        "fill history",
        &[
            "schema",
            "name",
            "version",
            "id",
            "source_sha256",
            "inputs",
            "event",
            "state",
            "time_ns",
        ],
    )?;
    let id = frame.str_field("id")?;
    if frame.str_field("schema")? != "myrmeon-strategy-step/2"
        || frame.str_field("name")? != "paused_fills"
        || frame.int_field("version")? != 1
        || frame.str_field("source_sha256")? != digest.hex()
        || Digest::parse_hex(id)?.hex() != id
        || frame.str_field("time_ns")?.parse::<i64>().is_err()
    {
        return Err(invalid());
    }
    let mut state = frame.str_field("state")?.to_owned();
    let count = validate(&state)?;
    let inputs = frame
        .get("inputs")
        .and_then(Json::as_object)
        .ok_or_else(invalid)?;
    let mut outputs = Json::object();
    match frame.get("event").ok_or_else(invalid)? {
        Json::Null => {
            if inputs.len() != 1 {
                return Err(invalid());
            }
            Cash::parse(
                inputs
                    .get("bid")
                    .and_then(Json::as_str)
                    .ok_or_else(invalid)?,
            )?;
            outputs = outputs.set("count", Json::str(count.to_string()));
        }
        event => {
            let kind = event.str_field("kind")?;
            if !inputs.is_empty() || kind.is_empty() {
                return Err(invalid());
            }
            if matches!(kind, "FILL_APPLIED" | "ORDER_TERMINAL") {
                let epoch = event.int_field("epoch")?;
                let seq = event.int_field("sequence")?;
                if !state.is_empty() {
                    state.push(',');
                }
                state.push_str(&format!("{kind}:{epoch}:{seq}"));
                if kind == "FILL_APPLIED" {
                    let fill = event.str_field("fill_ref")?;
                    if Digest::parse_hex(fill)?.hex() != fill {
                        return Err(invalid());
                    }
                    state.push(':');
                    state.push_str(fill);
                }
                validate(&state)?;
            }
        }
    }
    Ok(Json::object()
        .set("id", Json::str(id))
        .set("state", Json::str(state))
        .set("outputs", outputs))
}

pub fn serve() -> Result<()> {
    let (_file, digest) = pin(&current()?)?;
    let mut reader = std::io::stdin().lock();
    let mut writer = std::io::stdout().lock();
    loop {
        let mut line = Vec::new();
        let n = reader
            .by_ref()
            .take(MAX_LINE as u64 + 1)
            .read_until(b'\n', &mut line)
            .map_err(|_| invalid())?;
        if n == 0 {
            return Ok(());
        }
        if n > MAX_LINE || line.last() != Some(&b'\n') {
            return Err(invalid());
        }
        let frame = Json::parse(std::str::from_utf8(&line).map_err(|_| invalid())?)?;
        let mut reply = step(&frame, digest)?.canonical_bytes();
        reply.push(b'\n');
        if reply.len() > MAX_LINE {
            return Err(invalid());
        }
        writer
            .write_all(&reply)
            .and_then(|_| writer.flush())
            .map_err(|_| invalid())?;
    }
}
