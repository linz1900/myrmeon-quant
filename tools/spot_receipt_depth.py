"""A paced, one-connection synthetic depth source for the two live RV1 writers."""
from contextlib import contextmanager
import json
from pathlib import Path
import socket
from threading import Event, Thread
import time


@contextmanager
def receipt_depth(lane, reader):
    # This source is clocked at publication. Keep the generated file unchanged
    # as a template, never retimestamp a captured or previously published event.
    path = Path(reader["dataset"])
    if (path.resolve() != (lane / "wire.jsonl").resolve()
            or reader["feed_mode"] != "wire" or reader["wire_protocol"] != "binance-spot"
            or reader["interval_ms"] != 250 or reader["instrument"] != "BTCUSDT"
            or reader["authorized_scope"] != "data:controlled:read"
            or any(reader.get(k) for k in ("wire_public_ws", "wire_public_addr", "wire_loopback_addr"))):
        raise ValueError("expected the isolated RV1 BTCUSDT depth template")
    snapshot, *updates = path.read_bytes().splitlines()
    start = json.loads(snapshot)["lastUpdateId"]
    rows = [json.loads(u) for u in updates]
    if not rows or any((u["e"], u["s"], u["U"], u["u"]) != ("depthUpdate", "BTCUSDT", i, i)
                       for i, u in enumerate(rows, start + 1)):
        raise ValueError("incomplete RV1 depth template")
    period = reader["interval_ms"] / 1000
    done = Event()
    failures = []
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen(1)
        listener.settimeout(.2)

        def emit():
            try:
                while not done.is_set():
                    try:
                        client, _ = listener.accept()
                        break
                    except TimeoutError:
                        continue
                else:
                    return
                with client:
                    client.settimeout(2)
                    client.sendall(snapshot + b"\n")
                    for index, template in enumerate(rows):
                        if done.wait(period):
                            return
                        now_ms = time.time_ns() // 1_000_000
                        frame = dict(template, E=now_ms)
                        client.sendall(json.dumps(frame, separators=(",", ":")).encode("ascii") + b"\n")
                        if index == 0:
                            print(f"RV1 controlled depth first={frame['u']} period_ms={reader['interval_ms']} "
                                  f"template_age_ms={now_ms - template['E']}", flush=True)
            except (ConnectionError, TimeoutError):
                # The parent deliberately terminates the original Reader.
                return
            except Exception as exc:
                failures.append(exc)

        worker = Thread(target=emit, name="rv1-synthetic-depth", daemon=True)
        worker.start()
        try:
            # Only the source sleeps. A second delay at the Reader would build a queue.
            configured = dict(reader, wire_loopback_addr=f"127.0.0.1:{listener.getsockname()[1]}",
                              interval_ms=0, max_reconnects=0)
            del configured["dataset"]
            yield configured
        finally:
            done.set()
            worker.join(3)
            if worker.is_alive():
                raise RuntimeError("RV1 depth source failed to stop")
            if failures:
                raise failures[0]
