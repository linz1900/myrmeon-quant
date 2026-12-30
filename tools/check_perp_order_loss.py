"""Isolated USD-M replay cuts for check_owner_perp_funding.py --order-loss."""
from collections import Counter
from copy import deepcopy
from decimal import Decimal
import json
import os
from pathlib import Path
import subprocess
import time
from unittest.mock import patch

from check_supervised_execution import cli, pg, read, save, stop_test_supervisor


def retain(folder, name, value):
    if folder:
        with (folder / (name + ".json")).open("x", encoding="utf-8") as f:
            json.dump(value, f, sort_keys=True, indent=2)


def observe_commits(db):
    """Only in the new disposable cluster. Keep the last head written by each transaction."""
    assert db.autocommit
    c = db.cursor()
    c.execute("""SELECT current_database(), current_user, host(inet_server_addr()),
                 to_regnamespace('myrmeon_journal')""")
    assert tuple(c.fetchone()) == ("interval_test", "fixture", "127.0.0.1", None)
    # The native Journal adds its usual columns and maintains the watermark.
    # Nothing in the audit schema is copied into a recovery database.
    c.execute("CREATE SCHEMA myrmeon_journal")
    c.execute("""CREATE TABLE myrmeon_journal.journal_streams (
        stream_id text NOT NULL, epoch bigint NOT NULL, PRIMARY KEY(stream_id, epoch),
        durable_prefix bigint NOT NULL, durable_digest text NOT NULL,
        updated_at timestamptz NOT NULL DEFAULT now())""")
    c.execute("CREATE SCHEMA fixture_audit")
    c.execute("""CREATE TABLE fixture_audit.heads (
        transaction_id bigint, stream text, epoch bigint, n bigint, digest text, at_ns bigint,
        PRIMARY KEY(transaction_id, stream, epoch))""")
    c.execute("""CREATE FUNCTION fixture_audit.observe() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN
            INSERT INTO fixture_audit.heads VALUES (txid_current(), NEW.stream_id, NEW.epoch,
                NEW.durable_prefix, NEW.durable_digest, (extract(epoch FROM clock_timestamp()) * 1e9)::bigint)
            ON CONFLICT (transaction_id, stream, epoch) DO UPDATE SET
                n = excluded.n, digest = excluded.digest, at_ns = excluded.at_ns;
            RETURN NULL;
        END $$""")
    c.execute("""CREATE TRIGGER capture AFTER INSERT OR UPDATE OF durable_prefix, durable_digest
        ON myrmeon_journal.journal_streams FOR EACH ROW WHEN (NEW.epoch = 1)
        EXECUTE FUNCTION fixture_audit.observe()""")


def capture_openings(db, stream):
    """Read committed watermarks only. A rollback also discards the audit write."""
    c = db.cursor()
    c.execute("""SELECT h.epoch, h.n, h.digest, h.at_ns,
                 count(*) FILTER (WHERE e.event_type='ORDER_INSTALLED'),
                 count(*) FILTER (WHERE e.event_type='ORDER_TERMINAL')
                 FROM fixture_audit.heads h JOIN myrmeon_journal.journal_events e
                 ON e.stream_id=h.stream AND e.epoch=h.epoch AND e.sequence<=h.n
                 WHERE h.stream=%s AND h.epoch=1 AND h.n>0
                 GROUP BY h.transaction_id, h.stream, h.epoch ORDER BY h.n, h.at_ns""", (stream,))
    observed = {}
    for epoch, n, digest, at_ns, installed, terminal in c.fetchall():
        if installed == terminal and installed in (0, 1):
            observed[installed] = (stream, (epoch, n, digest), at_ns)
    assert set(observed) == {0, 1}, ("Missing original pre-order Journal watermarks", sorted(observed))
    return observed


def history(db, stream):
    cursor = db.cursor()
    cursor.execute("SELECT epoch, durable_prefix, durable_digest FROM myrmeon_journal.journal_streams "
                   "WHERE stream_id=%s ORDER BY epoch", (stream,))
    heads = [tuple(r) for r in cursor.fetchall()]
    cursor.execute("SELECT epoch, sequence, event_id, event_type, payload::text, logical_run, "
                   "auth_generation, financial_revision FROM myrmeon_journal.journal_events "
                   "WHERE stream_id=%s ORDER BY epoch,sequence", (stream,))
    return heads, [tuple(r) for r in cursor.fetchall()]


