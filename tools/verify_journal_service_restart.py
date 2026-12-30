"""Kill a real local Journal before insert and after commit before ACK, with Service still running."""
import argparse
import json
import os
import socket
import struct
import subprocess
import threading
import time
import uuid
from pathlib import Path


def read(path):
    return json.loads(path.read_bytes().decode("utf-8-sig"))


def put(path, value):
    path.write_text(json.dumps(value), encoding="utf-8")
    return path


def wait_for(check, name, seconds=30):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        try:
            value = check()
            if value:
                return value
        except (ValueError, OSError, KeyError):
            pass
        time.sleep(.05)
    raise TimeoutError(name)


def port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return f"127.0.0.1:{sock.getsockname()[1]}"


def endpoint(addr):
    host, number = addr.split(":")
    assert host == "127.0.0.1"
    return host, int(number)


def frame(sock):
    def exact(n):
        data = bytearray()
        while len(data) < n:
            chunk = sock.recv(n - len(data))
            if not chunk:
                raise EOFError
            data.extend(chunk)
        return data
    header = exact(4)
    payload = exact(struct.unpack(">I", header)[0])
    return header + payload, json.loads(payload)


class JournalBoundary:
    def __init__(self, upstream, failure):
        self.upstream = endpoint(upstream)
        self.failure = failure
        self.paused = threading.Event()
        self.release = threading.Event()
        self.first_append = None
        self.acks = []
        self.appends = []
        self.socket = socket.socket()
        self.socket.bind(("127.0.0.1", 0))
        self.socket.listen()
        self.addr = f"127.0.0.1:{self.socket.getsockname()[1]}"
        threading.Thread(target=self.accept, daemon=True).start()

    def accept(self):
        while True:
            try:
                client, _ = self.socket.accept()
            except OSError:
                return
            threading.Thread(target=self.relay, args=(client,), daemon=True).start()

    def relay(self, client):
        with client:
            try:
                with socket.create_connection(self.upstream, 2) as journal:
                    journal.settimeout(30)
                    def receive():
                        try:
                            while True:
                                raw, value = frame(journal)
                                if value.get("type") == "JOURNAL_ACK":
                                    self.acks.append(value)
                                    if self.first_append is not None and self.pause("after_commit"):
                                        return
                                client.sendall(raw)
                        except (OSError, EOFError):
                            pass
                        finally:
                            try:
                                client.shutdown(socket.SHUT_RDWR)
                            except OSError:
                                pass
                    threading.Thread(target=receive, daemon=True).start()
                    while True:
                        raw, value = frame(client)
                        if value.get("type") == "JOURNAL_APPEND":
                            self.appends.append(value)
                            if self.first_append is None and any(e["type"] == "ORDER_INSTALLED" for e in value["events"]):
                                self.first_append = value
                            if self.first_append is not None and self.pause("before_insert"):
                                return
                        journal.sendall(raw)
            except (OSError, EOFError):
                pass

    def pause(self, boundary):
        if self.failure != boundary or self.paused.is_set():
            return False
        self.paused.set()
        if not self.release.wait(30):
            raise TimeoutError("Journal fault boundary")
        return True


