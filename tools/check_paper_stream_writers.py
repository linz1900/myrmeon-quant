"""Competing local PAPER writers, independent books and service replacement."""
import argparse
from contextlib import ExitStack, closing
from hashlib import sha256
import json
import os
from pathlib import Path
import subprocess
import time
from types import SimpleNamespace

from check_managed_paper_pause import artifact, deploy, make_control, observe_paused_owner
from check_prepared_paper_once import peers, until
from check_shared_pause_boundary import fixture
from check_strategy_paper import ROOT, cli, read, save
from paper_fee_sale_restart import FeeTradeFeed
from paper_inflight_journal import _purchase
from paper_pause_witness import _chain, prepare_witness
from paper_resume_trade import check_signal

ACCOUNT = "shared-simulation-label"


def prepare(root, label, risk, *, account=ACCOUNT):
    folder = root / label
    folder.mkdir()
    spec = read(ROOT / "release/templates/paper-spot.lane.json")
    service = spec["service"]
    service["domain"].update(account=account, risk_domain=risk)
    service["recovery"] = dict(ordinary_paper_restart=True)
    save(folder / "source.json", spec)
    lane = folder / "prepared"
    output = cli["prepare"](SimpleNamespace(lane=lane, spec=folder / "source.json",
        pg_config=root / "test.json", strategy_request=None, delegate_paper_hours=1))
    cfg = read(lane / "service.json")
    assert cfg["mode"] == "PAPER" and cfg["domain"]["account"] == account
    assert cfg["domain"]["risk_domain"] == risk and cfg["bind"].startswith("127.0.0.1:")
    assert cfg["venue"]["addr"].startswith("127.0.0.1:") and not cfg["venue"].get("adapter")
    request = dict(output["paper_compose"], action="compose")
    request["program"]["rules"] = [cli["rule"]("open", cli["compare"]({"kind": "BEST_BID"}, "EQ", "100.5"), "1")]
    return lane, make_control(folder, lane), request


