//! Windows desktop selection. The installer commits by replacing current.json.
use serde_json::Value;
use std::env;
use std::fs::{self, File};
use std::io::{self, Error, ErrorKind, Read};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static PROGRAM: OnceLock<PathBuf> = OnceLock::new();

pub(super) fn program() -> Option<&'static Path> {
    PROGRAM.get().map(PathBuf::as_path)
}

pub(super) fn pin() -> io::Result<Option<File>> {
    let exe = env::current_exe()?;
    let root = env::var_os("MYRMEON_DESKTOP_ROOT").map(PathBuf::from);
    let script = env::var_os("MYRMEON_DESKTOP_BRIDGE").map(PathBuf::from);
    let Some((handle, path)) = pin_for(&exe, root.as_deref(), script.as_deref())? else {
        return Ok(None);
    };
    PROGRAM.set(path).map_err(|_| Error::other("Desktop already initialized."))?;
    Ok(Some(handle))
}

fn installed_root(exe: &Path) -> Option<&Path> {
    let desktop = exe.parent()?;
    let root = desktop.parent()?;
    (desktop.file_name()?.eq_ignore_ascii_case("desktop")
        && root.parent()?.file_name()?.eq_ignore_ascii_case("versions"))
        .then_some(root)
}

fn check_pending(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
        Ok(_) => Err(Error::other("Installation selection is pending.")),
    }
}

fn record(path: &Path, schema: &str) -> io::Result<(File, Value)> {
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    let mut file = File::options()
        .read(true)
        .share_mode(1) // FILE_SHARE_READ only. No write, delete, rename or replace.
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|e| Error::other(format!("Cannot open {} ({e}).", path.display())))?;
    let info = file.metadata()?;
    if !info.is_file() || info.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(Error::other("Invalid installation metadata file."));
    }
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    let value: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))?;
    if value["schema"] != schema {
        return Err(Error::other("Unexpected installation schema."));
    }
    Ok((file, value))
}

fn same_path(path: &Path, expected: &Path) -> bool {
    path.is_absolute() && path.canonicalize().is_ok_and(|p| p == expected)
}

