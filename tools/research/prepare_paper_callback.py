"""Stage one trusted callback for a research-only Paper worker without executing it."""
import argparse
import hashlib
import json
from pathlib import Path
import sys


def _unique(items):
    result = dict(items)
    if len(result) != len(items):
        raise ValueError("Duplicate reducer key")
    return result


def _replay(path, digest, rust, profile, files):
    """Bind independently reviewed state semantics to the actual staged bytes."""
    import re
    if Path(path).stat().st_size > 65536:
        raise ValueError("Reducer too large")
    doc = json.loads(Path(path).read_bytes(), object_pairs_hook=_unique)
    if (not isinstance(doc, dict) or set(doc) != {"schema", "registers"}
            or doc["schema"] != "myrmeon-paper-reducer/1"
            or not isinstance(doc["registers"], list) or not 1 <= len(doc["registers"]) <= 16):
        raise ValueError("Invalid PAPER reducer")
    events = {"ORDER_INSTALLED", "TRANSPORT_INSTALLED", "ORDER_SENT", "ORDER_ACKNOWLEDGED",
              "FILL_APPLIED", "ORDER_TERMINAL", "RESERVATION_RELEASED"}
    fields = {"price", "qty", "fee", "gross_quote", "filled_qty", "released"}
    if not any(isinstance(reg, dict) and "FILL_APPLIED" in reg for reg in doc["registers"]):
        raise ValueError("A fill transition is required")
    for reg in doc["registers"]:
        if not isinstance(reg, dict) or not reg or not reg.keys() <= events:
            raise ValueError("Invalid register event")
        for transition in reg.values():
            if (not isinstance(transition, dict) or set(transition) != {"op", "value"}
                    or transition["op"] not in ("sum", "set", "min", "max")):
                raise ValueError("Invalid register transition")
            value = transition["value"]
            if isinstance(value, str) and value in fields:
                continue
            if (not isinstance(value, str) or value == "-0"
                    or not re.fullmatch(r"-?(?:0|[1-9][0-9]{0,30})(?:[.][0-9]{0,7}[1-9])?", value)):
                raise ValueError("Expected observation field or canonical decimal")
            whole, _, fraction = value.lstrip("-").partition(".")
            if int(whole + fraction.ljust(8, "0")) >= 2**127:
                raise ValueError("Reducer constant exceeds the fixed-point range")
    def pin(data):
        return hashlib.sha256(data).hexdigest()

    runtime = {"executable": digest} if rust else {
        "interpreter": pin(Path(sys.executable).read_bytes()), "profile": pin(profile),
        "host": pin(files["program/tools/research/myrmeon_callback_host.py"]),
        "sdk": pin(files["program/tools/research/myrmeon_strategy.py"]),
    }
    doc.update(protocol="myrmeon-strategy-step/2", source_sha256=digest, runtime=runtime)
    if len(json.dumps(doc, separators=(",", ":")).encode()) > 8192:
        raise ValueError("Reducer exceeds manifest budget")
    return doc


def prepare(root, source, *, language="PYTHON", replay=None):
    root = Path(root).absolute()
    if language not in ("PYTHON", "RUST_PROCESS"):
        raise ValueError("unknown external strategy type")
    rust = language == "RUST_PROCESS"
    if Path(source).stat().st_size > (64 if rust else 4) * 1024 * 1024:
        raise ValueError("strategy file too large")
    data = Path(source).read_bytes()
    if not data or (rust and not data.startswith((b"MZ", b"\x7fELF"))):
        raise ValueError("expected a compiled strategy executable or Python source")
    digest = hashlib.sha256(data).hexdigest()
    root.mkdir(parents=True, exist_ok=True)
    if (root / "operator-profile.json").exists():
        raise ValueError("Use a separate Paper workspace")
    profile = json.dumps({"python": sys.executable}, sort_keys=True).encode()
    sdk = Path(__file__).resolve().parent
    files = {"python-profile.json": profile, "strategies/" + digest + (".exe" if rust else ".py"): data}
    for name in ("myrmeon_callback_host.py", "myrmeon_strategy.py"):
        files["program/tools/research/" + name] = (sdk / name).read_bytes()
    result = {"MYRMEON_PAPER_CALLBACK_ROOT": str(root), "source_sha256": digest}
    if replay is not None:
        result["paper_replay"] = _replay(replay, digest, rust, profile, files)
    for name, content in files.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        if path.resolve() != path:
            raise ValueError("A Paper callback path was redirected")
        try:
            with path.open("xb") as stream:
                stream.write(content)
        except FileExistsError:
            if path.read_bytes() != content:
                raise ValueError("Existing Paper runtime differs. Select a fresh callback root.")
        if rust and path.suffix == ".exe" and sys.platform != "win32":
            path.chmod(0o700)
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("source", type=Path)
    parser.add_argument("--language", choices=["PYTHON", "RUST_PROCESS"], default="PYTHON")
    parser.add_argument("--replay", type=Path, help="Bind a reviewed side-effect-free callback to its PAPER reducer")
    args = parser.parse_args()
    print(json.dumps(prepare(args.root, args.source, language=args.language, replay=args.replay)))
