//! Offline covered strategy execution. One request is outstanding at a time.
//! The caller supplies the trusted binary pin separately from the install.
use myrmeon_core::{
    delivery::{ProgramPeer, ProgramWorker},
    sha256::Sha256,
    Digest, EconError, Json, Result,
};
use std::{
    fs::{self, OpenOptions},
    io::{self, BufRead, BufReader, Read, Write},
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver, SyncSender},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const LIMIT: usize = 2 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(15);

fn refused(what: &'static str) -> EconError {
    EconError::Conflict { what }
}

fn pin(value: &str) -> Result<Digest> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(refused("covered worker digest"));
    }
    Digest::parse_hex(value)
}

// EOF is distinct from a partial last frame. The LF is outside the byte cap.
fn read_frame(reader: &mut impl BufRead, expected: Option<Digest>) -> Result<Option<Json>> {
    let mut bytes = Vec::new();
    reader
        .take((LIMIT + 1) as u64)
        .read_until(b'\n', &mut bytes)
        .map_err(|_| refused("covered worker read"))?;
    if bytes.is_empty() {
        return Ok(None);
    }
    if bytes.pop() != Some(b'\n') || expected.is_some_and(|d| d != Digest::of(&bytes)) {
        return Err(refused("covered worker frame or pin"));
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| refused("covered worker encoding"))?;
    let doc = Json::parse(text)?;
    if doc.canonical_bytes() != bytes {
        return Err(refused("noncanonical covered worker frame"));
    }
    Ok(Some(doc))
}

fn encode(value: &Json) -> Result<Vec<u8>> {
    let bytes = value.canonical_bytes();
    if bytes.len() > LIMIT {
        return Err(refused("covered worker frame limit"));
    }
    Ok(bytes)
}

fn write_frame(writer: &mut impl Write, bytes: &[u8]) -> Result<()> {
    writer
        .write_all(bytes)
        .and_then(|_| writer.write_all(b"\n"))
        .and_then(|_| writer.flush())
        .map_err(|_| refused("covered worker write"))
}

fn ready(digest: &str) -> Json {
    Json::object()
        .set("schema", Json::str("covered-ready/1"))
        .set("install_sha256", Json::str(digest))
}

/// Dedicated child entry point. No Worker configuration or transport selection.
pub fn run(install_pin: &str) -> Result<()> {
    let expected = pin(install_pin)?;
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let install = read_frame(&mut input, Some(expected))?
        .ok_or_else(|| refused("missing covered worker install"))?;
    let mut worker = ProgramWorker::open(&install)?;
    write_frame(&mut output, &encode(&ready(install_pin))?)?;
    while let Some(request) = read_frame(&mut input, None)? {
        let reply = worker.exchange(&request)?;
        write_frame(&mut output, &encode(&reply)?)?;
    }
    worker.finish()
}

fn spawn_sibling(expected: Digest, install_pin: &str) -> Result<Child> {
    let invalid = || refused("covered worker executable");
    let executable = std::env::current_exe().map_err(|_| invalid())?;
    let parent = executable.parent().ok_or_else(invalid)?;
    let file = parent.join("myrmeon-strategy-worker.exe");
    if !fs::symlink_metadata(&file)
        .map_err(|_| invalid())?
        .is_file()
    {
        return Err(invalid());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ only. Keep the verified file open across CreateProcess
        // to prevent a writable or replaceable image between hashing and launch.
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options
            .share_mode(1)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let image = options.open(&file).map_err(|_| invalid())?;
    let meta = image.metadata().map_err(|_| invalid())?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(invalid());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(invalid());
        }
    }
    let mut reader = BufReader::new(&image);
    let mut digest = Sha256::new();
    loop {
        let block = reader.fill_buf().map_err(|_| invalid())?;
        let len = block.len();
        if len == 0 {
            break;
        }
        digest.update(block);
        reader.consume(len);
    }
    if Digest::from_bytes(digest.finalize()) != expected {
        return Err(refused("covered worker binary pin"));
    }
    let mut command = Command::new(file);
    command
        .current_dir(parent)
        .args(["--local-depth-worker", install_pin])
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
        for key in ["SystemRoot", "WINDIR"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
    }
    command
        .spawn()
        .map_err(|_| refused("covered worker launch"))
}

// The background thread owns both pipe ends. The caller retains the process
// handle so its deadline also covers a full stdin pipe and the final EOF read.
fn pump(
    mut input: impl Write,
    mut output: impl BufRead,
    requests: Receiver<Vec<u8>>,
    replies: SyncSender<Result<Json>>,
) -> Result<()> {
    while let Ok(bytes) = requests.recv() {
        let result = write_frame(&mut input, &bytes).and_then(|_| {
            read_frame(&mut output, None)?.ok_or_else(|| refused("missing covered worker reply"))
        });
        let failed = result.is_err();
        if replies.try_send(result).is_err() || failed {
            return Err(refused("covered worker exchange failed"));
        }
    }
    // Every request was flushed before its reply. Close stdin to request
    // finish and reject even a single unsolicited trailing byte.
    drop(input);
    if !output
        .fill_buf()
        .map_err(|_| refused("covered worker EOF"))?
        .is_empty()
    {
        return Err(refused("unexpected covered worker output"));
    }
    Ok(())
}

pub struct LocalWorker {
    child: Child,
    requests: Option<SyncSender<Vec<u8>>>,
    replies: Receiver<Result<Json>>,
    io: Option<JoinHandle<Result<()>>>,
}

