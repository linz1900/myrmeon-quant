//! Small JSON helpers shared by every runtime component.

use myrmeon_core::error::{EconError, Result};
use myrmeon_core::json::Json;
use std::path::Path;

/// Scope one synthetic write failure to the dispatching test thread.
/// Unrelated saves, including concurrent checkpoints, always use real I/O.
#[cfg(test)]
pub(crate) mod durable_fault {
    use std::{cell::RefCell, io, path::{Path, PathBuf}};

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Step { Sync, Rename, Readback }

    thread_local! {
        static ARMED: RefCell<Option<(PathBuf, Step)>> = const { RefCell::new(None) };
    }

    pub(crate) fn during<T>(path: &Path, step: Step, f: impl FnOnce() -> T) -> T {
        let dir = path.parent().unwrap();
        assert_eq!(dir.parent(), Some(std::env::temp_dir().as_path()));
        let fixture = dir.file_name().unwrap().to_str().unwrap();
        let spot = fixture.starts_with("myrmeon-operator-")
            && matches!(path.file_name().and_then(|n| n.to_str()),
                Some("status.spot-orders.json" | "stop.spot-orders-head" | "status.epoch"));
        let pm = fixture.starts_with("myrmeon-pm5-")
            && path.file_stem().and_then(|n| n.to_str()).is_some_and(|s|
                s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(pm || spot);
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) { ARMED.with(|slot| slot.take()); }
        }
        assert!(ARMED.with(|slot| slot.replace(Some((path.to_owned(), step)))).is_none());
        let _reset = Reset;
        f()
    }

    pub(super) fn check(path: &Path, step: Step) -> io::Result<()> {
        if ARMED.with(|slot| slot.borrow().as_ref().is_some_and(|(p, s)| p == path && *s == step)) {
            return Err(io::Error::other(format!("synthetic identity {step:?} failure")));
        }
        Ok(())
    }

    pub(super) fn readback(path: &Path) -> io::Result<Vec<u8>> {
        check(path, Step::Readback)?;
        std::fs::read(path)
    }
}

#[cfg(test)]
fn checkpoint_process_boundary(path: &Path, when: &str) {
    let Ok(stage) = std::env::var("MYRMEON_R9_CHECKPOINT_INTERRUPT") else { return; };
    let part = match path.file_name().and_then(|n| n.to_str()) {
        Some("service.economic-checkpoint.1.json") => "slot",
        Some("service.economic-checkpoint.current.json") => "pointer",
        _ => return,
    };
    let Some(dir) = path.parent() else { return; };
    if stage == format!("{part}-{when}-rename") && dir.join("checkpoint-crash-armed").is_file() {
        std::fs::write(dir.join("ready-to-kill"), std::process::id().to_string()).unwrap();
        std::thread::sleep(std::time::Duration::from_secs(30));
        panic!("fixture owner did not interrupt the checkpoint");
    }
}

pub fn load(path: &Path) -> Result<Json> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| EconError::InvalidInput(format!("cannot read {}: {e}", path.display())))?;
    Json::parse(&text)
}

/// Publish a diagnostic snapshot without truncating the version readers hold.
/// Deliberately non-durable. Financial acknowledgements still use save_durable.
pub(crate) fn publish_snapshot(path: &Path, value: &Json) -> Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| EconError::InvalidInput(e.to_string()))?;
    }
    let tmp = path.with_extension(format!("snapshot-{}-{}", std::process::id(), now_ns()));
    let mut f = std::fs::File::create_new(&tmp)
        .map_err(|e| EconError::InvalidInput(format!("snapshot create: {e}")))?;
    let result = f.write_all(&value.canonical_bytes());
    drop(f);
    if let Err(e) = result.and_then(|_| std::fs::rename(&tmp, path)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(EconError::InvalidInput(format!("snapshot publish: {e}")));
    }
    Ok(())
}

pub fn save(path: &Path, value: &Json) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| EconError::InvalidInput(format!("cannot create {}: {e}", parent.display())))?;
    }
    std::fs::write(path, value.canonical_bytes())
        .map_err(|e| EconError::InvalidInput(format!("cannot write {}: {e}", path.display())))
}

/// Durably persist `value` as canonical JSON at `path`.
///
/// This is the management-path durable write used by the STOP revoke and by the
/// recovery-approval consumption record. Every step is error-checked; an `Err` means the
/// caller must **not** claim a durable acknowledgement:
///
/// 1. create the parent directory;
/// 2. write a sibling temp file (`<name>.tmp-<pid>-<nanos>`) with `create_new`, then
///    `flush` and `sync_all` it (fsync of the data);
/// 3. atomically `rename` the temp file over the target;
/// 4. re-read the target and verify the exact canonical bytes (real confirmation that the
///    durable file, not just a cache, holds the record);
/// 5. best-effort `fsync` of the parent directory on Unix so the rename itself is durable.
///    Windows has no portable directory fsync from `std`; the file fsync plus atomic
///    replace is the documented boundary there.
pub fn save_durable(path: &Path, value: &Json) -> Result<()> {
    save_bytes_durable(path, &value.canonical_bytes())
}

