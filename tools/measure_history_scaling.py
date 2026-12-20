"""Alternate two local release test binaries containing t17_history_scaling."""
import argparse
import csv
import subprocess
import time
from pathlib import Path

import psutil


def measure(binary):
    start = time.perf_counter_ns()
    peak = 0
    with subprocess.Popen([str(binary.resolve()), "t17_history_scaling", "--ignored", "--nocapture"],
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True) as child:
        proc = psutil.Process(child.pid)
        while child.poll() is None:
            try:
                mem = proc.memory_info()
                peak = max(peak, getattr(mem, "peak_wset", mem.rss))
            except psutil.NoSuchProcess:
                break
            time.sleep(0.01)
        output, _ = child.communicate()
        if child.returncode or "1 passed" not in output:
            raise RuntimeError(output)
    elapsed = time.perf_counter_ns() - start
    rows = [s.split(",")[1:] for s in output.splitlines() if s.startswith("SCALE,")]
    expected = {(name, str(count)) for name in ("estimates", "ordinary", "fifo")
                for count in (int(name == "fifo"), 10000, 100000)}
    if len(rows) != 9 or {(r[0], r[1]) for r in rows} != expected or not peak:
        raise RuntimeError(output)
    for name, count, *ns in rows:
        if len(ns) != 4 or sorted(map(int, ns)) != list(map(int, ns)):
            raise RuntimeError(output)
        yield [name, count, *ns, elapsed, peak]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("before", "after", "output"):
        parser.add_argument(key, type=Path)
    args = parser.parse_args()
    with args.output.open("x", encoding="utf-8", newline="") as out:
        writer = csv.writer(out)
        writer.writerow(["round", "version", "case", "count", "p50_ns", "p95_ns", "p99_ns",
                         "max_ns", "run_ns", "process_peak_bytes"])
        pair = [("before", args.before), ("after", args.after)]
        for run in range(1, 4):
            for key, path in pair:
                writer.writerows([run, key, *row] for row in measure(path))
                out.flush()
            pair.reverse()


if __name__ == "__main__":
    main()
