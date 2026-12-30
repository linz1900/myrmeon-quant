//! One preassigned owner per synthetic account in a registered PAPER group.
//! Paths derive from the local workspace or controlled installation. Registry
//! strings are compared as identities only and are never opened as paths.
use super::{
    hex, invalid, load, object, regular, reserve, Digest, File, Json, Path, PathBuf, Result,
};
use myrmeon_core::{ids::AccountId, VenueId};
use std::collections::BTreeSet;

#[path = "pool_progress.rs"]
mod progress;

pub(super) struct Claims {
    progress: Option<progress::Progress>,
    registry: Option<(PathBuf, Digest)>,
    _files: Vec<File>,
    #[cfg(windows)]
    _handles: Vec<std::os::windows::io::OwnedHandle>,
}

fn key(pair: &Json) -> Result<Digest> {
    let venue = VenueId::new(pair.str_field("venue")?)?;
    let wallet = AccountId::new(pair.str_field("wallet")?)?;
    Ok(Digest::of_json(&Json::array(vec![
        Json::str(venue.as_str()),
        Json::str(wallet.as_str()),
    ])))
}

fn conflict() -> myrmeon_core::EconError {
    invalid("COVERED_POOL_CONFLICT")
}

fn registry(path: &Path, pin: Digest) -> Result<Json> {
    let doc = load(path).map_err(|_| invalid("COVERED_POOL_UNVERIFIED"))?;
    if Digest::of_json(&doc) != pin {
        return Err(invalid("COVERED_POOL_UNVERIFIED"));
    }
    Ok(doc)
}