def replica(db, source, stream, epoch, heads, rows):
    """Provision empty tables for the paired Journal and Service, then copy selected rows only."""
    assert source["host"] == "127.0.0.1" and source["database"] == "interval_test"
    assert db.autocommit and epoch in range(2, 15)
    name = f"perp_cut_{epoch}"
    db.cursor().execute("CREATE DATABASE " + name)
    target = dict(source, database=name)
    with pg.connect(**target) as copy:
        cur = copy.cursor()
        cur.execute("CREATE SCHEMA myrmeon_journal")
        cur.execute("""CREATE TABLE myrmeon_journal.journal_streams (
            stream_id text NOT NULL, epoch bigint NOT NULL, PRIMARY KEY(stream_id, epoch),
            durable_prefix bigint NOT NULL, durable_digest text NOT NULL,
            updated_at timestamptz NOT NULL DEFAULT now())""")
        cur.execute("""CREATE TABLE myrmeon_journal.journal_events (
            stream_id text NOT NULL, epoch bigint NOT NULL, sequence bigint NOT NULL, event_id text NOT NULL,
            event_type text NOT NULL, payload jsonb NOT NULL, logical_run text NOT NULL, auth_generation bigint NOT NULL,
            financial_revision bigint NOT NULL, recorded_at timestamptz NOT NULL DEFAULT now(),
            PRIMARY KEY(stream_id, epoch, sequence))""")
        for head in heads:
            cur.execute("INSERT INTO myrmeon_journal.journal_streams VALUES (%s,%s,%s,%s,DEFAULT)",
                        (stream, *head))
        for row in rows:
            cur.execute("INSERT INTO myrmeon_journal.journal_events VALUES "
                        "(%s,%s,%s,%s,%s,%s::jsonb,%s,%s,%s,DEFAULT)", (stream, *row))
        assert history(copy, stream) == (heads, rows)
        copy.commit()
    return target


def status(out, control, epoch):
    view = control("--config", str(out/"control.json"), "--action", "status", "--performance", "historical")
    report = read(out/"supervisor-report.json")
    assert view["pid"] == report["components"]["service"]["pid"] and "worker" not in report["components"]
    assert view["restore_epoch"] == epoch and view["mode"] == "LIVE_CONTROLLED"
    assert view["stopped"] and view["gateway_stopped"]
    assert view["gateway_attempted"] == view["gateway_sent"] == 0
    fields = ("pid", "writer_instance_id", "restore_epoch", "restore_reason", "stopped", "gateway_stopped",
              "economic_restore_complete", "restore_durable_prefix", "live_durable_prefix",
              "gateway_attempted", "gateway_sent", "fills", "open_orders", "unresolved_settlement")
    return view, {k: view[k] for k in fields}


