"""Resolve the operator-approved Raw search paths for all local readers."""
import json
import os
from pathlib import Path
import stat


def _linked(path):
    if not path.exists():
        return path.is_symlink()
    info = path.lstat()
    return stat.S_ISLNK(info.st_mode) or bool(getattr(info, "st_file_attributes", 0) & 1024)


def _unique(paths):
    roots = []
    for raw in paths:
        path = Path(raw).expanduser()
        if not path.is_absolute() or path == path.parent or _linked(path):
            continue
        path = path.resolve()
        if any(path.is_relative_to(root) for root in roots):
            continue
        roots = [root for root in roots if not root.is_relative_to(path)]
        roots.append(path)
    return roots


def _lane_roots(lane):
    if not lane.is_dir() or _linked(lane):
        return
    for entry in lane.iterdir():
        if (entry.name == "raw" or entry.name.endswith(("-raw", ".readers"))) and entry.is_dir():
            yield entry


def configured_roots(environ=None):
    env = os.environ if environ is None else environ
    explicit = env.get("MYRMEON_UI_CAPTURE_ROOTS", "")
    if explicit:
        return _unique(p.strip() for p in explicit.split(os.pathsep) if p.strip())
    roots = []
    storage = env.get("MYRMEON_STORAGE_CONFIG")
    if storage:
        try:
            document = json.loads(Path(storage).read_text(encoding="utf-8-sig"))
            raw = (document.get("roots") or {}).get("raw")
            if isinstance(raw, str) and raw.strip():
                roots.append(raw)
            extra = document.get("capture_roots")
            if isinstance(extra, list):
                roots.extend(p for p in extra if isinstance(p, str) and p.strip())
        except (OSError, ValueError, TypeError, AttributeError):
            pass
    data = env.get("MYRMEON_DATA_ROOT")
    if not data and not roots:
        if os.name == "nt":
            data = str(Path(env.get("LOCALAPPDATA") or Path.home() / "AppData/Local") / "Myrmeon/data")
        else:
            data = str(Path(env.get("XDG_DATA_HOME") or Path.home() / ".local/share") / "myrmeon")
    if data:
        base = Path(data).expanduser().resolve()
        if base != base.parent and base.is_dir():
            if (base / "raw").is_dir():
                roots.append(base / "raw")
            # Older lane-example installs write DataRoot/<lane>/raw and
            # <name>-raw. Never descend through a link or scan the drive.
            for lane in base.iterdir():
                if lane.name not in {"raw", "history", "research-memory"}:
                    roots.extend(_lane_roots(lane))
        if not roots:
            roots.append(base)
    lane = env.get("MYRMEON_CAPTURE_LANE")
    if lane:
        roots.extend(_lane_roots(Path(lane)))
    return _unique(roots)