fn registered(
    doc: &Json,
    header: &Json,
    canonical: Digest,
    installation: &Path,
    lane: &str,
    worker: &str,
) -> Result<BTreeSet<Digest>> {
    doc.config_fields("PAPER pools", &["schema", "pools"])?;
    let pools = doc.config_array("pools")?.ok_or_else(conflict)?;
    if doc.str_field("schema")? != "covered-paper-pools/1" || !(1..=128).contains(&pools.len()) {
        return Err(conflict());
    }
    let selected = key(object(header, "custody")?)?;
    let mut routes = BTreeSet::new();
    let mut owners = BTreeSet::new();
    let mut matched = None;
    for pool in pools {
        pool.config_fields(
            "PAPER pool",
            &[
                "venue",
                "wallet",
                "aliases",
                "lane",
                "installation",
                "worker_sha256",
                "stream_sha256",
            ],
        )?;
        let id = key(pool)?;
        let name = pool.str_field("lane")?;
        let directory = pool.str_field("installation")?;
        let program = pool.str_field("worker_sha256")?;
        let stream = pool.str_field("stream_sha256")?;
        let aliases = pool.config_array("aliases")?.ok_or_else(conflict)?;
        if !hex(name, 32)
            || !hex(program, 64)
            || !hex(stream, 64)
            || directory.is_empty()
            || aliases.len() > 32
            || !owners.insert(name)
            || !routes.insert(id)
        {
            return Err(conflict());
        }
        let mut keys = BTreeSet::from([id]);
        for pair in aliases {
            pair.config_fields("PAPER account alias", &["venue", "wallet"])?;
            let alias = key(pair)?;
            if !routes.insert(alias) {
                return Err(conflict());
            }
            keys.insert(alias);
        }
        if keys.contains(&selected) {
            matched = Some((id, keys, name, directory, program, stream));
        }
    }
    let (id, keys, name, directory, program, stream) =
        matched.ok_or_else(|| invalid("COVERED_POOL_UNKNOWN"))?;
    if id != canonical {
        return Err(invalid("COVERED_POOL_ROUTE_MISMATCH"));
    }
    let actual = installation.canonicalize().map_err(|_| conflict())?;
    let actual = actual.to_str().ok_or_else(conflict)?;
    #[cfg(windows)]
    let actual = actual.strip_prefix(r"\\?\").unwrap_or(actual);
    if name != lane || directory != actual {
        return Err(invalid("COVERED_POOL_OWNER_MISMATCH"));
    }
    // The registry pins the original economic stream. The outer approved
    // header additionally binds the route and registry without a digest cycle.
    let original = Json::object()
        .set("schema", Json::str("local-covered-stream/1"))
        .set("template", object(header, "template")?.clone())
        .set("count", object(header, "count")?.clone());
    if program != worker || stream != Digest::of_json(&original).hex() {
        return Err(invalid("COVERED_POOL_STREAM_MISMATCH"));
    }
    Ok(keys)
}

impl Claims {
    pub(super) fn acquire(
        parent: &Path,
        header: &Json,
        account: &Json,
        lane: &str,
        worker: &str,
    ) -> Result<Self> {
        let installation = parent.parent().ok_or_else(conflict)?;
        let group = installation.parent().filter(|p| {
            p.file_name().is_some_and(|n| {
                n.to_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case("covered-pools"))
            })
        });
        let canonical = key(account)?;
        let (keys, binding) = match (header.str_field("schema")?, group) {
            ("local-covered-stream/1", None) => (BTreeSet::from([canonical]), None),
            ("local-covered-stream/2", Some(group)) => {
                regular(group, true)?;
                regular(installation, true)?;
                let path = group.join("registry.json");
                let pin =
                    Digest::parse_hex(object(header, "custody")?.str_field("registry_sha256")?)?;
                let doc = registry(&path, pin)?;
                let keys = registered(&doc, header, canonical, installation, lane, worker)?;
                (keys, Some((path, pin)))
            }
            _ => return Err(invalid("COVERED_POOL_REGISTRATION_REQUIRED")),
        };
        let mut claims = Self {
            progress: None,
            registry: binding,
            _files: Vec::new(),
            #[cfg(windows)]
            _handles: Vec::new(),
        };
        // Acquire in stable digest order. A partial acquisition drops all
        // handles on return. Legacy owners still contend on their raw key.
        for key in keys {
            claims
                ._files
                .push(reserve(&parent.join(format!("pool-{}.lock", key.hex())))?);
            #[cfg(windows)]
            claims._handles.push(
                myrmeon_platform::proc::claim_covered_paper_pool(key).map_err(|e| {
                    if e.kind() == std::io::ErrorKind::AlreadyExists {
                        invalid("COVERED_OWNER_PRESENT")
                    } else {
                        invalid("COVERED_LOCK")
                    }
                })?,
            );
        }
        if let (Some(group), Some((_, pin))) = (group, &claims.registry) {
            claims.progress = Some(progress::Progress::open(group, *pin, canonical)?);
        }
        claims.check()?;
        Ok(claims)
    }

    pub(super) fn verify(&self, head: Option<&Json>) -> Result<()> {
        if let Some(progress) = &self.progress {
            self.check()?;
            if let Some(head) = head {
                progress.verify(head.uint_field("version")?, &Digest::of_json(head).hex())?;
            } else {
                progress.verify(0, "-")?;
            }
        }
        Ok(())
    }

    // Opening a previously published registered lane is the point where two
    // separately retained histories meet. Compare them once, before restoring
    // a cursor. The running owner already checks and extends its current tip.
    pub(super) fn verify_reopen(
        &self,
        version: u64,
        boundary: impl Fn(u64) -> Result<Json>,
    ) -> Result<()> {
        let Some(progress) = &self.progress else {
            return Ok(());
        };
        let mismatch = || invalid("COVERED_POOL_FRONTIER_MISMATCH");
        let mut after = String::from("-");
        for n in 1..=version {
            let marker = boundary(n).map_err(|_| mismatch())?;
            if marker.str_field("after_sha256").ok() != Some(after.as_str()) {
                return Err(mismatch());
            }
            let digest = marker.str_field("head_sha256").map_err(|_| mismatch())?;
            if !hex(digest, 64) {
                return Err(mismatch());
            }
            progress.expect_line(n, digest)?;
            after.clear();
            after.push_str(digest);
        }
        Ok(())
    }

    // Inspection includes the single reserved but unpublished boundary.
    // Replacement passes only published markers. Both require the exact history.
    #[cfg(feature = "local-covered-journal")]
    pub(super) fn verify_markers(&self, markers: &[Json]) -> Result<()> {
        if let Some(progress) = &self.progress {
            self.check()?;
            let last = markers.last().ok_or_else(conflict)?;
            progress.verify(markers.len() as u64, last.str_field("head_sha256")?)?;
            for (index, marker) in markers.iter().enumerate().take(markers.len() - 1) {
                progress.expect_line(index as u64 + 1, marker.str_field("head_sha256")?)?;
            }
        }
        Ok(())
    }

    pub(super) fn advance(&self, version: u64, marker: &Json) -> Result<()> {
        if let Some(progress) = &self.progress {
            self.check()?;
            progress.append(
                version,
                marker.str_field("after_sha256")?,
                marker.str_field("head_sha256")?,
            )?;
        }
        Ok(())
    }

    pub(super) fn check(&self) -> Result<()> {
        if let Some((path, pin)) = &self.registry {
            registry(path, *pin)?;
        }
        Ok(())
    }
}