impl LocalWorker {
    #[cfg(all(
        test,
        feature = "capital-controlled-fixtures",
        feature = "local-covered-journal"
    ))]
    pub(crate) fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn start(worker_pin: &str, install: &Json) -> Result<Self> {
        let expected = pin(worker_pin)?;
        let bytes = encode(install)?;
        let install_pin = Digest::of(&bytes).hex();
        let (requests, incoming) = mpsc::sync_channel(1);
        let (outgoing, replies) = mpsc::sync_channel(1);
        let mut peer = Self {
            child: spawn_sibling(expected, &install_pin)?,
            requests: Some(requests),
            replies,
            io: None,
        };
        let input = peer
            .child
            .stdin
            .take()
            .ok_or_else(|| refused("covered worker stdin"))?;
        let output = peer
            .child
            .stdout
            .take()
            .ok_or_else(|| refused("covered worker stdout"))?;
        peer.io = Some(
            thread::Builder::new()
                .name("covered-worker-io".into())
                .spawn(move || pump(input, BufReader::new(output), incoming, outgoing))
                .map_err(|_| refused("covered worker I/O thread"))?,
        );
        if peer.request(bytes)? != ready(&install_pin) {
            return Err(refused("covered worker ready mismatch"));
        }
        Ok(peer)
    }

    fn request(&self, bytes: Vec<u8>) -> Result<Json> {
        self.requests
            .as_ref()
            .ok_or_else(|| refused("closed covered worker"))?
            .try_send(bytes)
            .map_err(|_| refused("covered worker unavailable"))?;
        self.replies
            .recv_timeout(TIMEOUT)
            .map_err(|err| match err {
                mpsc::RecvTimeoutError::Timeout => EconError::DeadlineExceeded {
                    kind: "covered worker exchange",
                },
                mpsc::RecvTimeoutError::Disconnected => refused("covered worker disconnected"),
            })?
    }

    pub fn finish(mut self) -> Result<()> {
        drop(
            self.requests
                .take()
                .ok_or_else(|| refused("closed covered worker"))?,
        );
        let until = Instant::now() + TIMEOUT;
        loop {
            if let Some(status) = self
                .child
                .try_wait()
                .map_err(|_| refused("covered worker wait"))?
            {
                if !status.success() {
                    return Err(refused("covered worker exit"));
                }
                if self.io.as_ref().is_some_and(JoinHandle::is_finished) {
                    return self
                        .io
                        .take()
                        .ok_or_else(|| refused("closed covered worker"))?
                        .join()
                        .map_err(|_| refused("covered worker I/O"))?;
                }
            }
            if Instant::now() >= until {
                return Err(EconError::DeadlineExceeded {
                    kind: "covered worker finish",
                });
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn close(&mut self) {
        self.requests.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(io) = self.io.take() {
            let _ = io.join();
        }
    }
}

impl ProgramPeer for LocalWorker {
    fn exchange(&mut self, request: &Json) -> Result<Json> {
        let result = encode(request).and_then(|bytes| self.request(bytes));
        if result.is_err() {
            self.close();
        }
        result
    }
}

impl Drop for LocalWorker {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_lf_document_and_canonical_pin() {
        let expected = Digest::of(b"{}");
        assert_eq!(pin(&expected.hex()).unwrap(), expected);
        for malformed in ["0".repeat(63), "A".repeat(64), "+0".repeat(32)] {
            assert!(pin(&malformed).is_err());
        }
        let mut frames = &b"{}\nnull\n"[..];
        assert_eq!(
            read_frame(&mut frames, Some(expected)).unwrap(),
            Some(Json::object())
        );
        assert_eq!(read_frame(&mut frames, None).unwrap(), Some(Json::Null));
        assert_eq!(read_frame(&mut frames, None).unwrap(), None);
        for malformed in ["{}", "{}\r\n", "{} \n", "\n", "{ }\n"] {
            assert!(read_frame(&mut malformed.as_bytes(), None).is_err());
        }
        assert!(read_frame(&mut &b"{}\n"[..], Some(Digest::ZERO)).is_err());
    }

    #[test]
    fn exact_limit_and_oversized_frame() {
        let bytes = encode(&Json::str("x".repeat(LIMIT - 2))).unwrap();
        assert_eq!(bytes.len(), LIMIT);
        let mut framed = Vec::new();
        write_frame(&mut framed, &bytes).unwrap();
        assert!(read_frame(&mut framed.as_slice(), None).unwrap().is_some());
        framed.insert(1, b'x');
        assert!(read_frame(&mut framed.as_slice(), None).is_err());
        assert!(encode(&Json::str("x".repeat(LIMIT - 1))).is_err());
    }

    #[test]
    fn eof_requires_no_trailing_output() {
        for suffix in ["", "!", "\n", "{}\n"] {
            let (tx, rx) = mpsc::sync_channel(1);
            let (reply, read) = mpsc::sync_channel(1);
            tx.send(b"{}".to_vec()).unwrap();
            drop(tx);
            let mut written = Vec::new();
            let output = format!("null\n{suffix}");
            let result = pump(&mut written, output.as_bytes(), rx, reply);
            assert_eq!(result.is_ok(), suffix.is_empty());
            assert_eq!(written, b"{}\n");
            assert_eq!(read.try_recv().unwrap().unwrap(), Json::Null);
        }
    }
}