def check_history(peer, before, report, external=()):
    """Validate the signed read sequence and the exact set of unowned identities."""
    with peer.lock:
        pages = []
        inventory = []
        accounts = []
        public_marks = []
        for i, e in enumerate(peer.tape[before:]):
            assert e["method"] == "GET"
            target = e["raw_request_line"].split(" ")[1]
            path = target.split("?")[0]
            if path == "/fapi/v1/premiumIndex":
                # The monitor can request a public mark after both legs close.
                # The signed-only peer refuses it. No valuation comes from it.
                assert target in ("/fapi/v1/premiumIndex?symbol=BTCUSDT",
                                  "/fapi/v1/premiumIndex?symbol=ETHUSDT")
                assert not e["authenticated"] and e["response_status"] == 401
                public_marks.append(target)
                continue
            assert e["authenticated"], path
            if path == "/fapi/v3/account":
                assert e["response"]["controlledHistory"] == peer.manifest()
                accounts.append(i)
            elif path in ("/fapi/v1/allOrders", "/fapi/v1/userTrades"):
                assert e["response_status"] == 200
                assert (200, e["response"]) == peer.route("GET", path, e["params"])
                pages.append((i, path, e["params"]["symbol"], e["response"]))
            elif path in ("/fapi/v1/openOrders", "/fapi/v1/openAlgoOrders"):
                assert (e["response_status"], e["response"]) == (200, [])
                inventory.append((i, path))
            else:
                assert path != "/fapi/v1/order"
        assert sorted((path, symbol) for _, path, symbol, _ in pages) == [
            (path, symbol) for path in ("/fapi/v1/allOrders", "/fapi/v1/userTrades")
            for symbol in ("BTCUSDT", "ETHUSDT")], pages
        assert accounts and accounts[0] < pages[0][0] < pages[-1][0] < accounts[-1], (accounts, pages)
        assert {path for i, path in inventory if pages[-1][0] < i < accounts[-1]} == {
            "/fapi/v1/openOrders", "/fapi/v1/openAlgoOrders"}
        expected = (dict(status="UNVERIFIED") if peer.history_fault else
                    dict(status="OBSERVED", orders=len(peer.orders),
                         trades=sum(len(fills) for _, fills in peer.orders.values()),
                         external_orders=list(external)))
        assert report.get("usdm_history") == expected, (report.get("usdm_history"), expected)
        return dict(accounts=accounts, pages=pages, open_inventory=inventory, manifest=peer.manifest(),
                    rejected_public_marks=public_marks)


def confirm(out, svc, control, epoch, folder, peer, before, reverse):
    assert not Path(svc["recovery"]["venue_tape"]).exists()
    view, observed = status(out, control, epoch)
    proof = read(out/"service-status.recovery.json")
    assert proof["current_epoch"] == epoch and proof["reconciled_in_memory"]
    assert proof["liability_recovery"]["native_collector_ran"]
    assert view["fills"] == len(peer.orders) and view["open_orders"] == 0
    extra = {}
    if reverse:
        extra["reads"] = check_history(peer, before, proof)
        extra["usdm_history"] = proof["usdm_history"]
    assert proof["liability_recovery"]["expected_order_count"] == 0
    assert proof["recovery_proof"]["account_history"] and not proof["recovery_proof"]["reverse_inventory"]
    assert not proof["witness_differences"] and view["economic_restore_complete"]
    retain(folder, f"intact-{epoch}", dict(status=observed, proof=proof["recovery_proof"],
           native_collector=True, local_orders=proof["liability_recovery"]["expected_order_count"],
           digest=proof["durable_digest"], performance=view["strategy_performance"], **extra))


def expected_gaps(books, keep, reverse):
    # The exchange has both terminal orders. Only fills in the old prefix
    # could already have consumed commission and moved cash into margin.
    local = {json.loads(r[4])["payload"]["client_order_id"] for r in keep if r[3] == "FILL_APPLIED"}
    assert local < set(books)
    unknown = []
    external = accounted = Decimal(10000)
    gaps = ["funding batch: conflict: funding does not reconcile to the USD-M wallet"]
    for client, (order, (trade,)) in books.items():
        assert order["status"] == "FILLED" and order["orderId"] == trade["orderId"]
        assert order["symbol"] == trade["symbol"] and trade["commissionAsset"] == "USDT"
        fee = Decimal(trade["commission"])
        external -= fee
        if client in local:
            accounted -= fee
        else:
            if reverse:
                unknown.append(dict(symbol=order["symbol"], order_id=str(order["orderId"]),
                                    trade_ids=[str(trade["id"])], disposition="EXTERNAL"))
            qty = Decimal(trade["qty"])
            margin = qty * Decimal(trade["price"]) / 5
            gaps.append(f'{trade["symbol"]} external position {qty}, margin {margin}; accounted 0, 0')
    gaps.append(f"USDT external {external}, accounted {accounted}")
    unknown.sort(key=lambda row: row["symbol"])
    messages = [f'LIABILITY_COLLECTION: USD_M_EXTERNAL_ORDER {r["symbol"]}:{r["order_id"]}' for r in unknown]
    return messages + sorted(gaps), len(local), unknown


