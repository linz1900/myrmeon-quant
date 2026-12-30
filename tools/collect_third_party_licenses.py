#!/usr/bin/env python3
"""Collect and verify the third-party licence bundle shipped with Myrmeon Quant.

The reviewed inventory lives in ``release/third-party-manifest.json`` (generated once
from the dependency locks and reviewed like source). This tool turns that inventory into
the redistributable ``third-party/`` directory:

* upstream license/NOTICE files copied from the local Cargo registry and the installed
  frontend ``node_modules`` (each file's SHA-256 is verified against the manifest),
* canonical SPDX texts (``release/third-party-canonical/``) for components whose crates
  ship no licence file of their own,
* a per-component ``ATTRIBUTION.txt`` with the identity/obligation record,
* ``third-party/LICENSES-INDEX.json`` with every file hash, and
* ``third-party/python/PYTHON-DEPENDENCIES.md`` for packages the user installs.

``--check`` verifies the existing bundle offline. Packaging and smoke recheck the staged hashes.

Usage:
    python tools/collect_third_party_licenses.py --root . --out third-party
    python tools/collect_third_party_licenses.py --root . --out third-party --check
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import shutil
import sys
import tomllib
from collections import Counter
from pathlib import Path



def verify_python_inventory(root: Path, manifest: dict) -> list[str]:
    """Count every pin once in its defining lock, including conditional dependencies."""
    locks = manifest.get("generated_from", {}).get("python_locks")
    if not isinstance(locks, list) or not locks or not all(isinstance(f, str) and f for f in locks):
        return ["missing or invalid Python lock list"]
    paths = {(root / f).resolve() for f in locks}
    if len(paths) != len(locks) or any(not p.is_relative_to(root.resolve()) for p in paths):
        return ["duplicate or out-of-tree Python lock"]

    def key(filename, name, version):
        return filename, re.sub(r"[-_.]+", "-", name).lower(), version

    problems = []
    expected = Counter()
    for filename in locks:
        path = root / filename
        try:
            lines = path.read_text(encoding="utf-8-sig").splitlines()
        except (OSError, UnicodeError) as exc:
            problems.append(f"cannot read Python lock {filename}: {exc}")
            continue
        for number, line in enumerate(lines, 1):
            spec = line.partition(";")[0].strip()
            if not spec or spec.startswith("#"):
                continue
            if spec.startswith("-r ") and (path.parent / spec[3:].strip()).resolve() in paths:
                continue
            pin = re.fullmatch(r"([a-zA-Z0-9_.-]+)==([a-zA-Z0-9_.+!-]+)", spec)
            if not pin:
                problems.append(f"unsupported Python lock row: {filename}:{number}")
                continue
            expected[key(filename, *pin.groups())] += 1

    actual = Counter()
    for row in manifest.get("python_entries", []):
        actual[key(row["requirements"], row["name"], row["version"])] += 1
    for origin, counts in (("lock", expected), ("manifest", actual)):
        for identity, count in counts.items():
            if count > 1:
                problems.append(f"duplicate Python {origin} row: {identity}")
    for kind, delta in (("missing", expected - actual), ("extra", actual - expected)):
        for filename, name, version in sorted(delta):
            problems.append(f"{kind} Python inventory row: {filename} {name}=={version}")
    if manifest.get("counts", {}).get("python_user_installed") != actual.total():
        problems.append("Python manifest count disagrees with inventory")
    return problems


def parse_cargo_lock(path: Path) -> set[tuple[str, str]]:
    """Returns (name, version) tuples from a Cargo.lock file."""
    entries: set[tuple[str, str]] = set()
    name = version = None
    for line in path.read_text(encoding="utf-8-sig").splitlines():
        stripped = line.strip()
        if stripped.startswith("[[package]]"):
            name = version = None
        elif stripped.startswith("name = ") and name is None:
            name = stripped.split("=", 1)[1].strip().strip('"')
        elif stripped.startswith("version = ") and version is None:
            version = stripped.split("=", 1)[1].strip().strip('"')
        if name and version:
            entries.add((name.lower(), version))
            name = version = None
    return entries


def verify_desktop_dependencies(cargo: dict, locked: list[dict], entries: list[dict]) -> list[str]:
    """Check direct, unconditional desktop runtime dependencies against their resolved versions."""
    app = next(p for p in locked if p["name"] == cargo["package"]["name"] and "source" not in p)
    direct = dict(cargo.get("dependencies", {}))
    direct.update(cargo.get("target", {}).get("cfg(windows)", {}).get("dependencies", {}))
    listed = {(e["name"], e["version"]) for e in entries if e.get("ecosystem") == "cargo-tauri-desktop"}
    problems = []
    for alias, spec in direct.items():
        options = spec if isinstance(spec, dict) else {}
        if options.get("optional") or "path" in options:
            continue
        name = options.get("package", alias)
        # Cargo includes a version in the dependency edge only when needed to disambiguate it.
        edges = [s.split() for s in app.get("dependencies", []) if s.split()[0] == name]
        versions = {p["version"] for p in locked if p["name"] == name
                    and any(len(edge) == 1 or edge[1] == p["version"] for edge in edges)}
        if len(versions) != 1:
            problems.append(f"unresolved direct desktop dependency: {name}")
            continue
        version = versions.pop()
        if (name, version) not in listed:
            problems.append(f"missing direct desktop licence: {name} {version}")
    return problems


def verify_index_entries(entries: list[dict], indexed: list[dict]) -> list[str]:
    """Match each native, desktop, frontend and binary distribution independently."""
    def identity(row):
        return (row.get("ecosystem"), row.get("name"), row.get("version"))

    remaining = {identity(row): row for row in entries}
    problems = []
    for row in indexed:
        key = identity(row)
        component = remaining.pop(key, None)
        if component is None:
            problems.append(f"unexpected or duplicate index component: {key}")
            continue
        for field in ("package_path", "license", "license_ids", "obligations", "license_text_status"):
            if row.get(field) != component.get(field):
                problems.append(f"index {field} differs from reviewed component: {key}")

        prefix = component["package_path"].removeprefix("third-party/") + "/"
        expected = {prefix + "ATTRIBUTION.txt": None}
        if component.get("license_text_status") == "canonical-text-required":
            for license_id in component["license_ids"]:
                expected[prefix + f"LICENSE-{license_id}.txt"] = None
        else:
            for source in component.get("license_files", []):
                expected[prefix + source["file"]] = source.get("sha256")
        for file in row.get("files", []):
            name = file.get("path")
            if name not in expected:
                problems.append(f"unexpected or duplicate index file for {key}: {name}")
                continue
            digest = expected.pop(name)
            if digest and file.get("sha256") != digest:
                problems.append(f"index differs from reviewed file hash: {name}")
        if expected:
            problems.append(f"index missing files for {key}: {sorted(expected)}")
    if remaining:
        problems.append(f"index missing components: {list(remaining)[:10]}")
    return problems


def verify_manifest_coverage(root: Path, manifest: dict, out: Path | None = None) -> list[str]:
    """Compare reviewed entries with locks, required desktop dependencies and the index."""
    problems = verify_python_inventory(root, manifest)
    entries = manifest.get("entries", [])
    counts = manifest.get("counts", {})
    native_lock = root / "native" / "Cargo.lock"
    desktop_lock = root / "desktop" / "src-tauri" / "Cargo.lock"
    frontend_lock = root / "desktop" / "pnpm-lock.yaml"
    desktop_toml = desktop_lock.with_name("Cargo.toml")
    for required in (native_lock, desktop_lock, desktop_toml, frontend_lock):
        if not required.is_file():
            problems.append(f"dependency file missing for coverage check: {required}")
    native = parse_cargo_lock(native_lock) if native_lock.is_file() else set()
    desktop = parse_cargo_lock(desktop_lock) if desktop_lock.is_file() else set()
    if desktop_toml.is_file() and desktop_lock.is_file():
        cargo = tomllib.loads(desktop_toml.read_text(encoding="utf-8-sig"))
        locked = tomllib.loads(desktop_lock.read_text(encoding="utf-8-sig"))["package"]
        problems.extend(verify_desktop_dependencies(cargo, locked, entries))
    pnpm_text = frontend_lock.read_text(encoding="utf-8-sig") if frontend_lock.is_file() else ""
    baseline = {
        "rust_native_linked": 293,
        "rust_tauri_linked": 214,
        "javascript_bundled": 6,
        "embedded_binaries": 1,
        "components": 514,
    }
    actual = {
        "rust_native_linked": sum(1 for e in entries if e.get("ecosystem") == "cargo-native"),
        "rust_tauri_linked": sum(1 for e in entries if e.get("ecosystem") == "cargo-tauri-desktop"),
        "javascript_bundled": sum(1 for e in entries if e.get("ecosystem") == "npm-frontend-bundle"),
        "embedded_binaries": sum(1 for e in entries if e.get("ecosystem") == "bundled-binary"),
        "components": len(entries),
    }
    for key, expected in baseline.items():
        if actual.get(key) != expected:
            problems.append(f"component coverage changed: {key} manifest={actual.get(key)} audit-baseline={expected}")
        if counts.get(key) is not None and counts.get(key) != expected:
            problems.append(f"manifest counts disagree with audit baseline: {key} {counts.get(key)} != {expected}")
    seen: set[tuple[str, str, str]] = set()
    for entry in entries:
        name = str(entry.get("name", "")).lower()
        version = str(entry.get("version", ""))
        ecosystem = str(entry.get("ecosystem") or "")
        identity = (ecosystem, name, version)
        if identity in seen:
            problems.append(f"duplicate manifest component in one ecosystem: {ecosystem} {name} {version}")
        seen.add(identity)
        if not entry.get("license_ids"):
            problems.append(f"manifest component without a license id: {name} {version}")
        if ecosystem == "cargo-native":
            if (name, version) not in native:
                problems.append(f"native component missing from native/Cargo.lock: {name} {version}")
        elif ecosystem == "cargo-tauri-desktop":
            if (name, version) not in desktop:
                problems.append(f"desktop component missing from desktop/src-tauri/Cargo.lock: {name} {version}")
        elif ecosystem == "npm-frontend-bundle":
            if f"{name}@{version}" not in pnpm_text:
                problems.append(f"JavaScript component missing from pnpm-lock.yaml: {name}@{version}")
        elif ecosystem == "bundled-binary":
            pass
        else:
            problems.append(f"unknown ecosystem in manifest: {name} {version} -> {ecosystem}")
    # Special obligations must be represented.
    names = {str(e.get("name", "")).lower() for e in entries}
    for required_name in ("parquet", "fastrlp", "cssparser", "dtoa-short", "option-ext", "selectors", "webpki-roots"):
        if required_name not in names:
            problems.append(f"required special component missing from manifest: {required_name}")
    microsoft = [e for e in entries if e.get("ecosystem") == "bundled-binary"]
    if not microsoft:
        problems.append("Microsoft WebView2Loader attribution entry missing from manifest")
    # Index (when given) must cover exactly the manifest components with matching versions.
    if out is not None:
        index_path = out / INDEX_NAME
        if not index_path.is_file():
            problems.append(f"missing {index_path}")
        else:
            index = json.loads(index_path.read_text(encoding="utf-8"))
            if index.get("counts", {}).get("python_user_installed") != len(manifest.get("python_entries", [])):
                problems.append("Python index count disagrees with inventory")
            for key, expected in actual.items():
                if index.get("counts", {}).get(key) != expected:
                    problems.append(f"index count differs from reviewed components: {key}")
            problems.extend(verify_index_entries(entries, index.get("entries", [])))
    return problems

MANIFEST_REL = "release/third-party-manifest.json"
CANONICAL_REL = "release/third-party-canonical"
BUNDLE_SCHEMA = "myrmeon-third-party-licenses/1"
INDEX_NAME = "LICENSES-INDEX.json"


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def registry_sources() -> list[Path]:
    home = Path(os.environ.get("CARGO_HOME") or (Path.home() / ".cargo"))
    roots = sorted((home / "registry" / "src").glob("*"))
    return [p for p in roots if p.is_dir()]


def registry_index(registry: list[Path]) -> dict[str, Path]:
    """One directory scan per registry root; crate directory lookup is O(1) afterwards."""
    index: dict[str, Path] = {}
    for root in registry:
        for child in root.iterdir():
            if child.is_dir():
                index.setdefault(child.name.lower(), child)
    return index


_REGISTRY_INDEX: dict[str, Path] | None = None


def find_crate_dir(registry: list[Path], name: str, version: str) -> Path | None:
    global _REGISTRY_INDEX
    if _REGISTRY_INDEX is None:
        _REGISTRY_INDEX = registry_index(registry)
    return _REGISTRY_INDEX.get(f"{name}-{version}".lower())

def resolve_node_package(node_modules: Path, name: str, version: str) -> Path | None:
    """Resolve a package in a flat or pnpm-style node_modules layout."""
    direct = node_modules / name
    if direct.is_dir():
        return direct
    mangled = name.replace("/", "+") + "@" + version
    pnpm_store = node_modules / ".pnpm"
    if pnpm_store.is_dir():
        for child in pnpm_store.iterdir():
            if not child.is_dir():
                continue
            if child.name == mangled or child.name.startswith(mangled + "_"):
                candidate = child / "node_modules" / name
                if candidate.is_dir():
                    return candidate
    return None


def find_file(directory: Path, name: str) -> Path | None:
    direct = directory / name
    if direct.is_file():
        return direct
    lower = name.lower()
    for child in directory.iterdir():
        if child.is_file() and child.name.lower() == lower:
            return child
    return None


def copy_file(source: Path, destination: Path, expected_sha256: str | None) -> dict:
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, destination)
    digest = sha256_file(destination)
    if expected_sha256 and digest != expected_sha256.lower():
        raise SystemExit(f"hash mismatch for {source}: {digest} != {expected_sha256}")
    return {"path": destination, "sha256": digest, "bytes": destination.stat().st_size}


def attribution_text(entry: dict) -> str:
    lines = [
        f"Component: {entry['name']} {entry['version']}",
        f"Ecosystem: {entry.get('ecosystem', '')}",
        f"License: {entry.get('license', '')}",
    ]
    if entry.get("copyright"):
        lines.append(f"Copyright: {entry['copyright']}")
    if entry.get("authors"):
        lines.append("Authors: " + "; ".join(entry["authors"]))
    if entry.get("repository"):
        lines.append(f"Source: {entry['repository']}")
    if entry.get("source"):
        lines.append(f"Package: {entry['source']}")
    lines.append("")
    lines.append("This component is redistributed inside the Myrmeon Quant Windows x64 package.")
    lines.append("This directory contains the component license. See the top-level LICENSE for Myrmeon terms.")
    return "\n".join(lines) + "\n"


def build(root: Path, out: Path, node_modules: Path | None, registry: list[Path]) -> dict:
    manifest_path = root / MANIFEST_REL
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    problems = verify_python_inventory(root, manifest)
    if problems:
        raise SystemExit("Python inventory check failed:\n  " + "\n  ".join(problems))
    canonical_dir = root / CANONICAL_REL
    if out.exists():
        shutil.rmtree(out)
    out.mkdir(parents=True, exist_ok=True)

    entries_out = []
    for entry in manifest["entries"]:
        rel_package_path = entry["package_path"]
        if not rel_package_path.startswith("third-party/"):
            raise SystemExit(f"unexpected package_path: {rel_package_path}")
        package_dir = out / rel_package_path[len("third-party/"):]
        package_dir.mkdir(parents=True, exist_ok=True)
        files = []
        ecosystem = entry.get("ecosystem", "")
        status = entry.get("license_text_status", "")
        if status == "canonical-text-required":
            ids = entry.get("license_ids") or []
            for license_id in ids:
                if ecosystem == "bundled-binary" and license_id == "BSD-3-Clause":
                    canonical = canonical_dir / "BSD-3-Clause-Microsoft-WebView2Loader.txt"
                else:
                    canonical = canonical_dir / f"{license_id}.txt"
                if not canonical.is_file():
                    raise SystemExit(f"missing canonical text {canonical} for {entry['name']}")
                info = copy_file(canonical, package_dir / f"LICENSE-{license_id}.txt", None)
                files.append(info)
        else:
            listed = entry.get("license_files") or []
            if not listed:
                raise SystemExit(f"no license files recorded for {entry['name']} {entry['version']}")
            if ecosystem.startswith("cargo"):
                crate_dir = find_crate_dir(registry, entry["name"], entry["version"])
                if crate_dir is None:
                    raise SystemExit(f"crate source missing: {entry['name']} {entry['version']}")
                source_dir = crate_dir
            elif ecosystem == "npm-frontend-bundle":
                if node_modules is None or not node_modules.is_dir():
                    raise SystemExit("--node-modules is required for bundled JavaScript components")
                source_dir = resolve_node_package(node_modules, entry["name"], entry["version"])
                if source_dir is None:
                    raise SystemExit(f"node package missing: {entry['name']}@{entry['version']}")
            else:
                raise SystemExit(f"unsupported ecosystem {ecosystem}")
            for row in listed:
                source = find_file(source_dir, row["file"])
                if source is None:
                    raise SystemExit(f"license file missing: {source_dir / row['file']}")
                info = copy_file(source, package_dir / row["file"], row.get("sha256"))
                files.append(info)
        (package_dir / "ATTRIBUTION.txt").write_text(attribution_text(entry), encoding="utf-8", newline="\r\n")
        files.append({"path": package_dir / "ATTRIBUTION.txt",
                      "sha256": sha256_file(package_dir / "ATTRIBUTION.txt"),
                      "bytes": (package_dir / "ATTRIBUTION.txt").stat().st_size})
        entries_out.append({
            "name": entry["name"],
            "version": entry["version"],
            "ecosystem": ecosystem,
            "license": entry.get("license", ""),
            "license_ids": entry.get("license_ids", []),
            "tier": entry.get("tier", ""),
            "obligations": entry.get("obligations", []),
            "license_text_status": status,
            "package_path": rel_package_path,
            "files": [{"path": info["path"].relative_to(out).as_posix(),
                       "sha256": info["sha256"], "bytes": info["bytes"]} for info in files],
        })

    # Python packages are installed by the user and are not redistributed.
    python_lines = [
        "# Python dependencies (installed separately by the user)",
        "",
        "The following pinned Python packages are installed with `pip` from their official",
        "distributions into the user's virtual environment. They are **not** included in this",
        "package. Each project publishes its own licence. Counts and versions come from",
        "`mcp/requirements.lock.txt`.",
        "",
        "| Package | Version | License | Requirements |",
        "| --- | --- | --- | --- |",
    ]
    for package in manifest.get("python_entries", []):
        python_lines.append(
            f"| {package.get('name','')} | {package.get('version','')} | "
            f"{package.get('license','')} | {package.get('requirements','')} |")
    python_dir = out / "python"
    python_dir.mkdir(parents=True, exist_ok=True)
    (python_dir / "PYTHON-DEPENDENCIES.md").write_text("\n".join(python_lines) + "\n", encoding="utf-8", newline="\r\n")

    index_entries = []
    for entry in entries_out:
        index_entries.append({
            "name": entry["name"],
            "version": entry["version"],
            "ecosystem": entry["ecosystem"],
            "license": entry["license"],
            "license_ids": entry["license_ids"],
            "obligations": entry["obligations"],
            "package_path": entry["package_path"],
            "license_text_status": entry["license_text_status"],
            "files": [{"path": row["path"], "sha256": row["sha256"], "bytes": row["bytes"]}
                      for row in entry["files"]],
        })
    canonical_files = []
    for canonical in sorted(canonical_dir.glob("*.txt")):
        destination = out / "canonical" / canonical.name
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(canonical, destination)
        canonical_files.append({"path": destination.relative_to(out).as_posix(),
                                "sha256": sha256_file(destination),
                                "bytes": destination.stat().st_size})
    python_file = python_dir / "PYTHON-DEPENDENCIES.md"
    canonical_files.append({"path": python_file.relative_to(out).as_posix(),
                            "sha256": sha256_file(python_file),
                            "bytes": python_file.stat().st_size})

    index = {
        "schema": BUNDLE_SCHEMA,
        "manifest_sha256": sha256_file(manifest_path),
        "counts": {
            "components": len(index_entries),
            "rust_native_linked": sum(1 for e in index_entries if e["ecosystem"] == "cargo-native"),
            "rust_tauri_linked": sum(1 for e in index_entries if e["ecosystem"] == "cargo-tauri-desktop"),
            "javascript_bundled": sum(1 for e in index_entries if e["ecosystem"] == "npm-frontend-bundle"),
            "embedded_binaries": sum(1 for e in index_entries if e["ecosystem"] == "bundled-binary"),
            "python_user_installed": len(manifest.get("python_entries", [])),
            "license_files": sum(len(e["files"]) for e in index_entries) + len(canonical_files),
        },
        "special_components": {
            "apache_notice_retention": "rust-native/parquet-60.2.0/NOTICE.txt",
            "mpl_2_0_set": ["fastrlp", "cssparser", "dtoa-short", "option-ext", "selectors"],
            "microsoft_webview2loader": "microsoft-webview2/",
            "cdla_permissive_2_0": ["webpki-roots"],
        },
        "entries": index_entries,
        "canonical_files": canonical_files,
    }
    (out / INDEX_NAME).write_text(json.dumps(index, indent=1, ensure_ascii=False) + "\n", encoding="utf-8", newline="\r\n")
    (out / "README.md").write_text(
        "# Third-party licence bundle\n\n"
        "Generated by `tools/collect_third_party_licenses.py` from\n"
        "`release/third-party-manifest.json`; every file hash is recorded in\n"
        "`LICENSES-INDEX.json`. Components whose crates ship no licence file use the canonical\n"
        "SPDX texts under `canonical/`; components installed separately by the user are listed\n"
        "in `python/PYTHON-DEPENDENCIES.md` and are not redistributed.\n",
        encoding="utf-8", newline="\r\n")
    coverage = verify_manifest_coverage(root, manifest, out)
    if coverage:
        raise SystemExit('component coverage check failed:\n  ' + '\n  '.join(coverage))
    return index


def check(root: Path, out: Path) -> list[str]:
    problems: list[str] = []
    index_path = out / INDEX_NAME
    if not index_path.is_file():
        return [f"missing {index_path}"]
    index = json.loads(index_path.read_text(encoding="utf-8"))
    if index.get("schema") != BUNDLE_SCHEMA:
        problems.append(f"unexpected schema {index.get('schema')}")
    manifest_path = root / MANIFEST_REL
    if not manifest_path.is_file():
        problems.append(f"missing {manifest_path}")
    else:
        expected = sha256_file(manifest_path)
        if index.get("manifest_sha256") != expected:
            problems.append("LICENSES-INDEX.json does not match the reviewed manifest")
    rows = []
    for entry in index.get("entries", []):
        for row in entry.get("files", []):
            rows.append(row)
    rows.extend(index.get("canonical_files", []))
    for row in rows:
        target = out / row["path"]
        if not target.is_file():
            problems.append(f"missing license file: {row['path']}")
            continue
        if sha256_file(target) != row["sha256"]:
            problems.append(f"license file hash mismatch: {row['path']}")
    for special in index.get("special_components", {}).values():
        if isinstance(special, str) and "/" in special:
            target = out / special
            if special.endswith("/"):
                if not target.is_dir():
                    problems.append(f"missing special component directory: {special}")
            elif not target.is_file():
                problems.append(f"missing special component material: {special}")
    if not (out / "microsoft-webview2" / "ATTRIBUTION.txt").is_file():
        problems.append("missing Microsoft WebView2Loader attribution")
    manifest_path = root / MANIFEST_REL
    if manifest_path.is_file():
        problems.extend(verify_manifest_coverage(root, json.loads(manifest_path.read_text(encoding="utf-8")), out))
    return problems


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", default=str(Path(__file__).resolve().parents[1]))
    parser.add_argument("--out", default=None)
    parser.add_argument("--node-modules", default=None)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    root = Path(args.root).resolve()
    out = Path(args.out) if args.out else root / "third-party"
    out = out if out.is_absolute() else root / out
    if args.check:
        problems = check(root, out)
        if problems:
            for problem in problems:
                print(f"FAIL: {problem}")
            return 1
        print(f"third-party licence bundle: PASS ({out})")
        return 0
    node_modules = Path(args.node_modules) if args.node_modules else root / "desktop" / "node_modules"
    index = build(root, out, node_modules, registry_sources())
    print(f"third-party bundle written to {out}")
    print(json.dumps(index["counts"], indent=2))
    problems = check(root, out)
    if problems:
        for problem in problems:
            print(f"FAIL: {problem}")
        return 1
    print("self-check: PASS")
    return 0


if __name__ == "__main__":
    sys.exit(main())
