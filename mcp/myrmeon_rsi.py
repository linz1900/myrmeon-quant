"""Initialize and read the external Myrmeon research method workspace."""
import os
import re
import shutil
import stat
import sys
import tempfile
from pathlib import Path


METHODS = ('myrmeon-parent', 'myrmeon-context-management', 'myrmeon-strategy-operations', 'myrmeon-reviewer')
INITIAL = 'meta-continuity-3'
PROGRAM_ROOT = Path(__file__).resolve().parent.parent
REVISION = re.compile(r'[A-Za-z0-9][A-Za-z0-9._-]{0,79}')
MAX_DOCUMENT = 256 * 1024


GUIDES = {'meta-index': ('META-INDEX.md', 'research-memory/meta/INDEX.md'),
          'workspace-map': ('WORKSPACE-MAP.md', 'WORKSPACE-MAP.md'),
          'tool-index': ('RESEARCH-TOOLS.md', 'research-tools/INDEX.md')}


def prepare_resources(data_root: Path):
    """Setup only. Never overwrite adopted documents or follow redirected paths."""
    root = data_root.resolve()
    for name in ('research-memory', 'research-memory/work', 'research-memory/meta',
                 'research-memory/meta/notes', 'research-tools',
                 'research-tools/scripts', 'research-tools/libraries', 'research-tools/archive'):
        folder = root / name
        if folder.resolve() != folder or folder.is_symlink():
            raise ValueError('Redirected workspace directory')
        folder.mkdir(exist_ok=True, parents=True)
    for template, dest in GUIDES.values():
        target = root / dest
        if target.is_symlink() or target.resolve() != target:
            raise ValueError('Redirected workspace document')
        if not target.exists():
            content = Path(__file__).with_name(template).read_bytes()
            try:
                with target.open('xb') as out:
                    out.write(content)
            except FileExistsError:
                pass


def _candidate_stat(path):
    info = path.lstat()
    if (stat.S_ISLNK(info.st_mode)
            or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
            or (stat.S_ISREG(info.st_mode) and info.st_nlink > 1)):
        raise ValueError(f"Redirected candidate path: {path}")
    return info


def _candidate_exists(root, target):
    current = root
    for part in target.relative_to(root).parts:
        current /= part
        try:
            info = _candidate_stat(current)
        except FileNotFoundError:
            return False
        if not stat.S_ISDIR(info.st_mode):
            raise FileExistsError(f"Expected a candidate directory: {current}")
    return True


def _candidate_tree(folder, expected=None):
    """Snapshot the small packaged tree or verify an existing draft against it."""
    entries = {item.name: item for item in folder.iterdir()}
    conflict = f"Preserve or move the existing candidate first: {folder}"
    if expected is not None and entries.keys() != expected.keys():
        raise FileExistsError(conflict)
    tree = {}
    for name, item in entries.items():
        info = _candidate_stat(item)
        original = expected[name] if expected is not None else None
        if stat.S_ISDIR(info.st_mode):
            if isinstance(original, bytes):
                raise FileExistsError(conflict)
            tree[name] = _candidate_tree(item, original)
        elif stat.S_ISREG(info.st_mode):
            if expected is not None and (not isinstance(original, bytes) or info.st_size != len(original)):
                raise FileExistsError(conflict)
            with item.open("rb") as stream:
                tree[name] = stream.read(-1 if original is None else len(original) + 1)
            if expected is not None and original != tree[name]:
                raise FileExistsError(conflict)
        else:
            raise ValueError(f"Unexpected candidate entry: {item}")
    return tree


def _publish_candidate(staged, target):
    if os.name == "nt":
        staged.rename(target)  # Windows refuses even an empty existing directory.
        return
    # POSIX rename can replace an empty directory created after preflight.
    import ctypes
    libc = ctypes.CDLL(None, use_errno=True)
    src, dst = os.fsencode(staged), os.fsencode(target)
    if sys.platform.startswith("linux") and hasattr(libc, "renameat2"):
        result = libc.renameat2(-100, src, -100, dst, 1)  # AT_FDCWD, RENAME_NOREPLACE
    elif sys.platform == "darwin":
        result = libc.renamex_np(src, dst, 4)  # RENAME_EXCL
    else:
        raise OSError("Exclusive candidate publication is unavailable")
    if result:
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error), target)