def run(args, failure):
    started_wall_ns = time.time_ns()
    tag = uuid.uuid4().hex[:12]
    output = args.output / (tag + "-" + failure)
    output.mkdir(parents=True)
    processes = []
    def start(name, config, suffix=""):
        filename = put(output / (name + ".json"), config)
        with (output / (name + suffix + ".log")).open("wb") as log:
            child = subprocess.Popen([str(args.bins / (name + ".exe")), "--config", str(filename)], stdout=log, stderr=log)
        processes.append(child)
        return child
    def kill(child):
        if child.poll() is None:
            child.kill()
            child.wait(6)
    s = read(args.configs / "service.json")
    j = read(args.configs / "journal.json")
    v = read(args.configs / "venue.json")
    domain = "b4-" + tag
    stream = "domain:" + domain
    pg = j["pg"]
    assert pg["host"] == "127.0.0.1" and pg["port"] == 55432
    def sql(query):
        env = dict(os.environ, PGPASSWORD=pg.get("password", ""), WSLENV="PGPASSWORD/u")
        command = ["wsl", "-e", "psql", "-XAtq", "-v", "ON_ERROR_STOP=1", "-h", pg["host"],
                   "-p", str(pg["port"]), "-U", pg["user"], "-d", pg.get("database", pg.get("dbname")), "-c", query]
        result = subprocess.run(command, check=True, capture_output=True, env=env, timeout=12)
        return result.stdout.decode().strip()
    j.update(bind=port(), boot_file=str(output/"boot"), state_dir=str(output/"jr-state"), ready_file=str(output/"jr-ready"))
    proxy = JournalBoundary(j["bind"], failure)
    try:
        journal = start("myrmeon-journal", j)
        wait_for(lambda: read(output/"jr-ready"), "Journal startup")
        v.update(bind=port(), boot_file=str(output/"boot"), tape_path=str(output/"tape"), ready_file=str(output/"v-ready"), reject_first_orders=0)
        start("myrmeon-sim-venue", v)
        wait_for(lambda: read(output/"v-ready"), "Venue startup")
        s.update(bind=port(), boot_file=str(output/"boot"), logical_run=domain, client_namespace="j"+tag, ready_file=str(output/"s-ready"),
                 status_file=str(output/"status.json"), stop_file=str(output/"stop"), allow_auto_recovery=True)
        s["domain"].update(domain_id=domain, risk_domain=domain)
        s["venue"]["addr"] = v["bind"]
        s["journal"]["addr"] = proxy.addr
        s["recovery"] = dict(pg=pg, venue_tape=str(output/"tape"), approval_file=str(output/"approvals"))
        service = start("myrmeon-trading-service", s)
        wait_for(lambda: read(output/"s-ready"), "Service startup")
        w = read(args.configs/"worker.json")
        w.update(service_addr=s["bind"], boot_file=str(output/"boot"), logical_run=domain,
                 state_path=str(output/"worker-state"), log_path=str(output/"worker-log"),
                 ready_file=str(output/"w-ready"), report_path=str(output/"w-report"))
        w["program"]["rules"] = w["program"]["rules"][:1]
        w["program"]["rules"][0]["when"]["right"]["value"] = "0.00000100"
        start("myrmeon-strategy-worker", w)
        wait_for(lambda: read(output/"w-ready"), "Worker startup")
        r = read(args.configs/"reader.json")
        r.update(service_addr=s["bind"], boot_file=str(output/"boot"), ready_file=str(output/"r-ready"),
                 raw_dir=str(output/"raw"), interval_ms=50, limit=14, source_generation=1)
        start("myrmeon-reader", r)
        assert proxy.paused.wait(20), "no actual append/ack at gated boundary"
        kill(journal)
        count_at_crash = int(sql(f"select count(*) from myrmeon_journal.journal_events where stream_id='{stream}'"))
        first_events = proxy.first_append["events"]
        expected = first_events[0]["sequence"]-1 if failure == "before_insert" else first_events[-1]["sequence"]
        assert count_at_crash == expected, (count_at_crash, expected)
        proxy.release.set()
        def interrupted():
            state = read(output/"status.json")
            return state if state["seq"] > state["journal_durable"] else None
        interrupted_state = wait_for(interrupted, "Service still owns an unacknowledged tail")
        ctl = put(output/"control.json", dict(control_addr=s["bind"], token=s["token"], control_token=s["control_token"],
                  boot_file=s["boot_file"], scope=f'{s["domain"]["venue"]}-{s["domain"]["instrument"]}',mode="PAPER"))
        ret = subprocess.run([str(args.bins/"myrmeon-control.exe"), "--config", str(ctl), "--action","stop"],capture_output=True, check=True,timeout=10)
        assert json.loads(ret.stdout)["status"] == "STOPPED"
        assert service.poll() is None
        (output/"jr-ready").rename(output/"jr-ready-initial")
        start("myrmeon-journal", j, "-restarted")
        wait_for(lambda: read(output/"jr-ready"), "new Journal startup")
        def caught_up():
            st = read(output/"status.json")
            return st if st["stopped"] and st["fills"] > 0 and st["seq"] == st["journal_durable"] else None
        final = wait_for(caught_up, "running Service repaid retained tail")
        rows = sql(f"select sequence,event_id,event_type from myrmeon_journal.journal_events where stream_id='{stream}' order by sequence").splitlines()
        seqs = [int(row.split("|")[0]) for row in rows]
        assert seqs == list(range(1, final["seq"]+1))
        assert all(rows[e["sequence"]-1].split("|")[1] == e["event_id"] for e in first_events)
        first_frame = proxy.appends.index(proxy.first_append)
        assert any(frame["events"][:len(first_events)] == first_events for frame in proxy.appends[first_frame+1:])
        pg_watermark = sql(f"select durable_prefix,durable_digest from myrmeon_journal.journal_streams where stream_id='{stream}' order by epoch desc limit 1")
        assert pg_watermark == f'{len(rows)}|{rows[-1].split("|")[1]}'
        evidence = dict(case=failure, stream=stream, service_pid=service.pid, rows_seen_before_restart=count_at_crash,
                        first_unacknowledged=[e["sequence"] for e in first_events], reissued_exact_prefix=True,
                        service_at_crash={k:interrupted_state[k] for k in ("seq","journal_durable","fills","gateway_sent")},
                        final={k:final[k] for k in ("seq","journal_durable","fills","gateway_sent","stopped")},
                        pg_watermark=pg_watermark, contiguous_unique_rows=len(rows))
        report_rows = sql(f"select payload from myrmeon_journal.journal_events where stream_id='{stream}' and event_type='FILL_APPLIED' order by sequence")
        installed = [json.loads(row) for row in report_rows.splitlines()]
        native = [row["payload"]["report"] for row in installed]
        tape = {row["payload"]["native_trade_id"]:row["payload"] for row in
                (json.loads(line) for line in (output/"tape").read_text().splitlines())}
        visible = [row["logical_time"]["ticks_ns"] for row in installed]
        assert len(visible)>=2 and len(set(visible))>=2 and visible==sorted(visible)
        for report,when in zip(native,visible):
            observed=tape[report["native_trade_id"]]
            assert started_wall_ns<=observed["at_ns"]==report["time"]["ticks_ns"]<=when
        evidence["fill_visibility"] = dict(observations=len(visible),distinct_times=len(set(visible)),
            first=visible[0],last=visible[-1],external_trade_times_preserved=True)
        kill(service)
        orphan = dict(s, status_file=str(output/"empty-local-status"), stop_file=str(output/"empty-local-stop"),
                      ready_file=str(output/"empty-local-ready"))
        orphan["recovery"]=dict(s["recovery"],venue_tape=str(output/"empty-local-tape"))
        newcomer=start("myrmeon-trading-service",orphan,"-missing-control")
        assert newcomer.wait(12)!=0 and not (output/"empty-local-ready").exists()
        assert "behind independent durable Journal history" in (output/"myrmeon-trading-service-missing-control.log").read_text()
        evidence["empty_local_epoch_same_pg_rejected"]=True
        put(output/"verified.json", evidence)
        return evidence
    finally:
        proxy.release.set()
        proxy.socket.close()
        for child in reversed(processes):
            kill(child)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("bins", "configs", "output"):
        parser.add_argument("--"+name, type=Path, required=True)
    options = parser.parse_args()
    for case in ("before_insert","after_commit"):
        print(json.dumps(run(options,case)),flush=True)