def failed_start(lane, name, expected, config=None):
    path = lane / f"{name}.json"
    if config:
        path = lane / "collision.json"
        save(path, config)
    program = read(lane / "supervisor.json")["components"][name]["program"]
    process = subprocess.run([program, "--config", path], stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                             stdin=subprocess.DEVNULL, timeout=10, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    assert process.returncode != 0 and all(term in process.stderr for term in expected), (
        name, process.returncode, process.stderr[:250])
    if name == "service":
        assert not any((lane / f).exists() for f in ("service-ready.json", "service-status.epoch", "service-status.json"))
    else:
        assert not Path(config["ready_file"]).exists()
    print("PASS refused", name, [term.decode() for term in expected], flush=True)


def colliding_tapes(lane, original, alias):
    config = read(lane / "venue.json")
    config.update(bind="127.0.0.1:0", ready_file=str(lane / "unexpected-ready.json"))
    marker = b"os error 32" if os.name == "nt" else b"temporarily unavailable"
    for path, error in ((original, b"tape:"), (alias, b"simulated market journal:")):
        config["tape_path"] = str(path)
        failed_start(lane, "venue", (error, marker), config)


def query(db, sql, values=()):
    with closing(db.cursor()) as cursor:
        cursor.execute(sql, values)
        return cursor.fetchall()


def claim_pid(db, risk):
    # Observe the real session in the private cluster. No test lock is taken.
    rows = query(db, """WITH k AS (SELECT hashtextextended(%s,0) AS h)
        SELECT pid FROM pg_locks, k WHERE locktype='advisory' AND granted AND objsubid=1
        AND database=(SELECT oid FROM pg_database WHERE datname=current_database())
        AND classid::bigint=((h >> 32) & 4294967295) AND objid::bigint=(h & 4294967295)""",
        ("myrmeon-paper-writer/1:domain:" + risk,))
    assert len(rows) <= 1
    return rows[0][0] if rows else None


def feed_owner(stack, lane, control, request):
    feed = FeeTradeFeed(lane, stack)
    stack.enter_context(peers(lane, ["reader"]))
    feed.connect(stack)
    frames = (lane / "fixture-depth.jsonl").read_bytes().splitlines()[:2]
    feed.send(b"\n".join(frames) + b"\n")
    feed.before, feed.last_update = 2, json.loads(frames[1])["u"]
    feed.baseline(control, until)
    with artifact(lane.parent, request) as composed:
        deploy(lane.parent, lane, control, composed, control()["auth_generation"])
    assert control()["gateway_sent"] == 0
    return feed


def buy(db, risk, lane, control, feed):
    frame = feed.update(1, "54", bid="100.5")
    until(lambda: control()["fills"] == 1 and control()["live_durable_prefix"] == 7, "one durable fill")
    status = control()
    assert status["gateway_sent"] == status["fills"] == 1 and not status["open_orders"]
    assert status["responsibilities"]["positions"] == [dict(asset="BTC", quantity="1")]
    assert not status["responsibilities"]["reserved"]
    rows = query(db, """SELECT payload FROM myrmeon_journal.journal_events e
        JOIN myrmeon_journal.journal_streams s USING(stream_id,epoch)
        WHERE e.epoch=1 AND e.stream_id=%s AND e.sequence<=s.durable_prefix ORDER BY e.sequence""",
        ("domain:" + risk,))
    decision, install, *prefix, fill, terminal = [r[0] for r in rows]
    assert decision["type"] == "DECISION_ACCEPTED" and len(prefix) == 3
    assert decision["logical_run"] == read(lane / "service.json")["logical_run"]
    check_signal(lane, decision["payload"]["original_proposal"], frame, 3, 0, until)
    ack, = [r for r in prefix if r["type"] == "ORDER_ACKNOWLEDGED"]
    transports = [r for r in prefix if r["type"] == "TRANSPORT_INSTALLED"]
    trade, = [t for t, _ in _chain((lane / "venue-tape.jsonl").read_bytes())]
    _purchase(decision, [trade], [install, *transports, ack, fill, terminal], 1)
    assert trade["gross_quote"] == "101" and trade["qty"] == "1"
    print("PASS independent fill", risk, trade["native_trade_id"], trade["client_order_id"],
          terminal["event_id"], flush=True)
    return trade, terminal["event_id"]


def check(root, db):
    assert query(db, "SELECT current_database(), host(inet_server_addr())")[0][:] == ["interval_test", "127.0.0.1"]
    a, control, source = prepare(root, "a", "paper-owner")
    b, _, _ = prepare(root, "b", "paper-owner")
    c, other, sibling = prepare(root, "c", "paper-independent")
    configs = [read(lane / "service.json") for lane in (a, b, c)]
    for key in ("logical_run", "status_file", "bind"):
        assert len({cfg[key] for cfg in configs}) == 3
    assert len({cfg["journal"]["addr"] for cfg in configs}) == 3
    original = a / "venue-tape.jsonl"
    history = a / "venue-tape.jsonl.market-journal"
    alias = b / "other-tape"
    history.touch(exist_ok=False)
    os.link(history, alias.with_name(alias.name + ".market-journal"))
    reader = read(a / "reader.json")
    with ExitStack() as all_peers:
        all_peers.enter_context(peers(b, ["journal"]))
        all_peers.enter_context(peers(c, ["venue", "journal", "service"]))
        assert read(c / "service-ready.json")["paper_stream_claimed"]
        independent = claim_pid(db, "paper-independent")
        assert independent
        with ExitStack() as active:
            initial = active.enter_context(peers(a, ["venue", "journal", "service"]))
            assert read(a / "service-ready.json")["paper_stream_claimed"]
            first = claim_pid(db, "paper-owner")
            assert first and first != independent
            colliding_tapes(b, original, alias)
            failed_start(b, "service", (b"PAPER_STREAM_WRITER_PRESENT",))
            assert original.read_bytes() == b"" and len(list(_chain(history.read_bytes()))) == 1
            assert query(db, "SELECT count(*) FROM myrmeon_journal.journal_events")[0][0] == 0
            # Replace only the local Journal. A reconnect must hold a new PG
            # session claim before allowing the Service to use the socket.
            journal = initial["journal"]
            journal.terminate()
            assert journal.wait(timeout=8) != 0
            until(lambda: not claim_pid(db, "paper-owner"), "old Journal claim released")
            active.enter_context(peers(a, ["journal"]))
            # The idle transport sends its heartbeat every 20 seconds.
            end = time.monotonic() + 28
            while not claim_pid(db, "paper-owner") and time.monotonic() < end:
                time.sleep(.25)
            second = claim_pid(db, "paper-owner")
            assert second and second != first
            failed_start(b, "service", (b"PAPER_STREAM_WRITER_PRESENT",))
            print("PASS replacement Journal reacquired stream", first, second, flush=True)
            feed = feed_owner(active, a, control, source)
            separate = feed_owner(all_peers, c, other, sibling)
            ct, c_head = buy(db, "paper-independent", c, other, separate)
            assert original.read_bytes() == b"" and control()["gateway_sent"] == 0
            at, a_head = buy(db, "paper-owner", a, control, feed)
            assert at["native_trade_id"] == ct["native_trade_id"]
            assert at["client_order_id"] != ct["client_order_id"] and a_head != c_head
            snapshot = original.read_bytes()
        until(lambda: not claim_pid(db, "paper-owner"), "Service and Journal exit")
        # A different lane cannot reset this stream by acquiring the now free session.
        failed_start(b, "service", (b"behind independent durable Journal history",))
        until(lambda: not claim_pid(db, "paper-owner"), "rejected Service session released")
        config, statement = prepare_witness(a, expected_buys=1)
        save(a / "second.json", config)
        save(a / "reader.json", reader)
        with peers(a, ["venue", "journal", "service"], service_config=a / "second.json"):
            ready = read(a / "service-ready.json")
            assert ready["paper_stream_claimed"] and ready["restore_epoch"] == 2
            status = control()
            observe_paused_owner(a, statement, status)
            assert status["economic_restore_complete"] and status["stopped"] and status["gateway_stopped"]
            assert status["gateway_sent"] == 0 and status["fills"] == 1
            assert statement["balances"] == [dict(asset="BTC", free="1", locked="0"),
                                               dict(asset="USDT", free="399", locked="0")]
            until(lambda: control()["live_durable_prefix"] == 8, "one recovery observation")
            assert original.read_bytes() == snapshot
            assert claim_pid(db, "paper-independent") == independent
            assert other()["gateway_sent"] == other()["fills"] == 1
            assert query(db, """SELECT durable_digest FROM myrmeon_journal.journal_streams
                                 WHERE stream_id='domain:paper-independent' AND epoch=1""")[0][0] == c_head
            print("PASS original owner stopped at 8, other stream unchanged at 7", sha256(snapshot).hexdigest(), flush=True)
    until(lambda: not any(claim_pid(db, risk) for risk in ("paper-owner", "paper-independent")), "both claims released")
    assert query(db, """SELECT count(*) FROM myrmeon_journal.journal_events
                         WHERE event_type='FILL_APPLIED'""")[0][0] == 2


def check_namespace(root, db):
    """Exercise real competing Service/Journal processes in the disposable fixture."""
    from concurrent.futures import ThreadPoolExecutor
    import socket
    from verify_journal_service_restart import endpoint, frame

    assert query(db, "SELECT current_database(), host(inet_server_addr())")[0][:] == ["interval_test", "127.0.0.1"]

    def lane_for(label, namespace, account=ACCOUNT, ranged=False):
        lane, _, _ = prepare(root, label, "paper-" + label, account=account)
        cfg = read(lane / "service.json")
        cfg["client_namespace"] = namespace
        if ranged:
            cfg["recovery"]["paper_client_range"] = True
        save(lane / "service.json", cfg)
        return lane

    a = lane_for("first", "ab", ranged=True)
    b = lane_for("second", "ab")
    other = lane_for("independent", "ab", account="different-wallet")
    legacy = lane_for("legacy", "ab1")
    with ExitStack() as stack, ThreadPoolExecutor(max_workers=2) as pool:
        for lane in (a, b, other, legacy):
            stack.enter_context(peers(lane, ["venue", "journal"]))
        # The pre-upgrade approval is durable but its OMS row is missing.
        # A null array on a different receipt supplies no positive ID evidence.
        venue = read(legacy / "service.json")["domain"]["venue"]
        with closing(db.cursor()) as cursor:
            for seq, refs in enumerate((None, [dict(venue=venue, mode="PAPER", client_order_id="ab1-7")]), 1):
                payload = json.dumps(dict(payload=dict(receipt=dict(order_refs=refs))))
                cursor.execute("""INSERT INTO myrmeon_journal.journal_events
                    (stream_id,epoch,sequence,event_id,event_type,payload,logical_run,auth_generation,financial_revision)
                    VALUES ('domain:prior',1,%s,%s,'DECISION_ACCEPTED',%s::jsonb,'legacy',1,0)""",
                    (seq, sha256(payload.encode()).hexdigest(), payload))
            cursor.execute("""INSERT INTO myrmeon_journal.journal_streams
                (stream_id,epoch,durable_prefix,durable_digest) VALUES ('domain:prior',1,2,%s)""",
                (sha256(payload.encode()).hexdigest(),))
        failed_start(legacy, "service", (b"PAPER_CLIENT_NAMESPACE_CONFLICT",))

        def run(lane):
            program = read(lane / "supervisor.json")["components"]["service"]["program"]
            return subprocess.Popen([program, "--config", lane / "service.json"], stdout=subprocess.DEVNULL,
                stderr=subprocess.PIPE, stdin=subprocess.DEVNULL, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))

        processes = dict(zip((a, b), pool.map(run, (a, b))))
        try:
            until(lambda: all(p.poll() is not None or (lane / "service-ready.json").is_file()
                              for lane, p in processes.items()), "competing namespace owners")
            winner, = [lane for lane, p in processes.items() if p.poll() is None]
            loser = b if winner == a else a
            assert b"PAPER_CLIENT_NAMESPACE_CONFLICT" in processes[loser].communicate(timeout=5)[1]
            assert not (loser / "service-status.epoch").exists()
            assert query(db, "SELECT count(*) FROM myrmeon_journal.paper_namespace_owners")[0][0] == 1
            assert read(winner / "service-status.epoch")["paper_namespace_owner"]
            print("PASS different streams, one namespace owner", winner.parent.name, flush=True)
        finally:
            for p in processes.values():
                if p.poll() is None:
                    p.terminate()
                p.wait(timeout=8)
        failed_start(loser, "service", (b"PAPER_CLIENT_NAMESPACE_CONFLICT",))

        # Relay only the startup exchange and lose the first registration reply
        # after the real Journal has confirmed its insert.
        cfg = read(other / "service.json")
        upstream = endpoint(cfg["journal"]["addr"])
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            listener.settimeout(8)
            listener.listen()
            cfg["journal"]["addr"] = f"127.0.0.1:{listener.getsockname()[1]}"

            def lose_reply():
                with listener.accept()[0] as client, socket.create_connection(upstream, 8) as journal:
                    client.settimeout(8)
                    while True:
                        raw, request = frame(client)
                        journal.sendall(raw)
                        response, reply = frame(journal)
                        if request["type"] == "JOURNAL_PAPER_NAMESPACE":
                            assert reply["acquired"] is True
                            return
                        client.sendall(response)

            lost = pool.submit(lose_reply)
            failed_start(other, "service", (b"PAPER_CLIENT_NAMESPACE_UNVERIFIED",), cfg)
            lost.result(timeout=8)
        until(lambda: not claim_pid(db, "paper-independent"), "abandoned session released")
        path = other / "service-status.paper-namespace.json"
        pending = read(path)
        assert pending["completed"] is False
        # A copied preclaim at a different local location cannot adopt the row.
        alias = other / "copied"
        alias.mkdir()
        save(alias / path.name, pending)
        changed = dict(read(other / "service.json"), status_file=str(alias / "service-status.json"))
        failed_start(other, "service", (b"PAPER_CLIENT_NAMESPACE_EVIDENCE_CHANGED",), changed)
        until(lambda: not claim_pid(db, "paper-independent"), "copied attempt released")
        with peers(other, ["service"]):
            assert read(path) == dict(pending, completed=True)
            assert query(db, "SELECT count(*) FROM myrmeon_journal.paper_namespace_owners")[0][0] == 2
            assert query(db, """SELECT count(*) FROM myrmeon_journal.journal_events
                WHERE event_type='ORDER_INSTALLED'""")[0][0] == 0
        print("PASS legacy ID, distinct account, same-cut retry and copied adoption rejection", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--pg-bin", type=Path, required=True)
    parser.add_argument("--namespace-only", action="store_true")
    args = parser.parse_args()
    if not __debug__:
        parser.error("Assertions required")
    started = time.monotonic()
    with fixture(args) as (root, db):
        (check_namespace if args.namespace_only else check)(root, db)
    print("PASS PAPER stream and tape ownership, isolated cluster closed", round(time.monotonic()-started, 2))
