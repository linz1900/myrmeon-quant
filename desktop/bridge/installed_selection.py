"""Check the installed desktop's physical slot immediately before dispatch."""
from contextlib import contextmanager, ExitStack
import json
from pathlib import Path
import re
import stat


class SelectionError(RuntimeError):
    """An installed call cannot safely proceed."""


def _present(path: Path) -> bool:
    try:
        path.lstat()
    except FileNotFoundError:
        return False
    return True


def _unique(pairs):
    record = {}
    for key, value in pairs:
        if key in record:
            raise ValueError("duplicate metadata key")
        record[key] = value
    return record


def _record(path: Path, schema: str) -> dict:
    info = path.lstat()
    if (not stat.S_ISREG(info.st_mode)
            or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT):
        raise ValueError("invalid installation metadata file")
    record = json.loads(path.read_text(encoding="utf-8-sig"), object_pairs_hook=_unique)
    if not isinstance(record, dict) or record.get("schema") != schema:
        raise ValueError("unexpected installation schema")
    return record


@contextmanager
def selected_dispatch(program: Path, bridge: Path):
    """Hold current.json against Windows replace/delete for one installed call."""
    with ExitStack() as stack:
        _verify(program, bridge, stack)
        yield


def assert_selected(program: Path, bridge: Path) -> None:
    with selected_dispatch(program, bridge):
        pass


def _verify(program: Path, bridge: Path, stack: ExitStack) -> None:
    """Leave standalone trees alone. Never follow a pointer to another slot."""
    try:
        script = bridge.resolve()
        actual = script.parents[2]
        configured = program.resolve()
        roots = {actual, configured, bridge.absolute().parents[2], program.absolute()}
        if not any(root.parent.name.lower() == "versions"
                   or _present(root / "install-manifest.json") for root in roots):
            return
        if (configured != actual or actual.parent.name != "versions" or not script.is_file()
                or script != actual / "desktop/bridge/workbench_bridge.py"):
            raise ValueError("desktop root and bridge disagree")

        prefix = actual.parents[1]
        pending = prefix / "selection.pending.json"
        if _present(pending):
            raise ValueError("selection pending")
        # The installer publishes only by replacing this file. Acquire before
        # reading either identity, and release even if the called method fails.
        stack.enter_context((prefix / "current.json").open("rb"))
        current = _record(prefix / "current.json", "myrmeon-install-current/1")
        manifest = _record(actual / "install-manifest.json", "myrmeon-install-manifest/1")
        if Path(manifest["prefix"]) != prefix or Path(current.get("prefix", prefix)) != prefix:
            raise ValueError("wrong installation prefix")

        # Mirror Assert-SlotIdentity, including pre-generation installation paths.
        version, tag = current["version"], current["tag"]
        for token in (version, tag):
            if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]*", token) or token.endswith("."):
                raise ValueError("invalid version or tag")
        directory = f"versions/{version}"
        if tag.lower() != "default":
            directory += f"-{tag}"
        if "slot_id" in current or "slot_id" in manifest:
            slot = current["slot_id"]
            if not re.fullmatch(r"[a-f0-9]{32}", slot) or manifest["slot_id"] != slot:
                raise ValueError("invalid slot")
            directory += f"-g{slot}"
        if (directory != f"versions/{actual.name}" or current["dir"] != directory
                or current["install_manifest"] != f"{directory}/install-manifest.json"
                or any(manifest[key] != current[key] for key in ("dir", "version", "tag"))
                or _present(pending)):
            raise ValueError("slot no longer selected")
    except (OSError, ValueError, TypeError, KeyError, IndexError, RuntimeError) as error:
        raise SelectionError(
            "Cannot verify the selected desktop installation. Check install_release.ps1 "
            "-Status for this prefix and reconnect from the selected version."
        ) from error
