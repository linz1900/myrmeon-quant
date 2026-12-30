//! Canonical report arrays with resident and temporary-file sinks.
use super::{write_canonical_stream, write_canonical_string};
use myrmeon_core::{error::{EconError, Result}, ids::Digest, json::Json, sha256::Sha256};
use std::{collections::BTreeMap, fs::{File, OpenOptions}, io::{self, BufWriter, Write}, path::PathBuf};

pub(super) fn report_io(error: io::Error) -> EconError {
    EconError::InvalidInput(format!("cannot stream replay report: {error}"))
}

#[derive(Clone, Copy)]
pub(super) enum Capture {
    Resident,
    Spill,
    Discard,
}

pub(super) struct Rows {
    capture: Capture,
    resident: Vec<Json>,
    spill: Option<Spill>,
    count: usize,
}

impl Rows {
    pub(super) fn new(capture: Capture) -> Self {
        Self { capture, resident: Vec::new(), spill: None, count: 0 }
    }

    pub(super) fn len(&self) -> usize {
        self.count
    }

    pub(super) fn push(&mut self, row: Json) -> Result<()> {
        match self.capture {
            Capture::Resident => self.resident.push(row),
            Capture::Spill => {
                if self.spill.is_none() {
                    self.spill = Some(Spill::create()?);
                }
                let writer = self.spill.as_mut().expect("initialized spill").writer.as_mut().expect("open spill");
                if self.count != 0 {
                    writer.write_all(b",").map_err(report_io)?;
                }
                write_canonical_stream(writer, &row).map_err(report_io)?;
            }
            Capture::Discard => {}
        }
        self.count += 1;
        Ok(())
    }

    pub(super) fn finish(mut self) -> Result<Array> {
        if let Some(mut spill) = self.spill.take() {
            let mut writer = spill.writer.take().expect("open spill");
            writer.write_all(b"]").map_err(report_io)?;
            writer.flush().map_err(report_io)?;
            Ok(Array::Spilled(spill))
        } else {
            Ok(Array::Resident(self.resident))
        }
    }
}

pub(super) enum Array {
    Resident(Vec<Json>),
    Spilled(Spill),
}

impl Array {
    pub(super) fn into_memory(self) -> Vec<Json> {
        match self {
            Self::Resident(rows) => rows,
            Self::Spilled(_) => unreachable!("resident output requested for an array already spilled"),
        }
    }

    fn write(&self, sink: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Resident(rows) => {
                sink.write_all(b"[")?;
                for (index, item) in rows.iter().enumerate() {
                    if index != 0 {
                        sink.write_all(b",")?;
                    }
                    write_canonical_stream(sink, item)?;
                }
                sink.write_all(b"]")
            }
            Self::Spilled(spill) => spill.write(sink),
        }
    }
}

pub(super) struct Spill {
    writer: Option<BufWriter<File>>,
    path: PathBuf,
}

impl Spill {
    fn create() -> Result<Self> {
        let nonce = getrandom::u64().map_err(|error| EconError::InvalidInput(error.to_string()))?;
        let path = std::env::temp_dir().join(format!("myrmeon-report-{}-{nonce:016x}", std::process::id()));
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut spill = Self { writer: Some(BufWriter::with_capacity(64 * 1024, options.open(&path).map_err(report_io)?)), path };
        spill.writer.as_mut().expect("open spill").write_all(b"[").map_err(report_io)?;
        Ok(spill)
    }

    fn write(&self, sink: &mut impl Write) -> io::Result<()> {
        // io::copy uses a fixed-size buffer even for arbitrarily long arrays.
        io::copy(&mut File::open(&self.path)?, sink).map(|_| ())
    }
}

impl Drop for Spill {
    fn drop(&mut self) {
        drop(self.writer.take());
        let _ = std::fs::remove_file(&self.path);
    }
}

struct DigestSink(Sha256);

impl Write for DigestSink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) fn execution_digest(orders: &Array, fills: &Array, summary: &Json) -> Result<Digest> {
    let mut sink = DigestSink(Sha256::new());
    sink.write_all(b"[").map_err(report_io)?;
    orders.write(&mut sink).map_err(report_io)?;
    sink.write_all(b",").map_err(report_io)?;
    fills.write(&mut sink).map_err(report_io)?;
    sink.write_all(b",").map_err(report_io)?;
    write_canonical_stream(&mut sink, summary).map_err(report_io)?;
    sink.write_all(b"]").map_err(report_io)?;
    Ok(Digest::from_bytes(sink.0.finalize()))
}

pub(super) type Spills = BTreeMap<String, Spill>;

pub(super) fn attach(doc: Json, spills: &mut Spills, field: &str, rows: Array) -> Json {
    match rows {
        Array::Resident(rows) => doc.set(field, Json::array(rows)),
        Array::Spilled(spill) => {
            spills.insert(field.to_owned(), spill);
            // The placeholder participates in canonical key ordering.
            doc.set(field, Json::Null)
        }
    }
}

pub(super) fn write_document(sink: &mut impl Write, doc: &Json, spills: &Spills) -> io::Result<()> {
    if spills.is_empty() {
        return write_canonical_stream(sink, doc);
    }
    let fields = doc.as_object().expect("report object");
    sink.write_all(b"{")?;
    for (index, (key, item)) in fields.iter().enumerate() {
        if index != 0 {
            sink.write_all(b",")?;
        }
        write_canonical_string(sink, key)?;
        sink.write_all(b":")?;
        if let Some(spill) = spills.get(key) {
            spill.write(sink)?;
        } else {
            write_canonical_stream(sink, item)?;
        }
    }
    sink.write_all(b"}")
}