def probe(out, svc, peer, control, stream, db, evidence, folder, reverse=False):
    opening_heads = capture_openings(db, stream)
    journal = read(out/"journal.json")
    source = journal["pg"]
    assert source == svc["recovery"]["pg"] and source == read(out.parent/"test.json")["pg"]
    assert svc["mode"] == "LIVE_CONTROLLED" and svc["venue"]["addr"] == peer.address
    assert peer.address.startswith("127.0.0.1:") and not Path(svc["recovery"]["venue_tape"]).exists()
    heads, rows = history(db, stream)
    assert heads == [(1, len(rows), rows[-1][2])]
    assert [r[1] for r in rows] == list(range(1, len(rows) + 1))
    with peer.lock:
        books, payments = deepcopy(peer.orders), deepcopy(peer.published)
        writes = [e for e in peer.tape if e["method"] != "GET"]
    assert len(books) == len(writes) == 2 and {o["symbol"] for o, _ in books.values()} == {"BTCUSDT", "ETHUSDT"}
    assert all(e["authenticated"] and e["method"] == "POST" for e in writes)
    tape = [json.loads(line) for line in (out/"peer-copy"/"peer-trades.jsonl").read_text().splitlines()]
    assert len(tape) == 2 and {r["payload"]["client_order_id"] for r in tape} == set(books)
    assert len(evidence["positions"]) == 2 and len(evidence["settlements"]) == 4
    events = [json.loads(row[4]) for row in rows]
    print("Journal", len(events), Counter(e["type"] for e in events), flush=True)
    kinds = {"ORDER_INSTALLED", "RESERVATION_RELEASED", "TRANSPORT_INSTALLED",
             "ORDER_SENT", "ORDER_ACKNOWLEDGED", "FILL_APPLIED", "ORDER_TERMINAL"}
    removed = {row[1] for row, event in zip(rows, events)
               if row[3] in kinds or event.get("order_ref") or any(client in row[4] for client in books)
               or (row[3] == "DECISION_ACCEPTED" and event["payload"]["receipt"]["order_refs"])}
    assert sum(row[1] in removed and row[3] == "DECISION_ACCEPTED" for row in rows) == 2
    print("Journal order sequences", sorted(removed), flush=True)
    fills = [r for r in rows if r[3] == "FILL_APPLIED"]
    assert len(fills) == 2 and sum(r[3] == "ORDER_INSTALLED" for r in rows) == 2
    remaining = [r for r in rows if r[1] not in removed]
    assert not any(client in r[4] for client in books for r in remaining)
    windows = [e for e in events if e["payload"].get("disposition") == "USD_M_FUNDING_WINDOW"]
    assert windows[-1]["sequence"] > max(removed)
    assert windows[-1]["payload"]["rows"] == evidence["settlements"]
    assert [v["id"] for v in evidence["settlements"]] == ["11", "12", "13", "14"]
    assert sum(Decimal(row["amount"]) for row in evidence["settlements"]) == 0
    assert all(e["sequence"] not in removed for e in windows)
    retain(folder, "original", dict(orders=books, exchange_trades=tape, income=payments, account=evidence,
           head=heads[0], omitted=sorted(removed), observed_openings=opening_heads,
           events=[dict(sequence=e["sequence"], event_id=e["event_id"], type=e["type"],
                        disposition=e["payload"].get("disposition")) for e in events]))
    cuts = [("single-fill", heads, [r for r in rows if r != fills[0]], "RESTORE_FAILED"),
            ("all-orders", heads, remaining, "RESTORE_FAILED"),
            ("all-orders-no-watermark", [], remaining, "NO_DURABLE_PREFIX"),
            ("empty", [], [], "NO_DURABLE_PREFIX")]
    for count in (0, 1):
        domain, opening, at_ns = opening_heads[count]
        _, n, digest = opening
        assert domain == stream and n < len(rows) and rows[n - 1][2] == digest
        assert sum(r[3] == "ORDER_INSTALLED" for r in rows[:n]) == count
        assert sum(r[3] == "FILL_APPLIED" for r in rows[:n]) == count
        assert sum(r[3] == "ORDER_TERMINAL" for r in rows[:n]) == count
        if count == 0:
            assert n < min(removed)
        assert at_ns < evidence["cutoff_ns"]
        cuts.append((f"before-order-{count+1}", [opening], rows[:n], "VENUE_RECONCILIATION_INCOMPLETE"))
    faults = ("missing-order", "changed-fee", "reindexed-fee", "missing-pin", "wrong-account")
    lost = ("common-omission", "unbooked-fee")
    if reverse:
        from spot_archive_custody import digest
        pin_key = "MYRMEON_RV1_USDM_EXECUTIONS"
        original_pin = os.environ[pin_key]
        _, early, _ = opening_heads[0]
        cuts.extend((fault, [early], rows[:early[1]], "VENUE_RECONCILIATION_INCOMPLETE") for fault in lost)
        cuts.extend((fault, heads, rows, "VENUE_RECONCILIATION_INCOMPLETE") for fault in faults)
    writers = {read(out/"service-status.json")["writer_instance_id"]}
    popen = subprocess.Popen
    for epoch, (label, marks, keep, reason) in enumerate(cuts, 2):
        target = replica(db, source, stream, epoch, marks, keep)
        save(out/"journal.json", dict(journal, pg=target))
        save(out/"service.json", dict(svc, recovery=dict(svc["recovery"], pg=target)))
        print("CUT", label, "epoch", epoch, "rows", len(keep), "watermarks", len(marks), flush=True)
        fault = label if label in faults + lost else None
        peer.history_fault = "reindexed-fee" if fault == "unbooked-fee" else fault
        extra = {}
        before = len(peer.tape)
        restarted = []

        def spawn(cmd, *args, **kwargs):
            if reverse and Path(cmd[0]).stem == "myrmeon-supervisor":
                env = dict(kwargs.get("env") or os.environ)
                assert env[pin_key] == original_pin
                if fault == "missing-pin":
                    del env[pin_key]
                elif fault == "wrong-account":
                    env[pin_key] = digest(dict(schema="controlled-usdm-executions/1", venue=svc["domain"]["venue"],
                        account="other-fixture", quote=svc["quote"], risk_domain=svc["domain"]["risk_domain"],
                        logical_run=svc["logical_run"], symbols=peer.manifest()["symbols"]))
                    assert env[pin_key] != original_pin
                kwargs["env"] = env
            child = popen(cmd, *args, **kwargs)
            if Path(cmd[0]).stem == "myrmeon-supervisor":
                restarted.append(child)
            return child

        try:
            try:
                with patch.object(subprocess, "Popen", spawn):
                    cli["resume_owner"](out)
            except ValueError as error:
                assert reason in str(error), str(error)
            else:
                raise AssertionError("Unexpected recovery of incomplete USD-M records")
            child, = restarted
            assert child.poll() is None and read(out/"supervisor-report.json")["pid"] == child.pid
            view, observed = status(out, control, epoch)
            assert observed["writer_instance_id"] not in writers
            writers.add(observed["writer_instance_id"])
            assert not view["economic_restore_complete"] and view["restore_reason"] == reason
            assert "strategy_performance" not in view
            detail = read(out/"service-status.recovery.json")
            assert detail["reason"] == reason
            gap = None
            differences = detail.get("witness_differences", [])
            if reason == "VENUE_RECONCILIATION_INCOMPLETE":
                print("Differences", label, differences, flush=True)
                assert detail["durable_prefix"] == len(keep) and detail["durable_digest"] == marks[0][2]
                assert detail["liability_recovery"]["native_collector_ran"]
                assert detail["liability_recovery"]["expected_order_count"] == 0
                assert detail["external_order_count"] == 0
                if fault in lost:
                    gaps, known, unknown = expected_gaps(books, keep, False)
                    assert known == 0 and not unknown
                    gaps.insert(0, "LIABILITY_COLLECTION: USD_M_HISTORY_UNVERIFIED")
                elif fault:
                    gaps, known, unknown = ["LIABILITY_COLLECTION: USD_M_HISTORY_UNVERIFIED"], len(books), []
                else:
                    gaps, known, unknown = expected_gaps(books, keep, reverse)
                if reverse:
                    extra["reads"] = check_history(peer, before, detail, unknown)
                    extra["usdm_history"] = detail["usdm_history"]
                assert differences == gaps, (differences, gaps)
                assert view["fills"] == known and view["unresolved_settlement"] is (fault is None or fault in lost)
                assert not detail["recovery_proof"]["reverse_inventory"]
                assert detail["recovery_proof"]["account_history"] is (fault in faults)
                assert not detail["liability_recovery"]["complete"]
            else:
                assert not differences and view["fills"] == view["open_orders"] == 0
                assert view["restore_durable_prefix"] == 0
            if reason == "RESTORE_FAILED":
                gap = f"expected {len(rows)} stored rows (absolute sequences 1..={len(rows)}), found {len(keep)}"
                assert detail["current_epoch"] == epoch and gap in detail["error"]
                assert "durable prefix gap for stream " + stream in detail["error"]
            time.sleep(1.3)
            later, again = status(out, control, epoch)
            assert again["writer_instance_id"] == observed["writer_instance_id"]
            assert not later["economic_restore_complete"] and "strategy_performance" not in later
            assert again["restore_reason"] == reason and later["fills"] == view["fills"]
        finally:
            for child in restarted:
                stop_test_supervisor(child)
        with pg.connect(**target) as copy:
            after_heads, after_rows = history(copy, stream)
        assert after_rows[:len(keep)] == keep and after_heads[:len(marks)] == marks
        added = [json.loads(r[4])["payload"] for r in after_rows[len(keep):]]
        if reason == "VENUE_RECONCILIATION_INCOMPLETE":
            print("Journal additions", label, [r.get("disposition") for r in added], flush=True)
            assert [r["disposition"] for r in added] == ["ACCOUNT_DIFFERENCES"]
            # The economic Journal only records wallet differences. Collector
            # issues are independent diagnostics in the recovery report.
            wallet_gaps = [d for d in differences if not d.startswith("LIABILITY_COLLECTION: ")]
            assert added[0]["witness"] == evidence and added[0]["differences"] == wallet_gaps
            assert after_heads[-1] == (epoch, len(keep) + 1, after_rows[-1][2])
            assert later["live_durable_prefix"] == len(keep) + 1
        else:
            assert not added
            assert all(h[0] == epoch and h[1:] == (marks[0][1:] if marks else (0, "0" * 64))
                       for h in after_heads[len(marks):])
        assert history(db, stream) == (heads, rows)
        assert read(out/"peer-account.json") == evidence
        with peer.lock:
            assert peer.orders == books and peer.published == payments
            assert peer.axes() == evidence["positions"] and peer.holdings() == evidence["balances"]
            assert [e for e in peer.tape if e["method"] != "GET"] == writes
            queries = Counter()
            for e in peer.tape[before:]:
                assert e["method"] == "GET" and e["authenticated"]
                path = e["raw_request_line"].split(" ")[1].split("?")[0]
                queries[path] += 1
                if path in ("/fapi/v3/account", "/fapi/v3/positionRisk", "/fapi/v3/balance"):
                    assert (e["response_status"], e["response"]) == peer.route("GET", path, e["params"])
            assert queries["/fapi/v3/account"] and queries["/fapi/v3/positionRisk"]
            if not reverse or reason != "VENUE_RECONCILIATION_INCOMPLETE":
                assert not any(path in queries for path in ("/fapi/v1/userTrades", "/fapi/v1/order", "/fapi/v1/allOrders"))
                assert "usdm_history" not in detail
        retain(folder, label, dict(status=again, heads_before=marks, heads_after=after_heads,
               proof=detail.get("recovery_proof"), native_collector=detail.get("liability_recovery", {}).get("native_collector_ran"),
               external_order_count=detail.get("external_order_count"),
               retained=[r[1] for r in keep], gap=gap if marks else None, peer_reads=queries,
               local_events_added=len(added), differences=differences, peer_writes=0, **extra))
        print("PASS", label, reason, "no new order, settlement or balance change", flush=True)
    peer.history_fault = None
    save(out/"journal.json", journal)
    save(out/"service.json", svc)
    return len(cuts) + 2
