//! Externally initialized PAPER wallet history. The Service never creates,
//! replaces or truncates this file, even when every lane file is missing.
use super::{invalid, regular, Digest, File, Json, Path, Result};
use std::io::{Read, Seek, SeekFrom, Write};

const WIDTH: u64 = 65;

pub(super) struct Progress {
    file: File,
    seed: String,
}

fn mismatch() -> myrmeon_core::EconError {
    invalid("COVERED_POOL_FRONTIER_MISMATCH")
}

impl Progress {
    pub(super) fn open(group: &Path, registry: Digest, pool: Digest) -> Result<Self> {
        let path = group.join(format!("pool-{}.heads", pool.hex()));
        regular(&path, false).map_err(|_| mismatch())?;
        let mut options = File::options();
        options.read(true).append(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // Allow read-only observers, deny other writers and replacement.
            options.share_mode(1);
        }
        let file = options.open(path).map_err(|_| mismatch())?;
        let seed = Digest::of_json(&Json::array(vec![
            Json::str("covered-pool-heads/1"),
            Json::str(registry.hex()),
            Json::str(pool.hex()),
        ]))
        .hex();
        let result = Self { file, seed };
        result.expect_line(0, &result.seed)?;
        Ok(result)
    }

    pub(super) fn expect_line(&self, version: u64, digest: &str) -> Result<()> {
        let mut file = &self.file;
        let mut row = [0; WIDTH as usize];
        file.seek(SeekFrom::Start(version * WIDTH))
            .and_then(|_| file.read_exact(&mut row))
            .map_err(|_| mismatch())?;
        if &row[..64] != digest.as_bytes() || row[64] != b'\n' {
            return Err(mismatch());
        }
        Ok(())
    }

    pub(super) fn verify(&self, version: u64, expected: &str) -> Result<()> {
        if version > 4096
            || self.file.metadata().map_err(|_| mismatch())?.len() != (version + 1) * WIDTH
        {
            return Err(mismatch());
        }
        self.expect_line(0, &self.seed)?;
        if version > 0 {
            self.expect_line(version, expected)?;
        } else if expected != "-" {
            return Err(mismatch());
        }
        Ok(())
    }

    pub(super) fn append(&self, version: u64, after: &str, digest: &str) -> Result<()> {
        if !(1..=4096).contains(&version) {
            return Err(mismatch());
        }
        self.verify(version - 1, after)?;
        let mut file = &self.file;
        file.write_all(format!("{digest}\n").as_bytes())
            .and_then(|_| file.sync_all())
            .map_err(|_| mismatch())?;
        self.verify(version, digest)
    }
}
