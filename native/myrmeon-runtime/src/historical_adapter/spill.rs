use super::{input_io, ArchiveProjection, EconError, NormalizedMarketEvent, Result, Json, Digest};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Debug)]
struct Scratch(PathBuf);

impl Scratch {
    fn create() -> Result<Self> {
        let nonce = getrandom::u64().map_err(|error| EconError::InvalidInput(error.to_string()))?;
        let path = std::env::temp_dir().join(format!("myrmeon-replay-{}-{nonce:016x}", std::process::id()));
        let directory = &mut fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            directory.mode(0o700);
        }
        directory.create(&path).map_err(input_io)?;
        Ok(Self(path))
    }

    fn create_file(&self, name: &str) -> Result<File> {
        OpenOptions::new().read(true).write(true).create_new(true).open(self.0.join(name)).map_err(input_io)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // Delete only the known files created by this replay, then its private directory.
        for name in ["events", "keys", "slots-0", "slots-1"] {
            let _ = fs::remove_file(self.0.join(name));
        }
        let _ = fs::remove_dir(&self.0);
    }
}

pub(super) type RecordedEvent = (NormalizedMarketEvent, Option<ArchiveProjection>);

pub(super) struct SpoolWriter {
    writer: BufWriter<File>,
    scratch: Arc<Scratch>,
}

impl SpoolWriter {
    pub(super) fn create() -> Result<Self> {
        let scratch = Arc::new(Scratch::create()?);
        let writer = BufWriter::with_capacity(64 * 1024, scratch.create_file("events")?);
        Ok(Self { writer, scratch })
    }

    pub(super) fn push(&mut self, event: &NormalizedMarketEvent, proof: Option<ArchiveProjection>) -> Result<()> {
        let row = event.to_json();
        let bytes = row.canonical_bytes();
        self.push_row(row, &bytes, proof)
    }

    pub(super) fn push_row(&mut self, mut row: Json, bytes: &[u8], proof: Option<ArchiveProjection>) -> Result<()> {
        if let Some(proof) = proof {
            row = row.set("archive_projection", Json::object()
                .set("previous", Json::int(proof.previous_sequence as i64))
                .set("last_omitted_book", proof.last_omitted_book_sequence.map_or(Json::Null, |value| Json::int(value as i64))));
            self.writer.write_all(&row.canonical_bytes()).map_err(input_io)?;
        } else {
            self.writer.write_all(bytes).map_err(input_io)?;
        }
        self.writer.write_all(b"\n").map_err(input_io)
    }

    pub(super) fn finish(mut self) -> Result<EventSpool> {
        self.writer.flush().map_err(input_io)?;
        Ok(EventSpool(self.scratch))
    }
}

#[derive(Clone, Debug)]
pub(super) struct EventSpool(Arc<Scratch>);

impl EventSpool {
    pub(super) fn read(&self) -> Result<SpoolReader> {
        let file = File::open(self.0.0.join("events")).map_err(input_io)?;
        Ok(SpoolReader {
            reader: BufReader::with_capacity(64 * 1024, file),
            line: String::new(),
            _scratch: self.0.clone(),
        })
    }
}

#[derive(Debug)]
pub(super) struct SpoolReader {
    reader: BufReader<File>,
    line: String,
    _scratch: Arc<Scratch>,
}

impl SpoolReader {
    pub(super) fn next(&mut self) -> Result<Option<RecordedEvent>> {
        self.line.clear();
        if self.reader.read_line(&mut self.line).map_err(input_io)? == 0 {
            return Ok(None);
        }
        let row = Json::parse(&self.line)?;
        let proof = row.get("archive_projection").map(|value| -> Result<_> {
            Ok(ArchiveProjection {
                previous_sequence: value.int_field("previous")? as u64,
                last_omitted_book_sequence: value.get("last_omitted_book").and_then(Json::as_i64).map(|n| n as u64),
            })
        }).transpose()?;
        Ok(Some((NormalizedMarketEvent::from_json(&row)?, proof)))
    }
}

const RESIDENT_KEYS: usize = 4096;

/// Exact identity lookup with a fixed-size in-memory prefix and a temporary on-disk
/// open-addressed table. Occurrence IDs can be redelivered arbitrarily far apart.
/// The hash locates candidate slots. Equality always compares the complete key.
#[derive(Default)]
pub(super) struct Seen {
    memory: std::collections::BTreeMap<String, Digest>,
    spill: Option<DiskIndex>,
}

impl Seen {
    pub(super) fn insert(&mut self, key: String, digest: Digest) -> Result<Option<Digest>> {
        if self.spill.is_none() {
            if let Some(previous) = self.memory.get(&key) {
                return Ok(Some(*previous));
            }
            if self.memory.len() < RESIDENT_KEYS {
                self.memory.insert(key, digest);
                return Ok(None);
            }
            let mut spill = DiskIndex::create()?;
            for (key, digest) in std::mem::take(&mut self.memory) {
                spill.insert(&key, digest)?;
            }
            self.spill = Some(spill);
        }
        self.spill.as_mut().expect("initialized disk index").insert(&key, digest)
    }
}

const SLOT_BYTES: u64 = 16;

struct DiskIndex {
    keys: File,
    slots: File,
    scratch: Scratch,
    file_number: usize,
    capacity: u64,
    len: u64,
    end: u64,
}