fn pin_for(
    exe: &Path,
    root: Option<&Path>,
    script: Option<&Path>,
) -> io::Result<Option<(File, PathBuf)>> {
    let physical = exe.canonicalize()?;
    let (program, actual) = match (installed_root(exe), installed_root(&physical)) {
        (None, None) => return Ok(None), // Developer checkout or independent operator.
        (Some(program), Some(actual))
            if program.file_name() == actual.file_name() && same_path(program, actual) =>
        {
            (program, actual)
        }
        _ => return Err(Error::other("Unexpected desktop installation path.")),
    };
    let bridge = actual.join("desktop/bridge/workbench_bridge.py");
    if !bridge.is_file()
        || !same_path(&bridge, &bridge)
        || root.is_some_and(|p| !same_path(p, actual))
        || script.is_some_and(|p| !same_path(p, &bridge))
    {
        return Err(Error::other("Desktop executable, root and bridge must match."));
    }

    let prefix = actual.parent().and_then(Path::parent)
        .ok_or_else(|| Error::other("Missing installation prefix."))?;
    let pending = prefix.join("selection.pending.json");
    check_pending(&pending)?;
    let (handle, current) = record(&prefix.join("current.json"), "myrmeon-install-current/1")?;
    let (_, manifest) = record(&actual.join("install-manifest.json"), "myrmeon-install-manifest/1")?;
    let matches_prefix = |v: &Value| v.as_str().is_some_and(|p| same_path(Path::new(p), prefix));
    if !matches_prefix(&manifest["prefix"])
        || current.get("prefix").is_some_and(|p| !matches_prefix(p))
    {
        return Err(Error::other("Wrong installation prefix."));
    }

    // Mirror Assert-SlotIdentity, including older directories without a generation.
    let version = current["version"].as_str().unwrap_or_default();
    let tag = current["tag"].as_str().unwrap_or_default();
    for token in [version, tag] {
        if !token.starts_with(|c: char| c.is_ascii_alphanumeric())
            || token.ends_with('.')
            || !token.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return Err(Error::other("Invalid installation version or tag."));
        }
    }
    let mut name = version.to_owned();
    if !tag.eq_ignore_ascii_case("default") {
        name.push_str(&format!("-{tag}"));
    }
    if current.get("slot_id").is_some() || manifest.get("slot_id").is_some() {
        let slot = current["slot_id"].as_str().unwrap_or_default();
        if slot.len() != 32 || !slot.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Err(Error::other("Invalid installation generation."));
        }
        name.push_str(&format!("-g{slot}"));
    }
    let dir = format!("versions/{name}");
    if actual.file_name() != Some(name.as_ref())
        || current["dir"] != dir
        || current["install_manifest"] != format!("{dir}/install-manifest.json")
        || ["dir", "version", "tag", "slot_id"].iter().any(|k| current.get(*k) != manifest.get(*k))
    {
        return Err(Error::other("This desktop is no longer the selected build."));
    }
    check_pending(&pending)?;
    Ok(Some((handle, program.to_owned())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Prefix(PathBuf);

    impl Prefix {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = env::temp_dir().join(format!(
                "myrmeon-window-{}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn install(&self, generation: Option<&str>) -> PathBuf {
            let mut fields = json!({"version":"2.5.0", "tag":"demo"});
            let mut dir = String::from("versions/2.5.0-demo");
            if let Some(slot) = generation {
                fields["slot_id"] = json!(slot);
                dir.push_str(&format!("-g{slot}"));
            }
            fields["dir"] = json!(dir);
            let root = self.0.join(&dir);
            let exe = root.join("desktop/Myrmeon.exe");
            fs::create_dir_all(root.join("desktop/bridge")).unwrap();
            fs::write(&exe, []).unwrap();
            fs::write(root.join("desktop/bridge/workbench_bridge.py"), []).unwrap();
            let mut manifest = fields.clone();
            manifest["schema"] = json!("myrmeon-install-manifest/1");
            manifest["prefix"] = json!(self.0);
            fs::write(root.join("install-manifest.json"), manifest.to_string()).unwrap();
            fields["schema"] = json!("myrmeon-install-current/1");
            fields["install_manifest"] = json!(format!("{dir}/install-manifest.json"));
            fs::write(self.0.join("current.json"), format!("\u{feff}{fields}")).unwrap();
            exe
        }
    }

    impl Drop for Prefix {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn window_blocks_installer_replace_and_move_until_drop() {
        let prefix = Prefix::new();
        let exe = prefix.install(Some(&"a".repeat(32)));
        let current = prefix.0.join("current.json");
        let next = prefix.0.join("next.json");
        fs::write(&next, "replacement").unwrap();
        let original = fs::read(&current).unwrap();
        let pin = pin_for(&exe, None, None).unwrap().unwrap();
        let replace = || {
            Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command",
                    "$ErrorActionPreference = 'Stop'; [IO.File]::Replace($env:MQ_NEXT, $env:MQ_CURRENT, [NullString]::Value)"])
                .env("MQ_NEXT", &next)
                .env("MQ_CURRENT", &current)
                .output()
                .unwrap()
        };
        assert!(pin_for(&exe, None, None).unwrap().is_some());
        fs::write(prefix.0.join("selection.pending.json"), []).unwrap();
        assert!(pin_for(&exe, None, None).is_err());
        assert!(!replace().status.success());
        assert!(fs::rename(&current, prefix.0.join("old.json")).is_err());
        assert!(fs::rename(&next, &current).is_err());
        assert!(File::options().write(true).open(&current).is_err());
        assert_eq!(fs::read(&current).unwrap(), original);
        drop(pin);
        let result = replace();
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        assert_eq!(fs::read(&current).unwrap(), b"replacement");
    }

    #[test]
    fn stale_generation_and_mixed_launcher_paths_are_refused() {
        let prefix = Prefix::new();
        let old = prefix.install(Some(&"a".repeat(32)));
        let new = prefix.install(Some(&"b".repeat(32)));
        let stale = installed_root(&old).unwrap();
        let root = installed_root(&new).unwrap();
        let script = root.join("desktop/bridge/workbench_bridge.py");
        let other = stale.join("desktop/bridge/workbench_bridge.py");
        assert!(pin_for(&old, None, None).is_err());
        assert!(pin_for(&old, Some(root), Some(&script)).is_err());
        assert!(pin_for(&new, Some(stale), None).is_err());
        assert!(pin_for(&new, None, Some(&other)).is_err());
        assert!(pin_for(&new, Some(root), Some(&script)).unwrap().is_some());
        fs::remove_file(script).unwrap();
        assert!(pin_for(&new, None, None).is_err());
    }

    #[test]
    fn legacy_install_requires_matching_metadata() {
        let prefix = Prefix::new();
        let exe = prefix.install(None);
        assert!(pin_for(&exe, None, None).unwrap().is_some());
        let current = prefix.0.join("current.json");
        let manifest = installed_root(&exe).unwrap().join("install-manifest.json");
        for path in [current, manifest] {
            let text = fs::read_to_string(&path).unwrap();
            let original: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap();
            fs::remove_file(&path).unwrap();
            assert!(pin_for(&exe, None, None).is_err());
            fs::write(&path, "{").unwrap();
            assert!(pin_for(&exe, None, None).is_err());
            for key in ["schema", "dir", "install_manifest", "version", "tag", "prefix"] {
                if original.get(key).is_none() {
                    continue;
                }
                let mut edited = original.clone();
                edited[key] = json!("wrong");
                fs::write(&path, edited.to_string()).unwrap();
                assert!(pin_for(&exe, None, None).is_err(), "{key}");
            }
            fs::write(&path, text).unwrap();
        }
    }

    #[test]
    fn non_versioned_developer_and_operator_layouts_keep_their_launcher() {
        let prefix = Prefix::new();
        for path in ["target/debug/app.exe", "operator/program/desktop/Myrmeon.exe"] {
            let exe = prefix.0.join(path);
            fs::create_dir_all(exe.parent().unwrap()).unwrap();
            fs::write(&exe, []).unwrap();
            assert!(pin_for(&exe, Some(&prefix.0), None).unwrap().is_none());
        }
    }
}
