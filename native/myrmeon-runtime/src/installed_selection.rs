//! Windows installed account processes share the desktop's selector lock.
//! Keep it for the process lifetime, including shutdown and late reports.
//! A standalone build has no selection and continues to use its lane leases.
#[cfg(windows)]
use std::{
    fs::{self, File},
    io::{self, Error, ErrorKind, Read},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::OnceLock,
};

#[cfg(windows)]
use myrmeon_core::json::Json;

#[cfg(windows)]
struct Selection {
    _pointer: File,
    bin: PathBuf,
}

#[cfg(windows)]
static SELECTED: OnceLock<Selection> = OnceLock::new();

/// Call from a writer entry point before it creates any lane files. No lookup
/// is needed on a placement, report, cancellation, or the shutdown path.
pub fn require_writer() {
    #[cfg(windows)]
    {
        if SELECTED.get().is_some() {
            return;
        }
        match std::env::current_exe().and_then(|exe| pin_for(&exe)) {
            Ok(None) => {}
            Ok(Some(selection)) => {
                let _ = SELECTED.set(selection);
            }
            Err(error) => {
                eprintln!("INSTALL_SELECTION_UNVERIFIED: {error} Check install_release.ps1 -Status and use the selected build.");
                std::process::exit(2);
            }
        }
    }
}

#[cfg(windows)]
fn installed_root(exe: &Path) -> Option<&Path> {
    let bin = exe.parent()?;
    let program = bin.parent()?;
    (bin.file_name()?.eq_ignore_ascii_case("bin")
        && program.parent()?.file_name()?.eq_ignore_ascii_case("versions"))
        .then_some(program)
}

#[cfg(windows)]
fn no_pending(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(_) => Err(Error::other("Installation selection pending.")),
    }
}

#[cfg(windows)]
fn record(path: &Path, schema: &str) -> io::Result<(File, Json, myrmeon_core::Digest)> {
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    let mut file = File::options()
        .read(true)
        .share_mode(1) // FILE_SHARE_READ, excluding writes, deletion and replacement.
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let info = file.metadata()?;
    if !info.is_file() || info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(Error::other("Invalid installation record."));
    }
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    let row = Json::parse(text.trim_start_matches('\u{feff}'))
        .map_err(|_| Error::other("Unreadable installation record."))?;
    if row.str_field("schema") != Ok(schema) {
        return Err(Error::other("Unexpected installation record."));
    }
    Ok((file, row, myrmeon_core::Digest::of(text.as_bytes())))
}

#[cfg(windows)]
fn pin_for(exe: &Path) -> io::Result<Option<Selection>> {
    let physical = exe.canonicalize()?;
    let root = match (installed_root(exe), installed_root(&physical)) {
        (None, None) => {
            // A moved installed tree must not become a standalone distribution.
            for program in [exe, &physical].into_iter().filter_map(|p| p.parent()?.parent()) {
                match fs::symlink_metadata(program.join("install-manifest.json")) {
                    Err(e) if e.kind() == ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                    Ok(_) => return Err(Error::other("Installed writer moved outside its original slot.")),
                }
            }
            return Ok(None);
        }
        (Some(program), Some(root))
            if program.file_name() == root.file_name()
                && program.canonicalize()? == root
                && physical.parent() == Some(root.join("bin").as_path())
                && exe.file_name() == physical.file_name() => root,
        _ => return Err(Error::other("Unexpected installed writer path.")),
    };
    let prefix = root.parent().and_then(Path::parent).ok_or_else(|| Error::other("Missing prefix."))?;
    let pending = prefix.join("selection.pending.json");
    no_pending(&pending)?;
    let (pointer, current, _) = record(&prefix.join("current.json"), "myrmeon-install-current/1")?;
    let (_, manifest, _) = record(&root.join("install-manifest.json"), "myrmeon-install-manifest/1")?;
    check_slot(root, prefix, &current, &manifest)?;
    no_pending(&pending)?;
    Ok(Some(Selection { _pointer: pointer, bin: root.join("bin") }))
}

#[cfg(windows)]
fn check_slot(root: &Path, prefix: &Path, current: &Json, manifest: &Json) -> io::Result<()> {
    let matches_prefix = |value: &Json| value.as_str().is_some_and(|s| {
        let path = Path::new(s);
        path.is_absolute() && path.canonicalize().is_ok_and(|actual| actual == prefix)
    });
    let version = current.str_field("version").unwrap_or_default();
    let tag = current.str_field("tag").unwrap_or_default();
    for token in [version, tag] {
        if !token.starts_with(|c: char| c.is_ascii_alphanumeric())
            || token.ends_with('.')
            || !token.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return Err(Error::other("Invalid installed version or tag."));
        }
    }
    let mut name = version.to_owned();
    if !tag.eq_ignore_ascii_case("default") {
        name.push_str(&format!("-{tag}"));
    }
    if current.get("slot_id").is_some() {
        let slot = current.str_field("slot_id").unwrap_or_default();
        if slot.len() != 32 || !slot.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Err(Error::other("Invalid installed generation."));
        }
        name.push_str(&format!("-g{slot}"));
    }
    let dir = format!("versions/{name}");
    if root.file_name() != Some(name.as_ref())
        || !manifest.get("prefix").is_some_and(matches_prefix)
        || current.get("prefix").is_some_and(|p| !matches_prefix(p))
        || current.str_field("dir") != Ok(dir.as_str())
        || current.str_field("install_manifest") != Ok(format!("{dir}/install-manifest.json").as_str())
        || ["version", "tag", "slot_id", "dir"].iter().any(|field| current.get(field) != manifest.get(field))
    {
        return Err(Error::other("Writer does not belong to the selected installation."));
    }
    Ok(())
}

