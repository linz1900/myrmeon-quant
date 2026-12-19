"""Compare two checkouts with the same core.rs probe include. Requires psutil."""
import csv
import json
import math
from pathlib import Path
import subprocess
import sys
import time

import psutil


def build(root):
    result = subprocess.check_output(
        ["cargo", "test", "--release", "--offline", "--locked", "-p", "myrmeon-core",
         "--lib", "--no-run", "--message-format=json"], cwd=root / "native", text=True)
    binary, = (row["executable"] for row in map(json.loads, result.splitlines())
               if row.get("executable") and row["target"]["name"] == "myrmeon_core")
    return binary


def sample(binary, path):
    start = time.perf_counter()
    peak = cpu = 0
    with path.open("w") as output:
        with psutil.Popen([binary, "t17_order_lifecycle", "--ignored", "--nocapture"],
                          stdout=output, stderr=subprocess.STDOUT) as process:
            while process.poll() is None:
                try:
                    usage = process.cpu_times()
                    mem = process.memory_info()
                except psutil.NoSuchProcess:
                    break
                cpu = usage.user + usage.system
                peak = max(peak, getattr(mem, "peak_wset", mem.rss))
                time.sleep(0.01)
            if process.wait():
                raise RuntimeError(path)
    elapsed = time.perf_counter() - start
    lines = path.read_text().splitlines()
    orders = [list(map(int, line.split(",")[1:])) for line in lines if line.startswith("ORDER,")]
    stops = [int(line.split(",")[2]) for line in lines if line.startswith("STOP,")]
    if len(orders) != 2048 or len(stops) != 8:
        raise ValueError(path)
    metrics = dict(lag=[r[2] for r in orders], admission=[r[3] for r in orders],
                   cancel=[r[4] for r in orders if r[1] % 2],
                   fill=[r[5] for r in orders if not r[1] % 2],
                   canceled=[r[5] for r in orders if r[1] % 2],
                   total=[r[6] for r in orders], stop=stops)
    for name, values in metrics.items():
        values.sort()
        quantiles = [values[math.ceil(len(values)*q/100)-1] if len(values) >= 100 else ""
                     for q in (50, 95, 99)]
        yield [path.stem, name, len(values), *quantiles, max(values),
               round(cpu, 3), peak, round(elapsed, 3), round(2304 / elapsed, 1)]


def main(base, candidate, dest):
    if (base / "native/myrmeon-core/src/order_lifecycle_probe.rs").read_text() != (
            candidate / "native/myrmeon-core/src/order_lifecycle_probe.rs").read_text():
        raise ValueError("Probe sources differ")
    binaries = [build(root) for root in (base, candidate)]
    dest.mkdir(parents=True, exist_ok=False)
    with (dest / "summary.csv").open("w", newline="") as stream:
        writer = csv.writer(stream)
        writer.writerow(["run", "metric", "n", "p50_ns", "p95_ns", "p99_ns", "max_ns",
                         "cpu_s_sampled", "peak_rss_bytes", "process_s", "orders_per_s_with_warmup"])
        for run in range(1, 4):
            for tag, exe in zip(("base", "candidate"), binaries):
                writer.writerows(sample(exe, dest / f"{tag}-{run}.txt"))
                stream.flush()


if __name__ == "__main__":
    main(*map(Path, sys.argv[1:]))
