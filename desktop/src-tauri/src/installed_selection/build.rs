//! Read-only About evidence. Do not dispatch through, or launch, another slot.
use super::*;
use serde_json::{Map, json};
use std::io::{Seek, SeekFrom};
use windows_sys::Win32::Security::Cryptography::{BCRYPT_SHA256_ALG_HANDLE, BCryptHash};

const EXE: &str = "desktop/Myrmeon.exe";
const VERSION: &str = env!("CARGO_PKG_VERSION");

pub(super) fn digest(mut file: File) -> Option<String> {
    // Bound memory even when local metadata is damaged.
    const MAX: u64 = 128 << 20;
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX {
        return None;
    }
    let mut hash = [0u8; 32];
    // SAFETY: Both buffers are live for the call, with the specified lengths.
    // The Windows SHA-256 algorithm pseudo-handle needs no lifetime management.
    let status = unsafe {
        BCryptHash(
            BCRYPT_SHA256_ALG_HANDLE,
            std::ptr::null(),
            0,
            bytes.as_ptr(),
            bytes.len() as u32,
            hash.as_mut_ptr(),
            hash.len() as u32,
        )
    };
    (status >= 0).then(|| hash.iter().map(|b| format!("{b:02x}")).collect())
}

fn matches_file(manifest: &Value, name: &str, hash: &str) -> bool {
    let Some(files) = manifest["files"].as_array() else {
        return false;
    };
    let mut rows = files.iter().filter(|row| {
        row["path"]
            .as_str()
            .is_some_and(|p| p.eq_ignore_ascii_case(name))
    });
    rows.next()
        .is_some_and(|row| row["path"] == name && row["sha256"] == hash)
        && rows.next().is_none()
}

// This is a digest of the local manifest. An unpacked tree cannot prove a ZIP hash.
fn package_manifest(root: &Path, exe: &str) -> Option<String> {
    let (file, package) = record(
        &root.join("PACKAGE-MANIFEST.json"),
        "myrmeon-package-manifest/1",
    )
    .ok()?;
    let (release_file, release) = record(
        &root.join("RELEASE-MANIFEST.json"),
        "myrmeon-release-manifest/2",
    )
    .ok()?;
    if package["product"] != "Myrmeon"
        || release["version"] != VERSION
        || !matches_file(&package, EXE, exe)
        || !matches_file(&package, "RELEASE-MANIFEST.json", &digest(release_file)?)
    {
        return None;
    }
    for name in [
        "desktop/bridge/workbench_bridge.py",
        "bin/myrmeon-trading-service.exe",
    ] {
        let path = root.join(name);
        if !same_path(&path, &path)
            || !matches_file(&package, name, &digest(plain_file(&path).ok()?)?)
        {
            return None;
        }
    }
    digest(file)
}

fn installed_zip(root: &Path, prefix: &Path, exe: &str, package: &str) -> Option<String> {
    let (file, manifest) = record(
        &root.join("install-manifest.json"),
        "myrmeon-install-manifest/1",
    )
    .ok()?;
    let (_, history) = record(&prefix.join("history.json"), "myrmeon-install-history/1").ok()?;
    let zip = manifest["source"]["sha256"].as_str()?;
    let mut entries = history["entries"]
        .as_array()?
        .iter()
        .filter(|row| row["dir"] == manifest["dir"]);
    let entry = entries.next()?;
    if entries.next().is_some()
        || entry["retained"] == true
        || !same_path(Path::new(history["prefix"].as_str()?), prefix)
        || manifest["version"] != VERSION
        || manifest["source"]["kind"] != "zip"
        || entry["package_kind"] != "zip"
        || entry["package_sha256"] != zip
        || zip.len() != 64
        || !zip.bytes().all(|b| b.is_ascii_hexdigit())
        || ["version", "tag", "slot_id"]
            .iter()
            .any(|k| entry.get(*k) != manifest.get(*k))
        || entry["install_manifest"]
            != format!("{}/install-manifest.json", manifest["dir"].as_str()?)
        || entry["install_manifest_sha256"] != digest(file)?
        || !matches_file(&manifest, EXE, exe)
        || !matches_file(&manifest, "PACKAGE-MANIFEST.json", package)
    {
        return None;
    }
    Some(zip.to_owned())
}

pub(crate) fn build_info() -> Option<Map<String, Value>> {
    let exe = env::current_exe().ok()?.canonicalize().ok()?;
    Some(describe(&exe))
}

pub(super) fn describe(exe: &Path) -> Map<String, Value> {
    let mut result = Map::new();
    let hash = plain_file(exe).ok().and_then(digest);
    result.insert("exe_sha256".into(), json!(hash));
    let Some(root) = exe.parent().and_then(Path::parent) else {
        return result;
    };
    if exe != root.join(EXE) {
        return result;
    }
    let package = hash.as_deref().and_then(|h| package_manifest(root, h));
    result.insert("manifest_sha256".into(), json!(package));
    let Some(root) = installed_root(exe) else {
        result.insert("selection".into(), json!("standalone"));
        return result;
    };
    let Some(prefix) = root.parent().and_then(Path::parent) else {
        return result;
    };
    let marker = prefix.join("selection.pending.json");
    // pin() keeps current.json locked while this process runs. Verify again so
    // pending or damaged metadata can never supply a selected version.
    if let Ok((_file, manifest)) = record(
        &root.join("install-manifest.json"),
        "myrmeon-install-manifest/1",
    ) && let Ok(Some((_pin, _))) = pin_for(exe, None, None)
    {
        let zip = hash
            .zip(package)
            .and_then(|(h, p)| installed_zip(root, prefix, &h, &p));
        if check_pending(&marker).is_ok() {
            result.insert("selected".into(), manifest["version"].clone());
            result.insert(
                "selection".into(),
                json!(if manifest["version"] == VERSION {
                    "current"
                } else {
                    "mismatch"
                }),
            );
            result.insert("zip_sha256".into(), json!(zip));
            return result;
        }
    }
    if fs::symlink_metadata(marker).is_ok() {
        result.insert("selection".into(), json!("pending"));
    }
    result
}
