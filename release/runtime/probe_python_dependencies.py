"""Check the installed dependency lock without modifying the Python environment."""

from importlib.metadata import PackageNotFoundError, version
from pathlib import Path
import subprocess
import sys


def main(lock):
    if sys.prefix == sys.base_prefix:
        return 1
    from pip._vendor.packaging.requirements import Requirement

    for line in Path(lock).read_text(encoding="utf-8-sig").splitlines():
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        requirement = Requirement(line)
        if requirement.marker and not requirement.marker.evaluate():
            continue
        try:
            if version(requirement.name) not in requirement.specifier:
                return 1
        except PackageNotFoundError:
            return 1
    import mcp
    import zstandard
    import psycopg
    import tzdata

    return subprocess.call([sys.executable, "-I", "-B", "-m", "pip", "check"], stdout=subprocess.DEVNULL)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]))