#[cfg(windows)]
impl Selection {
    fn image(role: &str) -> Option<&'static str> {
        Some(match role {
            "service" => "myrmeon-trading-service.exe",
            "journal" => "myrmeon-journal.exe",
            "worker" => "myrmeon-strategy-worker.exe",
            "venue" => "myrmeon-sim-venue.exe",
            "reader" => "myrmeon-reader.exe",
            name if name.starts_with("reader_") => "myrmeon-reader.exe",
            _ => return None,
        })
    }

    fn previous_slot(&self, old_bin: &Path) -> Option<()> {
        let prefix = self.bin.parent()?.parent()?.parent()?;
        let root = old_bin.parent()?;
        if old_bin.file_name()? != "bin" || root.parent()? != prefix.join("versions") {
            return None;
        }
        let (_, history, _) = record(&prefix.join("history.json"), "myrmeon-install-history/1").ok()?;
        let saved_prefix = Path::new(history.str_field("prefix").ok()?);
        if !saved_prefix.is_absolute() || saved_prefix.canonicalize().ok()? != prefix {
            return None;
        }
        let dir = format!("versions/{}", root.file_name()?.to_str()?);
        let mut entries = history.get("entries")?.as_array()?.iter()
            .filter(|entry| entry.str_field("dir") == Ok(dir.as_str()));
        let entry = entries.next()?;
        if entries.next().is_some() {
            return None;
        }
        let (_, manifest, hash) = record(&root.join("install-manifest.json"), "myrmeon-install-manifest/1").ok()?;
        check_slot(root, prefix, entry, &manifest).ok()?;
        if entry.get("install_manifest_sha256").is_some_and(|v| v.as_str() != Some(hash.hex().as_str())) {
            return None;
        }
        Some(())
    }

    // Preserve the original account documents. Only an intact, single-slot
    // PAPER plan can be routed to the same roles in the selected build.
    fn bind(&self, path: &Path, config: &mut crate::supervisor::SupervisorConfig) -> Option<()> {
        let mut original = None;
        let mut programs = Vec::new();
        for (role, spec) in &config.components {
            let name = Self::image(role)?;
            let program = &spec.program;
            if !program.is_absolute() || program.file_name()? != name {
                return None;
            }
            let bin = program.parent()?.canonicalize().ok()?;
            if program.canonicalize().ok()? != bin.join(name)
                || original.as_ref().is_some_and(|prior| prior != &bin)
            {
                return None;
            }
            original = Some(bin);
            let target = self.bin.join(name);
            if target.canonicalize().ok()? != target {
                return None;
            }
            programs.push(target);
        }
        let old = original?;
        if old == self.bin {
            return Some(());
        }
        let work = &config.work_dir;
        if config.mode != myrmeon_core::ids::Mode::Paper || !config.product_lane
            || !config.scenario.is_empty() || !work.is_absolute()
            || path.canonicalize().ok()? != work.join("supervisor.json").canonicalize().ok()?
            || config.report_path != work.join("supervisor-report.json")
            || config.boot_file != work.join("boot")
            || config.components.iter().any(|(role, spec)| {
                spec.config != work.join(format!("{role}.json"))
                    || spec.log != work.join(format!("{role}.log"))
            })
        {
            return None;
        }
        self.previous_slot(&old)?;
        let service = crate::jsonutil::load(&config.components.get("service")?.config).ok()?;
        let scope = service.get("domain")?;
        if service.str_field("mode").ok()? != "PAPER"
            || service.str_field("bind").ok()? != config.control_addr
            || service.str_field("token").ok()? != config.token
            || service.str_field("control_token").ok()? != config.control_token
            || Path::new(service.str_field("boot_file").ok()?) != config.boot_file
            || config.scope != format!("{}-{}", scope.str_field("venue").ok()?, scope.str_field("instrument").ok()?)
        {
            return None;
        }
        for (spec, program) in config.components.values_mut().zip(programs) {
            spec.program = program;
        }
        Some(())
    }
}

/// Reject mixed plans before starting the first child. Live uses its existing
/// approved recovery copy and never takes the PAPER rebinding path.
#[cfg(windows)]
pub(crate) fn bind_components(path: &Path, mut config: crate::supervisor::SupervisorConfig)
    -> myrmeon_core::error::Result<crate::supervisor::SupervisorConfig>
{
    if let Some(selected) = SELECTED.get() {
        selected.bind(path, &mut config).ok_or(
            myrmeon_core::error::EconError::Unsupported("INSTALL_COMPONENT_SELECTION_DIFFERS"))?;
    }
    Ok(config)
}

#[cfg(all(test, windows))]
#[path = "installed_selection_tests.rs"]
mod tests;