def stage_candidates(data_root: Path):
    """Stage review copies only. A retry may reuse exact copies, never edited drafts."""
    _candidate_stat(data_root)
    root = data_root.resolve(strict=True)
    packaged = Path(__file__).resolve().parent
    pending = []
    for name in ("myrmeon-parent", "myrmeon-context-management", "myrmeon-reviewer"):
        source = packaged / "skills" / name
        target = root / "skills" / name / "candidates" / INITIAL
        if not _candidate_exists(packaged, source):
            raise FileNotFoundError(source)
        expected = _candidate_tree(source)
        if not isinstance(expected.get("SKILL.md"), bytes):
            raise ValueError(f"Missing packaged SKILL.md: {source}")
        if _candidate_exists(root, target):
            _candidate_tree(target, expected)
        else:
            pending.append((source, target, expected))

    published = []
    try:
        for source, target, expected in pending:
            with tempfile.TemporaryDirectory(dir=root) as tmp:
                staged = Path(tmp) / source.name
                shutil.copytree(source, staged, symlinks=True)
                _candidate_tree(staged, expected)
                if _candidate_exists(root, target):
                    raise FileExistsError(target)
                target.parent.mkdir(parents=True, exist_ok=True)
                if not _candidate_exists(root, target.parent):
                    raise FileNotFoundError(target.parent)
                _publish_candidate(staged, target)
                published.append(source.name)
    except (Exception, KeyboardInterrupt) as exc:
        if published:
            exc.add_note(f"Partial candidate staging. Published {', '.join(published)}. "
                         "Retry --stage to reuse unchanged copies. No adoption was made.")
        raise


def initialize(data_root: Path) -> bool:
    """Publish a complete new workspace in one rename. Preserve partial workspaces."""
    data_root.mkdir(parents=True, exist_ok=True)
    skills = data_root / 'skills'
    if skills.exists() or skills.is_symlink():
        return False
    with tempfile.TemporaryDirectory(prefix='.myrmeon-rsi-', dir=data_root) as folder:
        staged = Path(folder) / 'skills'
        entries = ['# Adopted Myrmeon research methods', '']
        for method in METHODS:
            relative = Path(method) / 'revisions' / INITIAL
            target = staged / relative
            shutil.copytree(Path(__file__).parent / 'skills' / method, target)
            entries.append(f'- [{method}]({(relative / "SKILL.md").as_posix()})')
        (staged / 'INDEX.md').write_text('\n'.join(entries) + '\n', encoding='utf-8')
        try:
            staged.rename(skills)
        except OSError:
            if skills.exists() or skills.is_symlink():
                return False
            raise
    return True


def read_document(data_root: Path, method: str | None = None, revision: str | None = None,
                  source: str = 'workspace') -> dict:
    """Read an adopted catalogue, retained revision, or explicitly selected program document."""
    if source == 'workspace' and method in GUIDES and revision is None:
        root = data_root.resolve(strict=True)
        relative = Path(GUIDES[method][1])
    elif source == 'program':
        if revision is not None or (method is not None and method not in (*METHODS, "charter")):
            raise ValueError('Specify a packaged method without a retained revision, or omit it for AGENTS.md.')
        root = PROGRAM_ROOT
        relative = (Path('AGENTS.md') if method is None else Path('RSI-CHARTER.md')
                    if method == 'charter' else Path('mcp/skills') / method / 'SKILL.md')
    elif source == 'workspace':
        if (method is None) != (revision is None):
            raise ValueError('Specify both method and retained revision, or neither for the catalogue.')
        root = data_root.resolve(strict=True) / 'skills'
        if method is None:
            relative = Path('INDEX.md')
        else:
            if method not in METHODS or not REVISION.fullmatch(revision):
                raise ValueError('Invalid research method or retained revision.')
            relative = Path(method) / 'revisions' / revision / 'SKILL.md'
    else:
        raise ValueError('Invalid research document source.')
    expected = root / relative
    target = expected.resolve(strict=True)
    if target != expected or not target.is_file():
        raise ValueError('The research document must be a regular file at the declared location.')
    with target.open('rb') as stream:
        content = stream.read(MAX_DOCUMENT + 1)
    if len(content) > MAX_DOCUMENT:
        raise ValueError('The research method document exceeds the reading limit.')
    result = {'entry': relative.as_posix(), 'markdown': content.decode('utf-8')}
    if source == 'program':
        result['source'] = 'program'
    if method is None:
        result['packaged_methods'] = list(METHODS)
    return result


if __name__ == '__main__':
    import argparse
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("data_root", type=Path)
    parser.add_argument("--stage", action="store_true", help="Stage optional candidate methods without adoption")
    args = parser.parse_args()
    prepare_resources(args.data_root)
    if args.stage:
        stage_candidates(args.data_root)
    else:
        initialize(args.data_root)
