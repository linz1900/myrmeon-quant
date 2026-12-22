#!/usr/bin/env python3
"""Build and package Myrmeon local stdio/Paper tools using a native Linux toolchain."""
import argparse
import gzip
import hashlib
import json
import os
import platform
import re
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib

BINS = ("myrmeon-control", "myrmeon-journal", "myrmeon-reader", "myrmeon-replay", "myrmeon-paper-exit", "myrmeon-sim-venue",
        "myrmeon-strategy-worker", "myrmeon-supervisor", "myrmeon-trading-service")
EXAMPLES = ("list_components", "validate_strategy_manifest")

def sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()

def run(args, cwd):
    return subprocess.check_output(args, cwd=cwd, text=True)

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, default=Path(__file__).resolve().parents[1])
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--source-commit", help="Git commit of a source archive")
    parser.add_argument("--source-tree", help="Git tree of a source archive")
    parser.add_argument("--candle-cpu", action="store_true")
    parser.add_argument("--polymarket-native", action="store_true",
                        help="include the controlled Polymarket execution adapter")
    args = parser.parse_args()
    if sys.platform != "linux" or platform.machine() != "x86_64":
        parser.error("this package targets native Linux x86_64")
    source = args.source.resolve()
    native = source / "native"
    product_version = tomllib.loads((native / "Cargo.toml").read_text())["workspace"]["package"]["version"]
    def lineage_id(value, expression):
        if value is None and (source/".git").exists():
            value = run(["git", "rev-parse", expression], source).strip()
        if value is not None and not re.fullmatch("[0-9a-f]{40,64}", value):
            parser.error(f"invalid Git object ID for {expression}")
        return value
    lineage = {"source_commit": lineage_id(args.source_commit, "HEAD"),
               "source_tree": lineage_id(args.source_tree, "HEAD^{tree}"),
               "productization_base": "672dfb52de68edc8b6897d4aaf66c1e5b300f008"}
    output = args.out.resolve()
    output.parent.mkdir(parents=True, exist_ok=True)
    target = "x86_64-unknown-linux-gnu"
    rust = run(["rustc", "-vV"], native)
    if "host: " + target not in rust:
        parser.error("the native Linux GNU x86_64 rustc is required")
    selected = ["myrmeon-core/candle", "myrmeon-runtime/candle"] if args.candle_cpu else []
    if args.polymarket_native:
        selected.append("myrmeon-runtime/polymarket-native")
    features = ["--features", ",".join(selected)] if selected else []
    subprocess.run(["cargo", "build", "--release", "--locked", "--workspace", "--bins", "--examples", *features], cwd=native, check=True)
    subprocess.run(["cargo", "build", "--release", "--locked", "-p", "myrmeon-market-state", "--lib"], cwd=native, check=True)
    metadata = json.loads(run(["cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", target, *features], native))
    release = Path(metadata["target_directory"]) / "release"
    with tempfile.TemporaryDirectory() as tmp:
        stage = Path(tmp)
        def copy(src, dest):
            dest = stage / dest
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(src, dest)
        for name in BINS:
            copy(release/name, Path("bin")/name)
        for name in EXAMPLES:
            copy(release/"examples"/name, Path("bin/examples")/name)
        copy(release/"libmyrmeon_market_state.so", "lib/libmyrmeon_market_state.so")
        for p in sorted((source/"mcp").glob("myrmeon_mcp_*.py")):
            copy(p, Path("mcp")/p.name)
        for relative in ("mcp/myrmeon_storage.py", "mcp/myrmeon_raw_io.py", "src/myrmeon/runtime/mcp_server.py"):
            copy(source/relative, relative)
        copy(source/"tools/install_release_linux.py", "scripts/install_release_linux.py")
        for guide in ("AGENTS.md", "docs/MIGRATION.md", "docs/command-reference.md", "docs/research-parameters.md"):
            copy(source/guide, guide)
        for doc in ("docs/credentials.md", "docs/fault-observations.md", "docs/cpu-affinity.md"):
            if (source/doc).is_file():
                copy(source/doc, doc)
        ui_files = []
        if (source/"ui/start-myrmeon.sh").is_file():
            ui_files = [Path("ui") / item for item in (
                "Start-Myrmeon.ps1", "start-myrmeon.sh", ".streamlit/config.toml",
                "trade_workbench_assets/workbench.css", "trade_workbench_assets/workbench.js", "requirements.lock.txt", "README.md",
            )]
            ui_files.extend(path.relative_to(source) for path in sorted((source/"ui").glob("*.py")))
            ui_files.extend(path.relative_to(source) for path in sorted((source/"ui/obsidian").rglob("*"))
                            if path.is_file() and path.suffix in (".py", ".css", ".png") and "__pycache__" not in path.parts)
            for relative in ui_files:
                copy(source/relative, relative)
        for name in ["README.md", "requirements.txt", "requirements.lock.txt", "research-catalog.json",
                     "backtest-presets.json", "paper_delivery_probe.py", "product_probe.py", "LIFECYCLE.md", "CANDLE.md", "POLYMARKET.md", "candle_probe.py", "myrmeon_worker_checkpoint.py"]:
            copy(source/"mcp"/name, Path("mcp")/name)
        copy(source/"configs/backtest-ema.json", "configs/backtest-ema.json")
        for dataset in json.loads((source/"mcp/research-catalog.json").read_text())["datasets"]:
            local = (source/"mcp"/dataset["path"]).resolve()
            local.relative_to(source/"datasets")
            copy(local, local.relative_to(source))
        native_inputs = []
        for folder, dirs, names in os.walk(native):
            dirs[:] = [item for item in dirs if item != "target"]
            native_inputs.extend(Path(folder)/name for name in names
                                 if name.endswith(".rs") or name in ("Cargo.toml", "Cargo.lock","rust-toolchain.toml"))
        sources = {p.relative_to(source).as_posix():sha(p) for p in sorted(native_inputs)}
        (stage/"BUILD.json").write_text(json.dumps({
            "target":target, "features":features[1:], "rustc":rust, "cargo":run(["cargo","-V"], native).strip(),
            "libc":platform.libc_ver(), "source_files_sha256":sources,
            "native_dependencies":[{k:p.get(k) for k in ("name","version","source","license")}
                                   for p in metadata["packages"]]
        },sort_keys=True,indent=2)+"\n")
        manifest = {
            "schema": "myrmeon-local-release/1", "brand": "Myrmeon",
            "name": f"Myrmeon-{product_version}-linux-x86_64", "version": product_version,
            "platform": "linux-x86_64", "lineage": lineage, "features": selected,
            "mcp_product": {"transport": "stdio", "entry": "src/myrmeon/runtime/mcp_server.py",
                            "sdk": "mcp/requirements.lock.txt"},
            "operator_product": {"entry": "ui/start-myrmeon.sh", "dependencies": "ui/requirements.lock.txt",
                                 "files": [path.as_posix() for path in ui_files]} if ui_files else None,
            "binaries": [{"name": name, "file": f"bin/{name}", "sha256": sha(stage/"bin"/name),
                          "bytes": (stage/"bin"/name).stat().st_size} for name in BINS],
        }
        (stage/"RELEASE-MANIFEST.json").write_text(json.dumps(manifest, indent=2, sort_keys=True)+"\n")
        (stage/"README.md").write_text("""# Myrmeon Linux x86_64

本包在 Ubuntu 24.04 x86_64 / glibc 2.39 构建，使用本地 stdio MCP。版本、源码清单和依赖见 BUILD.json。发行用途为本地研究和受控 Paper。

解压到独立目录后执行：

```sh
sha256sum -c SHA256SUMS
python3.12 scripts/install_release_linux.py install
bin/myrmeon-replay --config configs/backtest-ema.json --out /tmp/myrmeon-linux-backtest.json
python3.12 -m venv .venv
.venv/bin/pip install -r mcp/requirements.lock.txt
.venv/bin/python src/myrmeon/runtime/mcp_server.py
```

为 MCP 客户端设置工作目录为解压根目录。环境变量 MYRMEON_MCP_COMPONENTS_BIN、MYRMEON_MCP_VALIDATOR_BIN 指向 bin/examples 中对应程序，MYRMEON_MCP_REPLAY_BIN、MYRMEON_MCP_READER_BIN、MYRMEON_MCP_CONTROL_BIN 指向 bin 的程序。权限和本机配置按 LIFECYCLE.md 设置。使用独立回环测试 PG 和临时目录可运行：

```sh
.venv/bin/python mcp/product_probe.py --bin-dir bin --pg-config /path/to/test-journal.json --out /path/to/new-paper-run
```
""")
        if ui_files:
            with (stage/"README.md").open("a", encoding="utf-8") as readme:
                readme.write("\n## Start Myrmeon\n\nRun ui/start-myrmeon.sh with your Python 3.12 environment. "
                             "The [operator setup](ui/README.md) covers dependencies and the local browser entry.\n")
        files = sorted(p for p in stage.rglob("*") if p.is_file())
        (stage/"SHA256SUMS").write_text("".join(f"{sha(p)}  {p.relative_to(stage).as_posix()}\n" for p in files))
        with tempfile.NamedTemporaryFile(dir=output.parent,delete=False) as scratch:
            pending = Path(scratch.name)
        try:
            with pending.open("wb") as raw, gzip.GzipFile(filename="",mode="wb",fileobj=raw,mtime=0) as gz, tarfile.open(fileobj=gz,mode="w") as tar:
                for p in sorted(stage.rglob("*")):
                    if p.is_file():
                        info = tar.gettarinfo(str(p),arcname=str(p.relative_to(stage)))
                        info.mtime=info.uid=info.gid=0
                        info.uname=info.gname=""
                        info.mode=0o755 if p.is_relative_to(stage/"bin") or p == stage/"ui/start-myrmeon.sh" else 0o644
                        with p.open("rb") as body:
                            tar.addfile(info,body)
            os.replace(pending,output)
        finally:
            pending.unlink(missing_ok=True)
    print(sha(output),output)

if __name__ == "__main__":
    main()
