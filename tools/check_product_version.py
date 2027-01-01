"""Validate the product identity used for the native build, desktop, MCP and ZIP."""
import json
from pathlib import Path
import re
import sys
import tomllib

root = Path(__file__).resolve().parents[1]


def read(path):
    return (root / path).read_text(encoding="utf-8-sig")


def toml(path):
    return tomllib.loads(read(path))


def check(expected=None):
    version = toml("native/Cargo.toml")["workspace"]["package"]["version"]
    if not re.fullmatch(r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}(?:-rc\.[1-9][0-9]*)?", version):
        raise SystemExit(f"Use a single major.minor.patch or major.minor.patch-rc.N product version, got {version!r}")
    entries = {path: json.loads(read(path))["version"] for path in (
        "desktop/package.json", "desktop/src-tauri/tauri.conf.json")}
    entries["desktop/src-tauri/Cargo.toml"] = toml("desktop/src-tauri/Cargo.toml")["package"]["version"]
    if expected is not None:
        entries["build record"] = expected
    for path, names in [
        ("native/Cargo.lock", ("myrmeon-core", "myrmeon-platform", "myrmeon-runtime")),
        ("desktop/src-tauri/Cargo.lock", ("app",)),
    ]:
        packages = toml(path)["package"]
        for name in names:
            entries[f"{path} {name}"] = next((p["version"] for p in packages
                                              if p["name"] == name and "source" not in p), None)
    for path, pattern in [
        ("mcp/myrmeon_mcp_server.py", r'^MCP_SERVER_VERSION\s*=\s*"([^"]+)"'),
        ("mcp/myrmeon_mcp_session.py", r'^REVISION\s*=\s*"([^"]+)"'),
        ("mcp/myrmeon_mcp_session.py", r'identity\s*=\s*dict\(version="([^"]+)"'),
    ]:
        matches = re.findall(pattern, read(path), re.M)
        entries[f"{path} {pattern}"] = matches[0] if len(matches) == 1 else matches
    errors = [f"{name} has {v!r}" for name, v in entries.items() if v != version]
    if errors:
        raise SystemExit(f"Expected {version}\n" + "\n".join(errors))
    print(f"v{version}  Myrmeon-{version}-windows-x86_64.zip")


if __name__ == "__main__":
    check(*sys.argv[1:])