pub(crate) fn save_bytes_durable(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let parent = match path.parent() {
        Some(parent) => parent.to_path_buf(),
        None => return Err(EconError::InvalidInput(format!("{} has no parent", path.display()))),
    };
    if !parent.as_os_str().is_empty() {
        std::fs::create_dir_all(&parent).map_err(|e| {
            EconError::InvalidInput(format!("cannot create {}: {e}", parent.display()))
        })?;
    }
    let file_name = path
        .file_name()
        .ok_or_else(|| EconError::InvalidInput(format!("{} has no file name", path.display())))?
        .to_string_lossy()
        .to_string();
    let temp = parent.join(format!(
        "{file_name}.tmp-{}-{}",
        std::process::id(),
        now_ns()
    ));
    let write_result = (|| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temp)?;
        file.write_all(bytes)?;
        file.flush()?;
        #[cfg(test)]
        durable_fault::check(path, durable_fault::Step::Sync)?;
        file.sync_all()?;
        drop(file);
        #[cfg(test)]
        checkpoint_process_boundary(path, "before");
        #[cfg(test)]
        durable_fault::check(path, durable_fault::Step::Rename)?;
        std::fs::rename(&temp, path)?;
        #[cfg(test)]
        checkpoint_process_boundary(path, "after");
        Ok(())
    })();
    if let Err(err) = write_result {
        let _ = std::fs::remove_file(&temp);
        return Err(EconError::InvalidInput(format!(
            "durable write {} failed: {err}",
            path.display()
        )));
    }
    #[cfg(test)]
    use durable_fault::readback;
    #[cfg(not(test))]
    use std::fs::read as readback;
    let readback = readback(path).map_err(|e| {
        EconError::InvalidInput(format!(
            "durable write {} could not be re-read: {e}",
            path.display()
        ))
    })?;
    if readback != bytes {
        return Err(EconError::InvalidInput(format!(
            "durable write {} verification failed: read-back differs",
            path.display()
        )));
    }
    sync_parent_directory(&parent);
    Ok(())
}

/// Durably remove a management file. The removal is only reported as successful when the
/// file is really gone afterwards; a Unix parent-directory fsync makes the removal
/// durable (best effort on Windows, where `std` has no portable directory fsync).
pub fn remove_durable(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(EconError::InvalidInput(format!(
                "cannot remove {}: {err}",
                path.display()
            )))
        }
    }
    if path.exists() {
        return Err(EconError::InvalidInput(format!(
            "durable removal {} verification failed: file still exists",
            path.display()
        )));
    }
    if let Some(parent) = path.parent() {
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        sync_parent_directory(parent);
    }
    Ok(())
}

#[cfg(unix)]
fn sync_parent_directory(directory: &Path) {
    if let Ok(handle) = std::fs::File::open(directory) {
        let _ = handle.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_parent_directory(_directory: &Path) {
    // Windows: `std::fs::File::open` cannot open a directory; `rename`/`remove_file` are
    // atomic at the OS level and the file itself was flushed with FlushFileBuffers. This
    // is the documented durability boundary on Windows.
}

pub fn string(value: &Json, key: &str) -> Result<String> {
    Ok(value.str_field(key)?.to_string())
}

pub fn opt_string(value: &Json, key: &str) -> Result<Option<String>> {
    match value.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(v) => Ok(Some(
            v.as_str()
                .ok_or_else(|| EconError::InvalidJson(format!("{key} is not a string")))?
                .to_string(),
        )),
    }
}

pub fn int(value: &Json, key: &str) -> Result<i64> {
    value.int_field(key)
}

pub fn opt_int(value: &Json, key: &str) -> Result<Option<i64>> {
    match value.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(v) => Ok(Some(
            v.as_i64()
                .ok_or_else(|| EconError::InvalidJson(format!("{key} is not an integer")))?,
        )),
    }
}

pub fn boolean(value: &Json, key: &str) -> Result<bool> {
    value.bool_field(key)
}

pub fn opt_boolean(value: &Json, key: &str) -> Result<Option<bool>> {
    match value.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(v) => Ok(Some(
            v.as_bool()
                .ok_or_else(|| EconError::InvalidJson(format!("{key} is not a boolean")))?,
        )),
    }
}

pub fn object<'a>(value: &'a Json, key: &str) -> Result<&'a Json> {
    value
        .get(key)
        .ok_or_else(|| EconError::InvalidJson(format!("missing object {key}")))
}

pub fn array<'a>(value: &'a Json, key: &str) -> Result<&'a Vec<Json>> {
    value
        .get(key)
        .and_then(Json::as_array)
        .ok_or_else(|| EconError::InvalidJson(format!("missing array {key}")))
}

/// The Reader and Worker must agree on the cut identity, including for old flat configs.
pub fn cut_deadline(config: &Json) -> Result<i64> {
    let old = config.config_integer_in("cut_deadline_ns", 1, i64::MAX)?;
    let nested = config.config_object("market_policy")?
        .map(|block| {
            block.config_fields("market_policy", &["cut_deadline_ns"])?;
            block.config_integer_in("cut_deadline_ns", 1, i64::MAX)
        }).transpose()?.flatten();
    if old.zip(nested).is_some_and(|(a, b)| a != b) {
        return Err(EconError::InvalidInput("conflicting market_policy.cut_deadline_ns and cut_deadline_ns".into()));
    }
    Ok(nested.or(old).unwrap_or(5_000_000_000))
}

pub fn now_ns() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

pub fn sleep_ms(ms: u64) {
    std::thread::sleep(std::time::Duration::from_millis(ms));
}

/// Deterministic xorshift64* generator (no external RNG dependency).
pub struct DeterministicRng {
    state: u64,
}

impl DeterministicRng {
    pub fn new(seed: u64) -> DeterministicRng {
        DeterministicRng {
            state: if seed == 0 { 0x9e3779b97f4a7c15 } else { seed },
        }
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    /// Bounded signed delta in `[-range, range]`.
    pub fn delta(&mut self, range: i64) -> i64 {
        if range <= 0 {
            return 0;
        }
        (self.next_u64() % (2 * range as u64 + 1)) as i64 - range
    }
}
