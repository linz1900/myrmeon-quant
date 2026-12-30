"""Read-only public Polymarket market capture. Sample books and recent trades for explicit market IDs."""
import argparse
import concurrent.futures
import hashlib
import json
import pathlib
import threading
import time
import urllib.request

lock = threading.Lock()

def read(url):
    req = urllib.request.Request(url, headers={"User-Agent": "flow-research/1.0", "Cache-Control":"no-cache"})
    with urllib.request.urlopen(req, timeout=6) as resp:
        body = resp.read()
        return time.time_ns(), json.loads(body), hashlib.sha256(body).hexdigest(), resp.headers.get("date")

def append(path, row):
    with lock:
        with path.open("a", encoding="utf-8") as f:
            f.write(json.dumps(row, separators=(",", ":"))+"\n")

def sample(kind, mid, url, filename, until):
    if time.monotonic() < until:
        start = time.time_ns()
        try:
            recv, data, digest, date = read(url)
            row = {"send_ns":start,"recv_ns":recv,"http_date":date,"url":url,"kind":kind,"market_id":mid,"sha256":digest,"body":data}
        except Exception as err:
            row = {"send_ns":start,"recv_ns":time.time_ns(),"kind":kind,"market_id":mid,"url":url,"error":type(err).__name__}
        if time.monotonic() > until:
            row["late"] = True
        append(filename, row)
        return "errors" if "error" in row else "late" if row.get("late") else "samples"


def capture(market_ids, duration, out):
    stats = {mid: {"sources": []} for mid in market_ids}
    metadata, tasks = [], []
    with concurrent.futures.ThreadPoolExecutor(max_workers=16) as pool:
        lookups = {mid: pool.submit(read, "https://gamma-api.polymarket.com/markets/" + mid) for mid in stats}
        for mid, future in lookups.items():
            try:
                market = future.result()[1]
                if str(market["id"]) != mid:
                    raise ValueError("market identity mismatch")
                tokens = json.loads(market["clobTokenIds"])
                if not isinstance(tokens, list) or not tokens or not all(
                        isinstance(t, str) and t.isascii() and t.isdecimal() for t in tokens):
                    raise ValueError("invalid token IDs")
                urls = [("book", "https://clob.polymarket.com/book?token_id=" + token, 2)
                        for token in dict.fromkeys(tokens)]
                urls.append(("trades", "https://data-api.polymarket.com/v2/trades?limit=100&taker_only=true&condition="
                             + market["conditionId"], 3))
            except Exception as error:
                stats[mid]["metadata_error"] = type(error).__name__
                continue
            metadata.append(market)
            for rank, (kind, url, period) in enumerate(urls):
                source = {"kind": kind, "url": url, "samples": 0, "errors": 0, "late": 0}
                stats[mid]["sources"].append(source)
                path = out / ("books.jsonl" if kind == "book" else "trades.jsonl")
                tasks.append((rank, (kind, mid, url, path), period, source))
        meta = {"markets": metadata, "start_ns": time.time_ns(), "duration_s": duration}
        (out / "metadata.json").write_text(json.dumps(meta), encoding="utf-8")
        print(out.name, flush=True)
        start = time.monotonic()
        end = start + duration
        # One job per request. All markets get a first turn before a second
        # round can start, even when the page exceeds the worker count.
        tasks.sort(key=lambda task: task[0])
        due = [start] * len(tasks)
        while due and min(due) < end and time.monotonic() < end:
            time.sleep(max(0, min(due) - time.monotonic()))
            now = time.monotonic()
            requests = {pool.submit(sample, *args, end): i
                        for i, (_, args, _, _) in enumerate(tasks) if due[i] <= now}
            for future in concurrent.futures.as_completed(requests):
                i = requests[future]
                _, _, period, source = tasks[i]
                status = future.result()
                if status:
                    source[status] += 1
                due[i] = time.monotonic() + period
    for item in stats.values():
        item["missing"] = not item["sources"] or any(not s["samples"] for s in item["sources"])
    result = {"end_ns": time.time_ns(), "markets": stats}
    (out / "finished.json").write_text(json.dumps(result), encoding="utf-8")
    return result

if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=pathlib.Path)
    parser.add_argument("market_ids", nargs="+")
    parser.add_argument("--seconds", type=int, default=60)
    args = parser.parse_args()
    if args.seconds <= 0 or not all(m.isascii() and m.isdecimal() for m in args.market_ids):
        parser.error("Use a positive duration and numeric Gamma market IDs.")
    market_ids, duration, out = args.market_ids, args.seconds, args.output
    out.mkdir(parents=True)
    capture(market_ids, duration, out)