impl DiskIndex {
    fn create() -> Result<Self> {
        let scratch = Scratch::create()?;
        let keys = scratch.create_file("keys")?;
        let slots = scratch.create_file("slots-0")?;
        let capacity = 16384;
        slots.set_len(capacity * SLOT_BYTES).map_err(input_io)?;
        Ok(Self { keys, slots, scratch, file_number: 0, capacity, len: 0, end: 0 })
    }

    fn read_slot(slots: &mut File, index: u64) -> Result<(u64, u64)> {
        slots.seek(SeekFrom::Start(index * SLOT_BYTES)).map_err(input_io)?;
        let mut entry = [0; SLOT_BYTES as usize];
        slots.read_exact(&mut entry).map_err(input_io)?;
        let (hash, offset) = entry.split_at(8);
        Ok((u64::from_le_bytes(hash.try_into().unwrap()), u64::from_le_bytes(offset.try_into().unwrap())))
    }

    fn write_slot(slots: &mut File, index: u64, hash: u64, offset: u64) -> Result<()> {
        slots.seek(SeekFrom::Start(index * SLOT_BYTES)).map_err(input_io)?;
        let mut entry = [0; SLOT_BYTES as usize];
        entry[..8].copy_from_slice(&hash.to_le_bytes());
        entry[8..].copy_from_slice(&offset.to_le_bytes());
        slots.write_all(&entry).map_err(input_io)
    }

    fn grow(&mut self) -> Result<()> {
        const NAMES: [&str; 2] = ["slots-0", "slots-1"];
        let next = 1 - self.file_number;
        let mut slots = self.scratch.create_file(NAMES[next])?;
        let capacity = self.capacity.checked_mul(2).filter(|size| *size <= u64::MAX / SLOT_BYTES)
            .ok_or(EconError::Overflow("historical occurrence index capacity"))?;
        slots.set_len(capacity * SLOT_BYTES).map_err(input_io)?;
        self.slots.rewind().map_err(input_io)?;
        let mut reader = BufReader::with_capacity(64 * 1024, &mut self.slots);
        for _ in 0..self.capacity {
            let mut entry = [0; SLOT_BYTES as usize];
            reader.read_exact(&mut entry).map_err(input_io)?;
            let hash = u64::from_le_bytes(entry[..8].try_into().unwrap());
            let offset = u64::from_le_bytes(entry[8..].try_into().unwrap());
            if offset == 0 { continue; }
            let mut index = hash & (capacity - 1);
            while Self::read_slot(&mut slots, index)?.1 != 0 {
                index = (index + 1) & (capacity - 1);
            }
            Self::write_slot(&mut slots, index, hash, offset)?;
        }
        drop(std::mem::replace(&mut self.slots, slots));
        fs::remove_file(self.scratch.0.join(NAMES[self.file_number])).map_err(input_io)?;
        self.file_number = next;
        self.capacity = capacity;
        Ok(())
    }

    fn insert(&mut self, key: &str, digest: Digest) -> Result<Option<Digest>> {
        if self.len >= self.capacity / 2 {
            self.grow()?;
        }
        let hash = u64::from_le_bytes(Digest::of(key.as_bytes()).as_bytes()[..8].try_into().unwrap());
        let mut index = hash & (self.capacity - 1);
        let len = u64::try_from(key.len()).map_err(|_| EconError::Overflow("historical occurrence key length"))?;
        loop {
            let (previous_hash, offset) = Self::read_slot(&mut self.slots, index)?;
            if offset == 0 {
                let end = self.end.checked_add(40).and_then(|end| end.checked_add(len))
                    .ok_or(EconError::Overflow("historical occurrence index length"))?;
                self.keys.seek(SeekFrom::Start(self.end)).map_err(input_io)?;
                self.keys.write_all(&len.to_le_bytes()).map_err(input_io)?;
                self.keys.write_all(key.as_bytes()).map_err(input_io)?;
                self.keys.write_all(digest.as_bytes()).map_err(input_io)?;
                Self::write_slot(&mut self.slots, index, hash, self.end + 1)?;
                self.end = end;
                self.len += 1;
                return Ok(None);
            }
            if hash == previous_hash {
                self.keys.seek(SeekFrom::Start(offset - 1)).map_err(input_io)?;
                let mut size = [0; 8];
                self.keys.read_exact(&mut size).map_err(input_io)?;
                if u64::from_le_bytes(size) == len {
                    let mut candidate = vec![0; key.len()];
                    self.keys.read_exact(&mut candidate).map_err(input_io)?;
                    if candidate == key.as_bytes() {
                        let mut digest = [0; 32];
                        self.keys.read_exact(&mut digest).map_err(input_io)?;
                        return Ok(Some(Digest::from_bytes(digest)));
                    }
                }
            }
            index = (index + 1) & (self.capacity - 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn occurrence_index_preserves_exact_keys_across_spill_and_growth() {
        let mut seen = Seen::default();
        let original = Digest::of(b"original");
        for index in 0..10_000 {
            assert_eq!(seen.insert(format!("producer:{index}"), original).unwrap(), None);
        }
        let scratch = seen.spill.as_ref().unwrap().scratch.0.clone();
        assert_eq!(seen.spill.as_ref().unwrap().capacity, 32768);
        for index in [1, 4096, 8192, 9999] {
            assert_eq!(seen.insert(format!("producer:{index}"), Digest::ZERO).unwrap(), Some(original));
        }
        drop(seen);
        assert!(!scratch.exists());
    }
}
