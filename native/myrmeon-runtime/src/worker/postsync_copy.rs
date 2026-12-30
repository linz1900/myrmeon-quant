//! Test-only checkpoint transactions. The copy and detached lane have
//! separate admission rules. Neither can construct an executable lease.
use super::*;
use std::io::{Read, Write};
use std::path::PathBuf;

pub(super) struct Slot {
    _lock: fs::File,
    guard: Option<managed::Guard>,
    path: PathBuf,
    expected: Json,
    pin: String,
    pub(super) committed: bool,
}

fn io(_: std::io::Error) -> EconError {
    bad("isolated checkpoint I/O")
}

fn regular(path: &std::path::Path) -> Result<()> {
    let meta = fs::symlink_metadata(path).map_err(io)?;
    require(meta.is_file() && meta.len() <= 512 * 1024, "isolated regular file")
}

fn barrier(phase: &str) -> Result<()> {
    if std::env::var("MYRMEON_TEST_RECEIPT_CUT").as_deref() != Ok(phase) {
        return Ok(());
    }
    println!("RECEIPT_CUT {phase}");
    std::io::stdout().flush().map_err(io)?;
    let mut byte = [0];
    std::io::stdin().read_exact(&mut byte).map_err(io)?;
    require(byte == *b"+", "no test release")
}

impl Slot {
    pub(super) fn open(pin: &str, before: &[u8], state: &Json) -> Result<Self> {
        let cwd = std::env::current_dir().map_err(io)?.canonicalize().map_err(io)?;
        require(cwd.file_name().and_then(|s| s.to_str()) == Some("capture"), "capture root")?;
        let root = cwd.parent().ok_or_else(|| bad("isolated parent"))?
            .join(format!("receipt-copy-{pin}"));
        require(fs::symlink_metadata(&root).map_err(io)?.is_dir()
            && root.canonicalize().map_err(io)? == root, "isolated root")?;
        let path = root.join("unpublished.bin");
        let lock = root.join("writer.lock");
        regular(&lock)?;
        let lock = fs::OpenOptions::new().read(true).write(true).open(lock).map_err(io)?;
        lock.try_lock().map_err(|_| bad("copy busy"))?;
        Self::checked(path, lock, None, before, state)
    }

    pub(super) fn checked(path: PathBuf, lock: fs::File, guard: Option<managed::Guard>,
                          before: &[u8], state: &Json) -> Result<Self> {
        regular(&path)?;
        let data = fs::read(&path).map_err(io)?;
        let actual = Digest::of(&data).hex();
        if let Ok(required) = std::env::var("MYRMEON_TEST_CHECKPOINT_SHA256") {
            require(actual == required, "checkpoint changed after observation")?;
        }
        let resume = object(state, "resume")?.clone()
            .set("input_cursor", Json::int(8))
            .set("pending_decisions", Json::object())
            .set("pending_digest", Json::str(receipts::pending_digest(&BTreeMap::new()).hex()));
        let mut fields = state.as_object().ok_or_else(|| bad("closed fields"))?.clone();
        fields.remove("checkpoint_digest");
        let body = Json::Object(fields)
            .set("checkpoint_generation", Json::int(7))
            .set("resume", resume);
        let seal = Digest::of_json(&body);
        let expected = body.set("checkpoint_digest", Json::str(seal.hex()));
        let committed = data != before;
        if committed {
            require(data == expected.canonical_bytes(), "unexpected checkpoint copy")?;
            worker_checkpoint::decode(data, state.str_field("strategy_instance")?)?;
        }
        Ok(Self { _lock: lock, guard, path, expected, pin: actual, committed })
    }

    pub(super) fn result(&self, proof: Json, outcome: &str) -> Json {
        proof.set("through", Json::int(8))
            .set("generation", Json::int(7))
            .set("checkpoint", Json::str(&self.pin))
            .set("outcome", Json::str(outcome))
    }

    pub(super) fn commit(mut self, proof: Json, before: &[u8], id: &str) -> Result<Json> {
        require(!self.committed, "checkpoint already consumed")?;
        let (_, state) = worker_checkpoint::decode(before.to_vec(), id)?;
        let mut fields = self.expected.as_object().ok_or_else(|| bad("candidate"))?.clone();
        fields.remove("checkpoint_digest");
        fields.remove("state_bytes");
        let prepared = worker_checkpoint::PreparedCheckpoint::new(Json::Object(fields), state.raw_state);
        let encoded = prepared.encode_generation(7)?;
        barrier("PRE_COMMIT")?;
        if let Some(guard) = &self.guard {
            guard.check()?;
        }
        require(fs::read(&self.path).map_err(io)? == before, "checkpoint moved")?;
        let written = encoded.commit(&self.path)?;
        let data = fs::read(&self.path).map_err(io)?;
        require(data == self.expected.canonical_bytes()
            && written.file_size == data.len() as u64, "checkpoint readback")?;
        self.pin = Digest::of(&data).hex();
        worker_checkpoint::decode(data, id)?;
        self.committed = true;
        barrier("POST_COMMIT")?;
        Ok(self.result(proof, "APPLIED"))
    }
}
