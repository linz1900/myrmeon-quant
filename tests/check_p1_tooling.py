"""Pure checks for the P1 M3 loopback tooling; no PG, binaries or real network.

Covers:
* R1 resource-case derivation (including the 999/10, stale-coverage and 9.58 cases)
* T07a offline C3 replay (restart after 12, duplicate/reverse delivery, late fills)
* raw user-channel WSS: TLS on localhost with the existing test CA, auth frame,
  PING/PONG, order+trade frame fields, independent REST/receipt/balance visibility,
  and no synthetic credential in peer logs.
"""
import base64
import copy
import hashlib
import json
import os
import socket
import ssl
import struct
import sys
import tempfile
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path[:0] = [str(ROOT / "tools"), str(ROOT / "mcp"), str(ROOT / "release/runtime")]

TLS = ROOT / "native/myrmeon-runtime/tests/binance_fixture"
FIXTURES = ROOT / "tools/fixtures"


def save(path, value):
    path.write_text(json.dumps(value), encoding="utf-8")


def recv_exact(sock, count):
    data = b""
    while len(data) < count:
        chunk = sock.recv(count - len(data))
        if not chunk:
            raise EOFError("socket closed")
        data += chunk
    return data


def ws_client(port, timeout=8):
    ctx = ssl.create_default_context(cadata=(TLS / "ca.der").read_bytes())
    # The repository's pre-existing test certificate predates Python 3.13's
    # strict X.509 checks (no Authority Key Identifier); keep CA verification
    # required but do not require that optional extension from this fixture.
    if hasattr(ssl, "VERIFY_X509_STRICT"):
        ctx.verify_flags &= ~ssl.VERIFY_X509_STRICT
    raw = socket.create_connection(("localhost", port), timeout=timeout)
    sock = ctx.wrap_socket(raw, server_hostname="localhost")
    sock.settimeout(timeout)
    key = base64.b64encode(os.urandom(16)).decode()
    request = ("GET /ws/user HTTP/1.1\r\nHost: localhost:%d\r\nUpgrade: websocket\r\n"
               "Connection: Upgrade\r\nSec-WebSocket-Key: %s\r\nSec-WebSocket-Version: 13\r\n\r\n"
               % (port, key))
    sock.sendall(request.encode())
    response = b""
    while b"\r\n\r\n" not in response:
        response += sock.recv(4096)
    assert response.startswith(b"HTTP/1.1 101"), response[:80]
    return sock


def ws_send_text(sock, text):
    payload = text.encode("utf-8")
    mask = os.urandom(4)
    head = bytearray([0x81])
    size = len(payload)
    if size < 126:
        head.append(0x80 | size)
    elif size < 65536:
        head.append(0x80 | 126)
        head += struct.pack(">H", size)
    else:
        head.append(0x80 | 127)
        head += struct.pack(">Q", size)
    head += mask
    sock.sendall(bytes(head) + bytes(payload[i] ^ mask[i % 4] for i in range(size)))


def ws_recv_frame(sock):
    first, second = recv_exact(sock, 2)
    fin, opcode = bool(first & 0x80), first & 0x0F
    size = second & 0x7F
    if size == 126:
        size = struct.unpack(">H", recv_exact(sock, 2))[0]
    elif size == 127:
        size = struct.unpack(">Q", recv_exact(sock, 8))[0]
    payload = recv_exact(sock, size) if size else b""
    return fin, opcode, payload


def wait_for(predicate, timeout=5.0, interval=0.02):
    deadline = time.monotonic() + timeout
    value = predicate()
    while not value:
        if time.monotonic() >= deadline:
            return value
        time.sleep(interval)
        value = predicate()
    return value


def check_cli(harness, fixtures):
    """Exercise the actual entry point without loading any live modules."""
    import contextlib
    import io
    with tempfile.TemporaryDirectory(prefix="p1-cli-test-") as tmp:
        for i, (case, extra, expected) in enumerate([
                (",", [], 2), ("  ", [], 2), ("R0", [], 2),
                ("R1,T07a", [], 2), ("R1,T07a", ["--require-observed"], 2),
                ("R1", [], 2), ("T07a", [], 2),
                ("all", [], 2), ("all", ["--allow-pending"], 2),
                ("INVENTORY", [], 2), ("INVENTORY", ["--mode", "single"], 2),
                ("INVENTORY", ["--allow-pending"], 2), ("P,INVENTORY", [], 2),
                ("INVENTORY_OPEN", [], 2), ("INVENTORY_OPEN", ["--mode", "single"], 2),
                ("INVENTORY_OPEN", ["--allow-pending"], 2), ("ROUND3", [], 2),
                ("INVENTORY_ALL", [], 2), ("I6_OPEN", [], 2),
                ("i6_open,i7_open", [], 2),
                ("P", ["--samples", "0"], 2), ("P", ["--phases", "mid,mid"], 2),
                ("P", ["--poll-ms", "0"], 2), ("T01,T02,T03,T04,T05,T06,T08", [], 2)]):
            out = Path(tmp) / str(i)
            argv = ["--cases", case, "--fixtures", str(fixtures), "--out", str(out)] + extra
            with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
                try:
                    code = harness.main(argv)
                except SystemExit as exc:
                    code = exc.code
            assert code == expected, (argv, code)
            counts = {}
            if out.exists():
                m = harness.load_json(out / "manifest.json")
                assert m["return_code"] == code and m["coverage"]["rows_complete"], m
                counts = m["status_counts"]
                assert not counts.get("OBSERVED_PASS")
                if case == "INVENTORY":
                    assert m["selected_cases"] == ["I6", "I7"] and counts == {"PENDING": 2}
                if case in ("INVENTORY_OPEN", "ROUND3", "i6_open,i7_open"):
                    assert m["selected_cases"] == ["I6_OPEN", "I7_OPEN"] and counts == {"PENDING": 2}
                if case == "INVENTORY_ALL":
                    assert m["selected_cases"] == ["I6", "I7", "I6_OPEN", "I7_OPEN"]
                    assert counts == {"PENDING": 4}
                if case == "I6_OPEN":
                    assert m["selected_cases"] == ["I6_OPEN"] and counts == {"PENDING": 1}
                if case == "all":
                    assert "R0" in m["selected_cases"] and len(m["coverage"]["missing_live"]) == 11
                    assert counts == {"DERIVED": 9, "OFFLINE_PASS": 8,
                                      "NOT_IMPLEMENTED": 10, "PENDING": 1}, counts
                if case == "R1,T07a":
                    assert counts == {"DERIVED": 9, "OFFLINE_PASS": 8, "NOT_IMPLEMENTED": 2}
                    # model rows and real-observation rows are separate requirements
                    assert m["coverage"]["model_only_cases"] == ["R1", "T07a"]
                    assert {"R1", "T07a"} <= set(m["coverage"]["required_live_cases"])
                    assert set(m["coverage"]["missing_live"]) == {"R1", "T07a"}
                if case == "R1":
                    assert counts == {"DERIVED": 9, "NOT_IMPLEMENTED": 1}
                if case == "T07a":
                    assert counts == {"OFFLINE_PASS": 8, "NOT_IMPLEMENTED": 1}
            print("CLI", repr(case), extra, "exit", code, counts)
    # Round-3 aliases: old INVENTORY is untouched; open-remainder names map to
    # the new pair and ROUND3 remains a mutable alias owned by round-3 root.
    assert harness.normalize_cases("INVENTORY") == ["I6", "I7"]
    assert harness.normalize_cases("INVENTORY_OPEN") == ["I6_OPEN", "I7_OPEN"]
    assert harness.normalize_cases("openremainder") == ["I6_OPEN", "I7_OPEN"]
    assert harness.normalize_cases("ROUND3") == harness.ROUND3_CASES
    assert harness.normalize_cases("INVENTORY_ALL") == ["I6", "I7", "I6_OPEN", "I7_OPEN"]
    assert harness.normalize_cases("i6_open,i7_open") == ["I6_OPEN", "I7_OPEN"]
    assert harness.OPEN_INVENTORY_CASES == {"I6_OPEN": 6, "I7_OPEN": 7}
    assert harness.ALL_INVENTORY_CASES == {"I6": 6, "I7": 7, "I6_OPEN": 6, "I7_OPEN": 7}
    args = harness.build_parser().parse_args(["--out", ".", "--samples", "2"])
    context = {"args": args, "selected": ["P"], "case_rows": []}
    for variant in ["prewake_probe", "phase=after_poll lane=on sample=0",
                    "phase=after_poll lane=off sample=0", "phase=after_poll lane=off sample=1"]:
        context["case_rows"].append(dict(case_id="P", variant=variant, status="OBSERVED_PASS"))
    assert not harness._coverage(context)["rows_complete"]
    context["case_rows"].append(dict(case_id="P", variant="phase=after_poll lane=on sample=1",
                                     status="OBSERVED_PASS"))
    assert harness._coverage(context)["rows_complete"]
    context["case_rows"].append(context["case_rows"][-1])
    assert not harness._coverage(context)["rows_complete"]
    assert harness._order_query_has_fill({"result": {"size_matched": "6.00"}}, 6)
    assert not harness._order_query_has_fill({"result": {"size_matched": "6.1"}}, 6)

    # A model row can never satisfy the live row of R1/T07a; the live row can
    # never be DERIVED/OFFLINE_PASS either.  Both are separate expected rows.
    model_args = harness.build_parser().parse_args(["--out", ".", "--cases", "R1,T07a"])
    model_ctx = {"args": model_args, "selected": ["R1", "T07a"], "case_rows": []}
    model_ctx["case_rows"] += [dict(case_id="R1", variant=v, status="DERIVED")
                               for v in harness.MODEL_VARIANTS["R1"]]
    model_ctx["case_rows"] += [dict(case_id="T07a", variant=v, status="OFFLINE_PASS")
                               for v in harness.MODEL_VARIANTS["T07a"]]
    cover = harness._coverage(model_ctx)
    assert cover["rows_complete"] is False, cover  # the live rows are still missing
    assert cover["missing_live"] == ["R1", "T07a"], cover
    assert cover["model_only_cases"] == ["R1", "T07a"] and cover["required_live_cases"] == ["R1", "T07a"]
    assert set(cover["missing"]) == {("R1", "live_resource_boundary"),
                                     ("T07a", "live_pending_recovery")}
    model_ctx["case_rows"] += [
        dict(case_id="R1", variant="live_resource_boundary", status="NOT_IMPLEMENTED"),
        dict(case_id="T07a", variant="live_pending_recovery", status="NOT_IMPLEMENTED")]
    cover = harness._coverage(model_ctx)
    assert cover["rows_complete"] is True and cover["missing_live"] == ["R1", "T07a"], cover
    # A DERIVED/OFFLINE_PASS status on a live row is invalid masquerading.
    fake = [dict(row) for row in model_ctx["case_rows"]]
    next(row for row in fake if row["variant"] == "live_resource_boundary")["status"] = "OFFLINE_PASS"
    assert harness._coverage(dict(model_ctx, case_rows=fake))["invalid_statuses"] == ["OFFLINE_PASS"]
    # A fake OBSERVED status on a model row cannot make R1 look live.
    fake = [dict(row) for row in model_ctx["case_rows"]]
    next(row for row in fake if row["variant"] == "fresh")["status"] = "OBSERVED_PASS"
    cover = harness._coverage(dict(model_ctx, case_rows=fake))
    assert "OBSERVED_PASS" in cover["invalid_statuses"] and not cover["rows_complete"]
    # Once a genuine OBSERVED live row exists it is no longer listed missing.
    fake = [dict(row) for row in model_ctx["case_rows"]]
    next(row for row in fake if row["variant"] == "live_resource_boundary")["status"] = "OBSERVED_PASS"
    cover = harness._coverage(dict(model_ctx, case_rows=fake))
    assert cover["missing_live"] == ["T07a"], cover
    print("PASS missing/complete/duplicate sample matrix and exact decimal comparison")


def _archive_inputs(read, path):
    from types import SimpleNamespace
    load = lambda name: json.loads(read(path + name))
    s, = load("samples.json")
    rows = [json.loads(line) for line in read(path + "peer.jsonl").splitlines()]
    generated, = (r["p1_fill_generated"] for r in rows if "p1_fill_generated" in r)
    t = s["t0_perf_ns"]
    return dict(
        rows=rows, journal_rows=load("journal-events.json"), service=load("service-status.json"),
        h1_status=load("h1.json") if s["lane"] == "on" else {}, lane=s["lane"],
        args=SimpleNamespace(hint_events=",".join(s["hint_events"]), hint_status=s["hint_status"],
                             poll_ms=s["poll_ms"]), order_id=s["order_id"],
        venue_order_id=s["venue_order_id"], t0=t, fill_info=generated, fill_tx=s["fill_tx"],
        trade_id=s["trade_id"], expected_matched=6, trigger_written=t,
        last_before=None, submit_started=s["submit_started_perf_ns"],
        submit_returned=s["submit_returned_perf_ns"], ack_observed=None,
        after_fill_observed=s["fill_applied_perf_ns"],
        status_after_fill_observed=t + round(s["t_status_after_fill_rel_ms"] * 1e6),
        final={}, final_row=dict(quantity=s["quantity_after"], filled=s["order_filled_after"],
                                 state=s["final_state"]), cancel_perf=s["cancel_perf_ns"], archived=True)


def _synthetic_strict_input(base):
    """Fill missing v2 fields in a copy for unit checks only. Never exported as a live run."""
    from copy import deepcopy
    case = deepcopy(base)
    case["archived"] = False
    if case["lane"] == "on":
        case["h1_status"].update(subscribed=True, auth_rejections=0, stream_gaps=0,
                                 stream_dropped=0, status_errors=0)
    rows = case["rows"]
    post = next(r for r in rows if "post" in r)
    rows.insert(rows.index(post), dict(p1_post_attempt=True, started_perf_ns=post["started_perf_ns"],
                                        received_perf_ns=post["received_perf_ns"]))
    for row in rows:
        if row.get("method") == "eth_getBlockByNumber" and row["received_perf_ns"] < case["t0"]:
            row["result"].update(number="0x63", hash="0x" + "ba" * 32)
            if row["params"][0] == "0x64":
                row["params"][0] = "0x63"
        if row.get("method") == "eth_call" and row["received_perf_ns"] < case["t0"]:
            row["params"][1] = "0x63"
        if row.get("get", "").startswith("/data/trades"):
            for trade in row["result"]["data"]:
                trade["taker_order_id"] = "0x" + "12" * 32
    case["final_row"].update(id=case["order_id"], venue_order_id=case["venue_order_id"],
                             cancelable=False)
    case["final"] = dict(orders=[case["final_row"]], funds_reserved=False)
    case["partial"] = dict(orders=[dict(case["final_row"], state="PARTIALLY_FILLED", cancelable=True)],
                           funds_reserved=True)
    return case


def check_negative_controls(harness, base):
    from copy import deepcopy
    analyze = harness.analyze_prewake_sample
    label = "archive" if base["archived"] else "synthetic-v2"
    good = analyze(**base)
    assert good["verdict"] == ("ARCHIVE_ONLY" if base["archived"] else "PASS"), good

    def reject(name, check, **overrides):
        result = analyze(**dict(base, **overrides))
        assert result["verdict"] == "FAIL" and check in result["failed_checks"], (name, result)
        print(label, "REJECT", name, check)

    rows, journal = base["rows"], base["journal_rows"]
    reject("no POST", "one_post", rows=[r for r in rows if "post" not in r])
    reject("foreign POST", "one_post", rows=rows + [{"post": {"id": "reissued-id"}}])
    reject("no receipt/trades", "receipt_and_finality", rows=[
        r for r in rows if r.get("method") != "eth_getTransactionReceipt"
        and not r.get("get", "").startswith("/data/trades")])
    changed = deepcopy(journal)
    changed[6]["payload"].update(fee="999", native_trade_id="wrong")
    reject("wrong fee/ID", "exact_fill_economics", journal_rows=changed)
    changed = deepcopy(journal)
    changed[-1] = deepcopy(changed[6])
    changed[-1]["payload"].update(qty=1, fill_ref="second")
    reject("extra fill", "fill_once", journal_rows=changed)
    for ms, reason in ((1, "evidence_before_journal"), (2010, "early_resolution_if_requested")):
        changed = deepcopy(journal)
        changed[6]["observed_perf_ns"] = base["t0"] + ms * 1_000_000
        reject("journal +%dms" % ms, reason, journal_rows=changed)
    reject("only fill in Journal", "ordered_journal", journal_rows=[journal[6]])
    reject("off with private traffic", "private_channel", lane="off")
    if base["archived"]:
        return
    reject("unaccepted attempt", "post_attempt", rows=rows + [
        dict(p1_post_attempt=True, started_perf_ns=1, received_perf_ns=2)])
    reject("no block reads", "receipt_and_finality",
           rows=[r for r in rows if r.get("method") != "eth_getBlockByNumber"])
    for key, value in (("removed", True), ("logIndex", "0x6"), ("data", "0x")):
        changed = deepcopy(rows)
        next(r for r in changed if r.get("method") == "eth_getTransactionReceipt")["result"]["logs"][0][key] = value
        reject("bad receipt " + key, "receipt_and_finality", rows=changed)
    changed = deepcopy(journal)
    changed[-1]["event"]["payload"]["released"] = changed[-1]["payload"]["released"] = "2.39"
    reject("wrong release", "terminal_release", journal_rows=changed)
    reject("reserved after cancel", "strict_status_pair", final=dict(base["final"], funds_reserved=True))
    changed = deepcopy(rows)
    next(r for r in changed if "p1_wss_hint_sent" in r)["p1_wss_hint_sent"]["clients"] = []
    reject("empty client list", "hints_delivered", rows=changed)
    changed = deepcopy(rows)
    next(r["result"]["data"][0] for r in changed if r.get("get", "").startswith("/data/trades")
         and r["result"]["data"])["taker_order_id"] = base["venue_order_id"]
    reject("ambiguous maker/taker", "receipt_source", rows=changed)
    reject("private stream gap", "clean_subscription", h1_status=dict(base["h1_status"], stream_gaps=1))
    call = deepcopy(next(r for r in rows if r.get("method") == "eth_call"))
    call["result"] = "0x1"
    reject("mutable balance history", "immutable_block_reads", rows=rows + [call])
    changed = deepcopy(base["service"])
    changed["responsibilities"]["positions"][0]["quantity"] = "5"
    reject("wrong position", "durable_final_balance", service=changed)


def check_archive(harness, path):
    import zipfile
    digest = "d22fe43c1f1d84fb6d12a9ecb54de02028b44e11ecdf681a2e25f05e4685d423"
    if harness.sha256_file(path) != digest:
        raise ValueError("expected the original 265de19 integrated evidence ZIP")
    with zipfile.ZipFile(path) as z:
        names = {n.replace(chr(92), "/").removeprefix("p1-evidence/"): n for n in z.namelist()}
        roots = sorted(n.removesuffix("peer.jsonl") for n in names if n.endswith("/peer.jsonl"))
        assert len(roots) == 8
        for root in roots:
            base = _archive_inputs(lambda name: z.read(names[name]), root)
            result = harness.analyze_prewake_sample(**base)
            print(root, result["verdict"], result.get("failed_checks"), result.get("classification"))
            assert result.get("evidence_ok"), result
            assert result["verdict"] == ("FAIL" if "final-stale/" in root else "ARCHIVE_ONLY")
            assert harness.analyze_prewake_sample(**dict(base, archived=False))["verdict"] == "FAIL"
            strict = _synthetic_strict_input(base)
            synthetic = harness.analyze_prewake_sample(**strict)
            assert synthetic["verdict"] == ("FAIL" if "final-stale/" in root else "PASS"), synthetic
            if "final-P/raw/P/after_poll/on/" in root:
                check_negative_controls(harness, base)
                check_negative_controls(harness, strict)
    print("PASS 8 archive replays, 9 archive negatives, 8 synthetic strict controls and 21 negatives")


def check_peer_roles_and_chain(peer_mod, harness):
    """E04/E05: own maker/taker separation, two own orders in one tx, immutable
    chain cuts and an explicit no-change finalized block advance.
    """
    condition = "0x" + "00" * 32
    with tempfile.TemporaryDirectory(prefix="p1-role-test-") as tmp:
        tmp = Path(tmp)

        def witness_for(name, p1cfg):
            directory = tmp / name
            directory.mkdir()
            save(directory / "peer.json", dict(
                version="v2", negative_risk=False, asset_id="512",
                fixture_claims={"512": condition}, condition=condition,
                case="full", tif="GTC", p1=p1cfg))
            return peer_mod.Witness(directory)

        def order(oid, *, sale=False):
            return {"id": oid, "metadata": "0x" + "cd" * 32, "tx": "0x" + "ef" * 32,
                    "exchange": "0x" + "12" * 20, "shares": 0, "principal": 0, "fee": 0,
                    "resting": True, "canceled": False, "full_shares": 10,
                    "full_principal": 5_000_000, "full_fee": 500_000,
                    "original_price": "0.5", "asset": "512", "condition": condition,
                    "at_ns": 123456, "fills": [], "sale": sale}

        # ---- only maker: own order is the maker leg, taker is a synthetic id
        maker_id = "0x" + "ab" * 32
        wm = witness_for("maker", {"wss": True})
        maker = order(maker_id)
        wm.orders[maker_id] = maker
        wm.p1_apply_action({"action": "fill", "venue_order_id": maker_id, "shares": 6,
                            "hint": False})
        fill = maker["fills"][0]
        row = wm.trade_row(maker, fill)
        assert row["taker_order_id"] != maker_id and row["taker_order_id"].startswith("0x")
        assert row["side"] == "SELL" and row["maker_orders"][0]["side"] == "BUY"
        assert row["maker_orders"][0]["order_id"] == maker_id
        frame = wm.p1_hint_frames(maker, [fill], "trade", "MATCHED")[0]
        assert frame["trader_side"] == "MAKER" and frame["owner"] == wm.api_key
        assert frame["maker_orders"][0]["owner"] == wm.api_key

        # ---- only taker: own order is the top-level taker, maker is synthetic
        taker_only = witness_for("taker", {"wss": True, "taker_is_own": True})
        oid = "0x" + "ac" * 32
        own_taker = order(oid)
        taker_only.orders[oid] = own_taker
        taker_only.p1_apply_action({"action": "fill", "venue_order_id": oid, "shares": 6,
                                    "hint": False})
        fill = own_taker["fills"][0]
        row = taker_only.trade_row(own_taker, fill)
        assert row["taker_order_id"] == oid and row["side"] == "BUY"
        assert row["maker_orders"][0]["order_id"] != oid
        assert row["maker_orders"][0]["side"] == "SELL"
        frame = taker_only.p1_hint_frames(own_taker, [fill], "trade", "MATCHED")[0]
        assert frame["trader_side"] == "TAKER" and frame["maker_orders"][0]["owner"] == "peer"
        # maker-only and taker-only are opposite roles for the same shape of fill
        assert frame["maker_orders"][0]["order_id"] != row["taker_order_id"]

        # ---- both own orders in one tx at different receipt log positions
        wb = witness_for("both", {"wss": True})
        m_id = "0x" + "11" * 32
        t_id = "0x" + "22" * 32
        maker, taker = order(m_id), order(t_id, sale=True)
        wb.orders[m_id] = maker
        wb.orders[t_id] = taker
        wb.p1_apply_action({
            "action": "both_own_fill", "maker_order_id": m_id, "taker_order_id": t_id,
            "shares": 6, "principal": 3_000_000, "maker_fee": 120_000, "taker_fee": 0,
            "hint": False})
        maker_fill, taker_fill = maker["fills"][0], taker["fills"][0]
        assert maker_fill["tx"] == taker_fill["tx"]
        assert (maker_fill["log_index"], taker_fill["log_index"]) == (5, 6)
        assert maker["shares"] == taker["shares"] == 6
        row_m = wb.trade_row(maker, maker_fill)
        row_t = wb.trade_row(taker, taker_fill)
        assert row_m["id"] == row_t["id"] == wb.trade_id(maker_fill["tx"])
        assert row_m["taker_order_id"] == row_t["taker_order_id"] == t_id
        assert row_m["maker_orders"][0]["order_id"] == m_id
        assert row_t["maker_orders"][0]["order_id"] == m_id
        assert row_m["trader_side"] == "MAKER" and row_t["trader_side"] == "TAKER"
        assert row_m["side"] == "SELL" and row_t["side"] == "SELL"
        assert row_m["maker_orders"][0]["side"] == "BUY"
        # one receipt, two logs: distinct order hashes and distinct log positions
        receipt = wb.receipt(maker, maker_fill)
        assert len(receipt["logs"]) == 2, receipt["logs"]
        assert sorted(int(log["logIndex"], 16) for log in receipt["logs"]) == [5, 6]
        assert {log["topics"][1] for log in receipt["logs"]} == {m_id, t_id}
        assert len({log["data"] for log in receipt["logs"]}) == 2
        assert {log["transactionHash"] for log in receipt["logs"]} == {maker_fill["tx"]}
        native = ["137:%s:%d" % (maker_fill["tx"], 5), "137:%s:%d" % (taker_fill["tx"], 6)]
        assert len(set(native)) == 2
        generated = [r for r in harness._peer_rows(tmp / "both") if "p1_both_own_fill_generated" in r]
        assert len(generated) == 1
        assert {f["native_trade_id"] for f in generated[0]["p1_both_own_fill_generated"]["fills"]} == set(native)

        # ---- E04 immutable chain cuts + explicit empty-block advance
        now = time.perf_counter_ns()
        first = wb.p1_chain.query(wb, "eth_getBlockByNumber", ["finalized", False], now)
        h1 = int(first["number"], 16)
        assert h1 == 100
        receipt_row = wb.p1_chain.query(wb, "eth_getTransactionReceipt", [maker_fill["tx"]], now)
        assert len(receipt_row["logs"]) == 2
        assert receipt_row["blockNumber"] == first["number"]
        assert receipt_row["blockHash"] == first["hash"]
        # both own legs net to zero shares and only the maker fee leaves pUSD
        who = format(int(wb.funder, 16), "064x")
        call = {"to": "0xc011a7e12a19f7b1f670d46f03b03f3342e82dfb",
                "data": "0x70a08231" + who}
        balance = wb.p1_chain.query(wb, "eth_call", [call, "finalized"], now)
        assert int(balance, 16) == 19_880_000, balance
        old_block = wb.p1_chain.blocks[h1]
        wb.p1_apply_action({"action": "advance_block"})
        second = wb.p1_chain.query(wb, "eth_getBlockByNumber", ["finalized", False], now)
        h2 = int(second["number"], 16)
        assert h2 == h1 + 1 and second["hash"] != first["hash"]
        assert wb.p1_chain.blocks[h1] == old_block
        # same balances/facts after the no-change block; old block untouched
        assert int(wb.p1_chain.query(wb, "eth_call", [call, "finalized"], now), 16) == 19_880_000
        receipt_after = wb.p1_chain.query(
            wb, "eth_getTransactionReceipt", [maker_fill["tx"]], now)
        assert receipt_after["blockHash"] == first["hash"]
        assert receipt_after["blockNumber"] == first["number"]
        assert wb.p1_chain.query(wb, "eth_getBlockByNumber", ["finalized", False], now) == second
        wb.p1_apply_action({"action": "advance_block"})
        third = wb.p1_chain.query(wb, "eth_getBlockByNumber", ["finalized", False], now)
        assert int(third["number"], 16) == h2 + 1
        assert wb.p1_chain.blocks[h1] == old_block
        print("PASS E04/E05 immutable chain cuts, empty-block advance, maker/taker/both-own separation")
    print("PASS peer role and chain checks")


def check_process_identity_capture(harness):
    """E01: read the live PID/start/path/SHA-256 through Win32_Process."""
    import sys
    root = Path(__file__).resolve().parents[1]
    # A venv launcher path is not the image Win32_Process reports; use the base
    # interpreter that actually executes the process.
    base = getattr(sys, "_base_executable", None) or sys.executable
    py_sha = harness.sha256_file(base)
    result = harness.capture_process_identity(
        root, {"probe": os.getpid()},
        {"files": {"python.exe": {"sha256": py_sha}}})
    row = next(r for r in result["processes"] if r["pid"] == os.getpid())
    assert row["created"] and row["executable_path"] and row["sha256"] == py_sha
    assert row["build_match"] is True and row["expected_source"] == "bins"
    assert result["launch_pid_observed"]["probe"] is True
    # Missing required live roles can never be reported as verified.
    assert result["ok"] is False and result["missing_roles"]
    print("PASS E01 live PID/CreationDate/ExecutablePath/SHA-256 capture")


def check_inventory_archive(h, path):
    """Recheck only the archived status snapshots. They contain no second sell."""
    import zipfile
    from copy import deepcopy
    if h.sha256_file(path) != "4b7b6930928fa12cf44d40d575ab3a4d5ec2bacc7d47c1415d325485565834fe":
        raise ValueError("expected b031f71 repair evidence archive")
    with zipfile.ZipFile(path) as z:
        files = {n.replace(chr(92), "/"): n for n in z.namelist()}
        roots = sorted(n[:-len("service-status.json")] for n in files
                       if "/paired/raw/P/" in n and n.endswith("/service-status.json"))
        assert len(roots) == 6
        for root in roots:
            read = lambda name: z.read(files[root + name])
            view = h.inventory_view(json.loads(read("service-status.json")))
            journal = json.loads(read("journal-events.json"))
            fill, = [r for r in journal if r["event_type"] == "FILL_APPLIED"]
            posts = [json.loads(line) for line in read("peer.jsonl").splitlines()]
            assert len([p for p in posts if "post" in p]) == 1
            assert view["journal"]["durable_digest"] == journal[-1]["event"]["event_id"]
            asset = view["positions"][0]["asset"]
            ready = h.inventory_ready(view, asset, fill["sequence"])
            assert ready == (not root.endswith("mid/on/")), (root, ready)
            if not ready:
                assert view["readiness"]["sync_ready"] is True
                assert view["resource"]["owner_free"]["desk-tickets"][asset] == "6"
                assert view["resource"]["ceilings"]["desk-tickets"][asset] is None
            print("ARCHIVE", root, "resource_snapshot_ok", ready, "sell_unverified")
            if root.endswith("mid/off/"):
                for field, value in [("unavailable_assets", [asset]), ("shortages", {asset: "0.01"}),
                                     ("external_count", 1), ("stale_assets", ["pUSD"]),
                                     ("conflict", "bad"), ("generation", 9),
                                     ("start_sequence", 6), ("unreflected", [{"worst": "3.12"}]),
                                     ("ceilings", {"desk-tickets": {asset: "5.99999999", "pUSD": "14.88"}})]:
                    changed = deepcopy(view)
                    changed["resource"][field] = value
                    assert not h.inventory_ready(changed, asset, fill["sequence"]), field
                for bad in ("ready", "observed"):
                    changed = deepcopy(view)
                    changed["readiness"]["assets"][1][bad] = False
                    assert not h.inventory_ready(changed, asset, fill["sequence"])
                buy, = json.loads(read("samples.json"))
                _control_before_cancel(h, view, journal, posts, buy)
                for qty in (6, 7):
                    _inventory_controls(h, qty, view, journal, posts, buy)
    print("PASS 6 archived snapshots, 11 resource mutations, 2 synthetic branch oracles and 16 negatives")


def _control_before_cancel(h, view, journal, posts, sample):
    # Synthetic proof only. No archived sample had this preview.
    from copy import deepcopy
    v = deepcopy(view)
    v["order_count"] = 1
    asset = v["positions"][0]["asset"]
    t0 = sample["t0_perf_ns"]
    item = {"first_ns": t0 + 1, "view": v}
    action = {"instrument": asset, "product": "PREDICTION_CLAIM", "side": "SELL"}
    key = "sell-six-while-four-resting"
    proof = dict(cut=item, terms=dict(request_id=key, account_scope=v["account"],
                                      order=dict(action, quantity="6", quantity_kind="SHARES")),
                 response=dict(request_id=key, allowed=True, reason=None,
                               observation_generation=v["auth_generation"], observation_epoch=v["epoch"],
                               readiness=dict(action_ready=True, action_reason=None, action=action)),
                 start_ns=t0 + 2, seen_ns=t0 + 3)
    def ok(p):
        return h.partial_proven(p, {"transitions": [p["cut"]]}, journal, posts, sample)
    assert ok(proof)
    for path, val in [(("response", "allowed"), False), (("terms", "order", "quantity"), "7"),
                      (("seen_ns",), 2**63), (("cut", "view", "order_count"), 0),
                      (("cut", "view", "resource", "external_count"), 1),
                      (("cut", "view", "resource", "stale_assets"), [asset]),
                      (("cut", "view", "resource", "start_sequence"), 6)]:
        changed = deepcopy(proof)
        anchor = changed
        for k in path[:-1]:
            anchor = anchor[k]
        anchor[path[-1]] = val
        assert not ok(changed), path
    print("PASS synthetic pre-cancel read-only preview and 7 negatives")


def _inventory_controls(h, qty, view, journal, rows, sample):
    """Synthetic extensions to one immutable first leg. Cannot satisfy live mode."""
    from copy import deepcopy
    rows, journal = deepcopy(rows), deepcopy(journal)
    ts = sample["t0_perf_ns"]
    asset = view["positions"][0]["asset"]
    key, oid, venue = "inventory-%d-off" % qty, "9" * 64, "0x" + "d" * 64
    terms = deepcopy(journal[0]["payload"]["terms"])
    terms["request_id"] = key
    terms["order"].update(side="SELL", quantity=str(qty))
    preview = dict(request_id=key, review_sha256="1"*64, allowed=True, reason=None,
                   readiness=dict(action=dict(side="SELL", instrument=asset, product="PREDICTION_CLAIM"),
                                  action_ready=True, action_reason=None),
                   observation_generation=1, observation_epoch=1)
    before = dict(first_ns=ts+1, last_ns=ts+1, view=view, repeats=1)
    proof = dict(terms=terms, preview=preview, before=before, fill_seq=7, buy_terminal_seq=11,
                 preview_started_ns=ts+3, preview_seen_ns=ts+4, submit_started_ns=ts+5,
                 submit_returned_ns=ts+6)
    def emit(kind, payload, order=None):
        seq = len(journal) + 1
        event = dict(type=kind, sequence=seq, order_ref=order, payload=payload, event_id="new%d" % seq)
        journal.append(dict(event_type=kind, sequence=seq, payload=payload, order_ref=order, event=event))
    emit("PERSONAL_REQUEST_CHANGED", dict(terms=terms, request="WAITING"))
    if qty == 7:
        reason = "RESOURCE_BUDGET_INSUFFICIENT"
        proof.update(control=dict(deepcopy(preview), request_id=key+"-control"), control_seen_ns=ts+2)
        preview.update(allowed=False, reason=reason)
        preview["readiness"].update(action_ready=False, action_reason=reason)
        proof["resolution"] = dict(request_id=key, state="REJECTED", reason=reason, funds_reserved=False)
        emit("PERSONAL_REQUEST_CHANGED", dict(terms=terms, request="REJECTED", rejection=dict(code=reason)))
    else:
        sale = dict(quantity="6", filled="0", id=oid, venue_order_id=venue, cancelable=True)
        proof["resolution"] = dict(request_id=key, state="ACKED", funds_reserved=True, orders=[sale])
        proof["canceled"] = dict(request_id=key, funds_reserved=False,
                                 orders=[dict(sale, state="CANCELED", cancelable=False)])
        maker = next(r["wire"]["maker"] for r in rows if "post" in r)
        wire = dict(metadata="0x"+oid, maker=maker, side="SELL", tokenId="512",
                    makerAmount="6000000", takerAmount="3000000")
        post = dict(metadata=wire["metadata"], id=venue, asset="512", sale=True, resting=True,
                    shares=0, principal=0, fee=0)
        rows.extend([dict(p1_post_attempt=True, started_perf_ns=ts+7), dict(received_tif="GTC"),
                     dict(wire=wire, post=post, started_perf_ns=ts+7, received_perf_ns=ts+8),
                     dict(cancel=venue, started_perf_ns=ts+9)])
        emit("PERSONAL_REQUEST_CHANGED", dict(terms=terms, request="ADMITTED"))
        emit("ORDER_INSTALLED", dict(order_id=oid, instrument=asset, side="SELL", request_id=key,
                                     qty="6", reserved_qty="6"), oid)
        for kind in ("WRITER_STARTED", "HANDED_OFF", "CANCEL_WRITER_STARTED", "CANCEL_HANDED_OFF"):
            emit("TRANSPORT_INSTALLED", dict(kind=kind), oid)
            if kind == "HANDED_OFF":
                emit("ORDER_ACKNOWLEDGED", dict(venue_order_id=venue), oid)
        emit("ORDER_TERMINAL", dict(report=dict(venue_order_id=venue), state="CANCELED", filled_qty="0"), oid)
    end = deepcopy(view)
    n = len(journal)
    end.update(seq=n, durable=n, journal_durable=n)
    end["watch"]["cut"] = end["readiness"]["observation"]["start_sequence"] = n
    end["resource"].update(start_sequence=n, end_sequence=n)
    end["resource"]["observed_ns"] += 1
    end["readiness"]["observation"]["observed_ns"] += 1
    end["journal"].update(durable_prefix=n, durable_digest=journal[-1]["event"]["event_id"])
    after = proof["after"] = dict(first_ns=ts+10, last_ns=ts+10, view=end, repeats=1)
    trace = dict(reads=3, stopped=True, error=None,
                 transitions=[dict(first_ns=ts-1, last_ns=ts-1, repeats=1, view=view), before, after])
    args = dict(sample=sample, proof=proof, rows=rows, journal=journal, trace=trace)
    ok = h.inventory_checks(qty, **args)
    assert ok and all(ok.values()), ok
    for mutate in (
            lambda c: c["proof"]["preview"].update(allowed=qty != 6),
            lambda c: c["trace"].update(stopped=False),
            lambda c: c["trace"]["transitions"].pop(),
            lambda c: c["proof"]["before"]["view"]["resource"].update(external_count=1),
            lambda c: c["proof"]["preview"]["readiness"].update(action_ready=qty != 6),
            lambda c: c["rows"].append(dict(p1_post_attempt=True, started_perf_ns=ts+99)),
            lambda c: c["journal"].append(dict(c["journal"][-1])),
            (lambda c: c["rows"][-2]["wire"].update(makerAmount="7000000")) if qty == 6 else
            (lambda c: c["proof"]["resolution"].update(reason="ACCOUNT_RESOURCE_STALE"))):
        invalid = deepcopy(args)
        mutate(invalid)
        assert not all(h.inventory_checks(qty, **invalid).values())


def _open_evidence(h, case_id):
    """Compact synthetic I6_OPEN/I7_OPEN evidence for pure oracle checks.

    This mirrors the exact proof/journal/peer shapes recorded by the live
    round-3 branch (minus large view noise).  It never replaces live mode.
    """
    asset, account = "pm.testasset", "fixture-open-test"
    buy_rid, sell_rid = "prewake-mid-off-0", "inventory-open-sell6-off-0"
    extra_rid, sell7_rid = "inventory-open-extra6-off-0", "inventory-open-sell7-off-0"
    buy_oid, buy_venue = "b" * 64, "0x" + "b" * 64
    sell_oid, sell_venue = "c" * 64, "0x" + "c" * 64
    m, t0 = 1_000_000, 1_000_000_000_000
    fill_tx, trade_id = "0x" + "f" * 64, "trade-testopen"

    def status(rid, oid, venue, state, qty, filled, cancelable, reserved):
        return {"request_id": rid, "state": state, "funds_reserved": reserved,
                "orders": [{"id": oid, "venue_order_id": venue, "quantity": str(qty),
                            "filled": str(filled), "state": state,
                            "cancelable": cancelable, "revision": "rev-" + state.lower()}]}

    def terms_order(side, qty, price):
        return {"venue": "polymarket", "product": "PREDICTION_CLAIM", "instrument": asset,
                "side": side, "order_type": "GTC", "quantity_kind": "SHARES",
                "quantity": str(qty), "price": price, "fee_upper_bps": 1000,
                "max_order": "18",
                "market_spec": {"asset_id": "512", "tick_size": "0.01", "fee_upper_bps": 1000,
                                "market": {"id": "512", "conditionId": "0x" + "2" * 64,
                                           "version": "v2", "negRisk": False}}}
    buy_terms = {"schema": "myrmeon-order-request/2", "request_id": buy_rid,
                 "account_scope": account, "book": "personal", "origin": "PERSONAL",
                 "policy_version": 1, "authorization_generation": 1,
                 "deadline_ns": str(t0 + 120_000_000_000), "wait_policy": "UNTIL_DEADLINE",
                 "order": terms_order("BUY", 10, "0.5")}
    sell_terms = copy.deepcopy(buy_terms)
    sell_terms.update(request_id=sell_rid, deadline_ns=str(t0 + 120_000_000_000))
    sell_terms["order"].update(side="SELL", price=h.OPEN_SELL_PRICE, quantity="6")
    denied_rid = extra_rid if case_id == "I6_OPEN" else sell7_rid
    denied_qty = 6 if case_id == "I6_OPEN" else 7
    denied_terms = copy.deepcopy(buy_terms)
    denied_terms.update(request_id=denied_rid, deadline_ns=str(t0 + 120_000_000_000))
    denied_terms["order"].update(side="SELL", price=h.OPEN_SELL_PRICE, quantity=str(denied_qty))

    # ---- 21 durable rows: BUY lifecycle, [denied], SELL lifecycle, BUY terminal last
    journal = []
    def emit(kind, payload, ref=None):
        seq = len(journal) + 1
        event = {"type": kind, "sequence": seq, "order_ref": ref, "payload": payload,
                 "event_id": "e%02d" % seq}
        journal.append({"event_type": kind, "sequence": seq, "order_ref": ref,
                        "payload": payload, "event": event})
        return seq
    def decision(rid, terms, request, rejection=None):
        payload = {"request": request, "terms": terms, "at_ns": t0,
                   "sequence": len(journal) + 1, "terms_sha256": "t" + rid}
        if rejection:
            payload["rejection"] = rejection
        emit("PERSONAL_REQUEST_CHANGED", payload)
    decision(buy_rid, buy_terms, "WAITING")
    decision(buy_rid, buy_terms, "ADMITTED")
    emit("ORDER_INSTALLED", {"order_id": buy_oid, "side": "BUY", "qty": "10",
                             "price": "0.5", "reserved_cash": "5.5", "reserved_qty": "0",
                             "request_id": buy_rid, "instrument": asset}, buy_oid)
    emit("TRANSPORT_INSTALLED", {"kind": "WRITER_STARTED"}, buy_oid)
    emit("TRANSPORT_INSTALLED", {"kind": "HANDED_OFF"}, buy_oid)
    emit("ORDER_ACKNOWLEDGED", {"venue_order_id": buy_venue, "state": "ACKED"}, buy_oid)
    fill_payload = {"qty": "6", "price": "0.5", "fee": "0.12",
                    "report": {"kind": "PARTIALLY_FILLED", "qty": "6", "fee": "0.12",
                               "gross_quote": "3", "fee_asset": "pUSD"},
                    "settlement": {"cost_basis": "3", "released_reservation": "0",
                                   "fee": "0.12"}}
    fill_seq = emit("FILL_APPLIED", fill_payload, buy_oid)

    if case_id == "I6_OPEN":
        decision(sell_rid, sell_terms, "WAITING")
        decision(sell_rid, sell_terms, "ADMITTED")
        sell_install_seq = emit("ORDER_INSTALLED",
            {"order_id": sell_oid, "side": "SELL", "qty": "6", "price": "0.55",
             "reserved_cash": "0", "reserved_qty": "6", "request_id": sell_rid,
             "instrument": asset}, sell_oid)
        emit("TRANSPORT_INSTALLED", {"kind": "WRITER_STARTED"}, sell_oid)
        emit("TRANSPORT_INSTALLED", {"kind": "HANDED_OFF"}, sell_oid)
        emit("ORDER_ACKNOWLEDGED", {"venue_order_id": sell_venue, "state": "ACKED"}, sell_oid)
        decision(extra_rid, denied_terms, "WAITING")
        decision(extra_rid, denied_terms, "REJECTED",
                 {"code": "RESOURCE_BUDGET_INSUFFICIENT",
                  "detail": "RESOURCE_BUDGET_INSUFFICIENT"})
    else:
        decision(sell7_rid, denied_terms, "WAITING")
        decision(sell7_rid, denied_terms, "REJECTED",
                 {"code": "RESOURCE_BUDGET_INSUFFICIENT",
                  "detail": "RESOURCE_BUDGET_INSUFFICIENT"})
        decision(sell_rid, sell_terms, "WAITING")
        decision(sell_rid, sell_terms, "ADMITTED")
        sell_install_seq = emit("ORDER_INSTALLED",
            {"order_id": sell_oid, "side": "SELL", "qty": "6", "price": "0.55",
             "reserved_cash": "0", "reserved_qty": "6", "request_id": sell_rid,
             "instrument": asset}, sell_oid)
        emit("TRANSPORT_INSTALLED", {"kind": "WRITER_STARTED"}, sell_oid)
        emit("TRANSPORT_INSTALLED", {"kind": "HANDED_OFF"}, sell_oid)
        emit("ORDER_ACKNOWLEDGED", {"venue_order_id": sell_venue, "state": "ACKED"}, sell_oid)
    emit("TRANSPORT_INSTALLED", {"kind": "CANCEL_WRITER_STARTED"}, sell_oid)
    emit("TRANSPORT_INSTALLED", {"kind": "CANCEL_HANDED_OFF"}, sell_oid)
    sell_term_seq = emit("ORDER_TERMINAL", {"state": "CANCELED", "filled_qty": "0",
                                            "released": "6",
                                            "report": {"kind": "CANCELED"}}, sell_oid)
    emit("TRANSPORT_INSTALLED", {"kind": "CANCEL_WRITER_STARTED"}, buy_oid)
    emit("TRANSPORT_INSTALLED", {"kind": "CANCEL_HANDED_OFF"}, buy_oid)
    buy_term_seq = emit("ORDER_TERMINAL", {"state": "CANCELED", "filled_qty": "6",
                                           "released": "2.38",
                                           "report": {"kind": "CANCELED"}}, buy_oid)
    assert len(journal) == 21, len(journal)

    # ---- compact views / transitions
    def view(seq, open_orders, order_count, reserved, orders, free_asset, free_pusd):
        observed, valid = 1_000_000 + seq, 2_000_000_000
        return {
            "seq": seq, "writer": "writer-test", "epoch": 1, "auth_generation": 1,
            "journal": {"durable_prefix": seq, "durable_digest": "e%02d" % seq},
            "durable": seq, "send_control": "AUTHORIZED", "stopped": False,
            "gateway_stopped": False, "unresolved": False, "conflict": False,
            "positions": [{"asset": asset, "quantity": "6"}], "reserved": reserved,
            "orders": orders, "order_count": order_count, "pending_fills": 0,
            "unknown_count": 0, "journal_durable": seq, "account": account,
            "inventory": {"gaps": [], "rechecking": [], "sample": seq},
            "watch": {"account": account, "coverage": {"open_orders": open_orders},
                      "cut": seq, "epoch": 1, "remaining_ns": 10_000_000,
                      "state": "MATCHED", "trusted": True},
            "readiness": {
                "sync_ready": True, "sync_reason": None,
                "assets": [
                    {"asset": asset, "observed": True, "ready": True, "stale": False,
                     "reason": None, "shortage": None, "version": seq},
                    {"asset": "pUSD", "observed": True, "ready": True, "stale": False,
                     "reason": None, "shortage": None, "version": seq}],
                "observation": {"conflict": None, "start_sequence": seq,
                                "end_sequence": seq, "epoch": 1, "generation": 1,
                                "observed_ns": observed, "valid_until_ns": valid,
                                "stale": False},
                "resource_rechecks": {"pending": False, "requested": 0, "dispatched": 0}},
            "resource": {
                "epoch": 1, "generation": 1, "start_sequence": seq, "end_sequence": seq,
                "observed_ns": observed, "observed_wall_ns": 1, "valid_until_ns": valid,
                "conflict": None, "stale_assets": [], "unavailable_assets": [],
                "asset_versions": {asset: seq, "pUSD": seq},
                "assets": {asset: {"total": "6", "available": "6", "locked": "0"},
                           "pUSD": {"total": "16.88", "available": "16.88", "locked": "0"}},
                "external_count": 0, "external_owner": None, "external_holds": {},
                "external_fee_bounds": {}, "shortages": {}, "unreflected": [],
                "owner_free": {"desk-tickets": {asset: free_asset, "pUSD": free_pusd}},
                "ceilings": {"desk-tickets": {asset: free_asset, "pUSD": free_pusd}},
            },
        }
    buy_row = {"order_id": buy_oid, "state": "PARTIALLY_FILLED", "reserved_cash": "2.38",
               "reserved_qty": "0", "reserved_fee": "0", "installed_qty": "6",
               "instrument": asset, "strategy": "desk-tickets"}
    sell_row = {"order_id": sell_oid, "state": "ACKED", "reserved_cash": "0",
                "reserved_qty": "6", "reserved_fee": "0", "installed_qty": "0",
                "instrument": asset, "strategy": "desk-tickets"}
    buy_res = [{"asset": "pUSD", "amount": "2.38"}]
    both_res = [{"asset": "pUSD", "amount": "2.38"}, {"asset": asset, "amount": "6"}]
    v_fill = view(fill_seq, 1, 1, buy_res, [buy_row], "6", "12.5")
    v_both = view(sell_install_seq, 2, 2, both_res, [buy_row, sell_row], "0", "12.5")
    v_after_sell = view(sell_term_seq, 1, 1, buy_res, [buy_row], "6", "12.5")
    v_final = view(buy_term_seq, 0, 0, [], [], "6", "14.88")
    def cut(item_view, first_ns):
        return {"first_ns": first_ns, "last_ns": first_ns, "repeats": 1, "view": item_view}
    open_before = cut(v_fill, t0 + 10 * m)
    both_active = cut(v_both, t0 + 27 * m)
    after_sell_cancel = cut(v_after_sell, t0 + 44 * m)
    after = cut(v_final, t0 + 54 * m)
    transitions = [cut(copy.deepcopy(v_fill), t0 - 5 * m), open_before, both_active,
                   after_sell_cancel, after]
    trace = {"stopped": True, "error": None, "reads": len(transitions),
             "transitions": transitions}

    # ---- peer rows: BUY post, one fill, order readback, SELL post, two cancels
    buy_start, buy_end = t0 - 100 * m, t0 - 99 * m
    sell_start, sell_end = t0 + 24 * m, t0 + 25 * m
    sell_cancel_start, sell_cancel_end = t0 + 41 * m, t0 + 42 * m
    buy_cancel_start, buy_cancel_end = t0 + 51 * m, t0 + 52 * m
    maker = "0x" + "a" * 40
    buy_wire = {"metadata": "0x" + buy_oid, "maker": maker, "side": "BUY",
                "tokenId": "512", "makerAmount": "5000000", "takerAmount": "10000000"}
    sell_wire = {"metadata": "0x" + sell_oid, "maker": maker, "side": "SELL",
                 "tokenId": "512", "makerAmount": "6000000", "takerAmount": "3300000"}
    buy_post = {"id": buy_venue, "metadata": "0x" + buy_oid, "shares": 0, "principal": 0,
                "fee": 0, "asset": "512", "condition": "0x" + "2" * 64, "resting": True,
                "full_shares": 10, "full_principal": 5_000_000, "full_fee": 200_000,
                "original_price": "0.5"}
    sell_post = {"id": sell_venue, "metadata": "0x" + sell_oid, "shares": 0, "principal": 0,
                 "fee": 0, "asset": "512", "condition": "0x" + "2" * 64, "resting": True,
                 "full_shares": 6, "full_principal": 3_300_000, "full_fee": 132_000,
                 "original_price": "0.55", "sale": True}
    order_read = {"get": "/data/order/" + buy_venue, "started_perf_ns": t0 + 13 * m,
                  "received_perf_ns": t0 + 14 * m,
                  "result": {"id": buy_venue, "asset_id": "512", "side": "BUY",
                             "original_size": "10", "price": "0.5", "status": "LIVE",
                             "size_matched": "6"}}
    rows = [
        {"p1_post_attempt": True, "started_perf_ns": buy_start,
         "received_perf_ns": buy_end},
        {"received_tif": "GTC"},
        {"post": buy_post, "wire": buy_wire, "started_perf_ns": buy_start,
         "received_perf_ns": buy_end},
        {"p1_fill_generated": {"venue_order_id": buy_venue, "count": 1, "size_matched": 6,
            "fills": [{"tx": fill_tx, "trade_id": trade_id, "shares": 6,
                       "principal": 3_000_000, "fee": 120_000}],
            "perf_ns": t0, "wall_ns": 1}, "started_perf_ns": t0 - 5 * m,
         "received_perf_ns": t0 - 4 * m},
        copy.deepcopy(order_read), copy.deepcopy(order_read),
        {"p1_post_attempt": True, "started_perf_ns": sell_start,
         "received_perf_ns": sell_end},
        {"received_tif": "GTC"},
        {"post": sell_post, "wire": sell_wire, "started_perf_ns": sell_start,
         "received_perf_ns": sell_end},
        {"cancel": sell_venue, "started_perf_ns": sell_cancel_start,
         "received_perf_ns": sell_cancel_end},
        {"cancel": buy_venue, "started_perf_ns": buy_cancel_start,
         "received_perf_ns": buy_cancel_end},
    ]

    # ---- statuses, denied attempt and proof
    after_fill_status = status(buy_rid, buy_oid, buy_venue, "PARTIALLY_FILLED",
                               10, 6, True, True)
    sell_ack_status = status(sell_rid, sell_oid, sell_venue, "ACKED", 6, 0, True, True)
    sell_canceled_status = status(sell_rid, sell_oid, sell_venue, "CANCELED",
                                  6, 0, False, False)
    buy_canceled_status = status(buy_rid, buy_oid, buy_venue, "CANCELED",
                                 10, 6, False, False)

    def preview(rid, allowed):
        return {"status": "OK", "request_id": rid, "review_sha256": "r" * 64,
                "allowed": allowed,
                "reason": None if allowed else "RESOURCE_BUDGET_INSUFFICIENT",
                "observation_generation": 1, "observation_epoch": 1,
                "observation_sequence": sell_install_seq,
                "readiness": {"action_ready": allowed,
                              "action_reason": None if allowed
                              else "RESOURCE_BUDGET_INSUFFICIENT",
                              "action": {"side": "SELL", "instrument": asset,
                                         "product": "PREDICTION_CLAIM"}}}
    def denied_item(rid, qty, times, order_count, reserved, order_ids, pp, ppa, pc):
        ps, pv, ss, sr, ro = times
        return {"request_id": rid, "terms": denied_terms,
                "preview_started_ns": ps, "preview_seen_ns": pv,
                "preview": preview(rid, False), "submission": {"state": "AWAITING_JOURNAL"},
                "submit_started_ns": ss, "submit_returned_ns": sr,
                "resolution": {"request_id": rid, "state": "REJECTED",
                               "request": "REJECTED", "admission": "REJECTED",
                               "reason": "RESOURCE_BUDGET_INSUFFICIENT",
                               "funds_reserved": False, "orders": []},
                "settled_ns": ro, "rejected_observed_ns": ro,
                "peer_posts_at_settle": pp, "peer_post_attempts_at_settle": ppa,
                "peer_cancels_at_settle": pc,
                "account_at_settle": {"order_count": order_count, "reserved": reserved,
                                      "orders": [{"order_id": oid} for oid in order_ids]}}
    if case_id == "I6_OPEN":
        denied = denied_item(extra_rid, 6,
                             (t0 + 28 * m, t0 + 29 * m, t0 + 30 * m, t0 + 31 * m, t0 + 32 * m),
                             2, both_res, [buy_oid, sell_oid], 2, 2, 0)
    else:
        denied = denied_item(sell7_rid, 7,
                             (t0 + 11 * m, t0 + 12 * m, t0 + 13 * m, t0 + 14 * m, t0 + 15 * m),
                             1, buy_res, [buy_oid], 1, 1, 0)
    proof = {
        "case_id": case_id, "variant": "open_remainder", "asset": asset,
        "scope": {"collateral_units": 20_000_000, "allocation": "18",
                  "external_fixture": False, "synthetic_bid": h.OPEN_SYNTHETIC_BID,
                  "synthetic_ask": h.OPEN_SYNTHETIC_ASK, "sell_price": h.OPEN_SELL_PRICE,
                  "buy_price": "0.5"},
        "buy": {"request_id": buy_rid, "terms": buy_terms, "order_id": buy_oid,
                "venue_order_id": buy_venue},
        "fill": {"event": journal[fill_seq - 1], "tx": fill_tx, "trade_id": trade_id},
        "open_before": open_before, "after_fill_status": after_fill_status,
        "sell": {"request_id": sell_rid, "terms": sell_terms,
                 "preview": preview(sell_rid, True),
                 "preview_started_ns": t0 + 20 * m, "preview_seen_ns": t0 + 21 * m,
                 "submit_started_ns": t0 + 22 * m, "submit_returned_ns": t0 + 23 * m,
                 "ack_status": sell_ack_status, "ack_observed_ns": t0 + 26 * m,
                 "order_id": sell_oid, "venue_order_id": sell_venue,
                 "revision": "rev-acked", "active_status": copy.deepcopy(sell_ack_status),
                 "install_event": {"sequence": sell_install_seq},
                 "cancel_started_ns": t0 + 40 * m,
                 "canceled_status": sell_canceled_status,
                 "canceled_observed_ns": t0 + 43 * m,
                 "terminal_event": {"sequence": sell_term_seq},
                 "peer_cancels_at_settle": 1},
        "both_active": both_active,
        "buy_status_while_sell_active": copy.deepcopy(after_fill_status),
        "account_both_active": {"order_count": 2, "reserved": both_res,
                                 "orders": [{"order_id": buy_oid}, {"order_id": sell_oid}]},
        "after_sell_cancel": after_sell_cancel,
        "buy_status_after_sell_cancel": copy.deepcopy(after_fill_status),
        "buy_cancel": {"started_ns": t0 + 50 * m, "canceled_status": buy_canceled_status,
                       "canceled_observed_ns": t0 + 53 * m,
                       "terminal_event": {"sequence": buy_term_seq}},
        "after": after, "final_buy_status": buy_canceled_status,
        "extra" if case_id == "I6_OPEN" else "oversell": denied,
        "after_extra" if case_id == "I6_OPEN" else "after_oversell": None,
    }
    sample = {"t0_perf_ns": t0, "fill_tx": fill_tx, "trade_id": trade_id}
    return sample, proof, rows, journal, trace


def check_open_inventory_controls(h):
    """Round-3 I6_OPEN/I7_OPEN checks: synthetic positive proof + negatives."""
    for case in ("I6_OPEN", "I7_OPEN"):
        args = _open_evidence(h, case)
        checks = h.open_inventory_checks(case, *args)
        assert checks and all(checks.values()), (
            case, {key: value for key, value in checks.items() if not value})
        assert len(checks) == 19
        if case == "I6_OPEN":
            assert "extra_sell6_denied" in checks
        if case == "I7_OPEN":
            assert "sell7_denied_clean" in checks and "extra_sell6_denied" not in checks

    def reject(case, expected, mutate):
        args = copy.deepcopy(_open_evidence(h, case))
        mutate(*args)
        result = h.open_inventory_checks(case, *args)
        assert expected in [key for key, value in result.items() if not value], (
            case, expected, [key for key, value in result.items() if not value])

    def extra_preview(s, p, r, j, t):
        p["extra"]["preview"]["allowed"] = True
    def extra_funds(s, p, r, j, t):
        p["extra"]["resolution"]["funds_reserved"] = True
    def both_free(s, p, r, j, t):
        p["both_active"]["view"]["resource"]["owner_free"]["desk-tickets"][p["asset"]] = "6"
    def restored_free(s, p, r, j, t):
        p["after_sell_cancel"]["view"]["resource"]["owner_free"]["desk-tickets"][p["asset"]] = "5"
    def release(s, p, r, j, t):
        for event in j:
            if event["event_type"] == "ORDER_TERMINAL" and event["order_ref"] == p["buy"]["order_id"]:
                event["payload"]["released"] = "3"
    def fee(s, p, r, j, t):
        for event in j:
            if event["event_type"] == "FILL_APPLIED":
                event["payload"]["fee"] = "0.13"
    def wire(s, p, r, j, t):
        for row in r:
            if "post" in row and row["wire"]["side"] == "SELL":
                row["wire"]["takerAmount"] = "3300001"
    def final_total(s, p, r, j, t):
        p["after"]["view"]["resource"]["assets"]["pUSD"]["total"] = "17"
    def duplicate_post(s, p, r, j, t):
        r.append({"post": {"id": "x"}, "wire": {"side": "SELL"},
                  "started_perf_ns": 1, "received_perf_ns": 2})
    def missing_reserve(s, p, r, j, t):
        p["both_active"]["view"]["reserved"] = [{"asset": "pUSD", "amount": "2.38"}]
    def oversell_allowed(s, p, r, j, t):
        p["oversell"]["preview"]["allowed"] = True
    def oversell_account(s, p, r, j, t):
        p["oversell"]["account_at_settle"]["order_count"] = 2
    def oversell_orders(s, p, r, j, t):
        p["oversell"]["resolution"]["orders"] = [{"id": "x"}]
    def oversell_attempt(s, p, r, j, t):
        r.insert(2, {"p1_post_attempt": True, "started_perf_ns": 1,
                     "received_perf_ns": 2})

    for name, mutate in (("extra allowed", extra_preview), ("extra funds", extra_funds)):
        reject("I6_OPEN", "extra_sell6_denied", mutate)
    for name, mutate in (("both free", both_free), ("restored free", restored_free),
                         ("release", release), ("fee", fee), ("wire", wire),
                         ("final total", final_total), ("duplicate post", duplicate_post),
                         ("missing reserve", missing_reserve)):
        expected = {"both free": "both_active", "restored free": "after_sell_cancel",
                    "release": "buy_cancel_final", "fee": "fill_once_economics",
                    "wire": "sell_peer_post", "final total": "final_balance_16_88_scope",
                    "duplicate post": "peer_counts", "missing reserve": "both_active"}[name]
        reject("I6_OPEN", expected, mutate)
        reject("I7_OPEN", expected, mutate)
    for name, mutate in (("oversell allowed", oversell_allowed),
                         ("oversell account", oversell_account),
                         ("oversell orders", oversell_orders),
                         ("oversell attempt", oversell_attempt)):
        reject("I7_OPEN", "sell7_denied_clean" if name != "oversell attempt" else "peer_counts",
               mutate)
    print("PASS round-3 open inventory: 2 synthetic positives, 22 negatives, old I6/I7 untouched")


def main():
    import argparse
    import check_p1_loopback as harness
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--oracle-only", action="store_true", help="no sockets, PG or binaries")
    parser.add_argument("--repair-zip", type=Path, help="b031f71 repair evidence ZIP, data only")
    parser.add_argument("--evidence-zip", type=Path, help="original integrated 265de19 archive, data only")
    parser.add_argument("--fixtures", type=Path, default=FIXTURES)
    args = parser.parse_args()
    if not __debug__:
        parser.error("run without -O")
    check_cli(harness, args.fixtures)
    check_open_inventory_controls(harness)
    if args.repair_zip:
        check_inventory_archive(harness, args.repair_zip)
    if args.evidence_zip:
        check_archive(harness, args.evidence_zip)
    if args.oracle_only:
        return
    import polymarket_native_peer as peer_mod

    # ------------------------------------------------------------ R1 derivation
    resource_doc = json.loads((args.fixtures / "resource-cases.json").read_text(encoding="utf-8"))
    derived = harness.derive_resource_cases(resource_doc)
    assert derived["all_checks_ok"] is True, derived["checks"]
    assert derived["counts"] == {"cases": 8, "consistent": 8, "mismatch": 0}, derived["counts"]
    by_id = {row["id"]: row for row in derived["cases"]}
    assert by_id["fresh"]["derived_ceiling"] == "6.46"
    assert by_id["fresh"]["expected_peer_posts_for_8"] == 0
    assert by_id["fresh"]["independent_valid_probe"]["must_reach_peer_posts"] == 1
    assert by_id["positive_control"]["derived_ceiling"] == "14.5"
    assert by_id["positive_control"]["expected_peer_posts_for_8"] == 1
    assert by_id["deposit_after_proof"]["derived_ceiling"] == "14.5"
    assert by_id["deposit_after_proof"]["credit"]["credit_allowed"] is True
    for name in ("clob_lag", "both_lag", "invalid_qty", "rejected_then_hidden",
                 "equal_by_coincidence"):
        assert by_id[name]["derived_ceiling"] is None, name
        assert by_id[name]["expected_peer_posts_for_8"] == 0, name
        assert by_id[name]["block_reasons"], name
    # The old 999/10 and both-lag bugs: unsafe 9.58 would allow 8, but the safe
    # derivation blocks it and records why.
    for name in ("both_lag", "invalid_qty", "rejected_then_hidden", "clob_lag"):
        diag = by_id[name]["diagnostics"]
        assert diag["unsafe_would_allow_8"] is True, (name, diag)
        assert diag["unsafe_ceiling_if_booked_spend_wrongly_credited"] == "9.58", (name, diag)
    assert by_id["invalid_qty"]["wallet_row"]["valid"] is False
    assert "invalid_wallet_row" in by_id["invalid_qty"]["block_reasons"]
    assert by_id["clob_lag"]["coverage"]["balance_conflict"] is True
    assert by_id["equal_by_coincidence"]["coverage"]["covers_booked_fill"] is False
    assert by_id["both_lag"]["diagnostics"]["no_credit_bound_would_allow_8"] is True
    # Derivation must be data-driven: a consistent covers row flips the expectation
    # and a deliberately wrong fixture expectation is reported, not hidden.
    mutated = json.loads(json.dumps(resource_doc))
    both = next(c for c in mutated["cases"] if c["id"] == "both_lag")
    both.update(clob_balance="16.88", chain_balance="16.88", coverage="covers",
                external_quote_hold="0")
    mutated["cases"] = [both]
    m = harness.derive_resource_cases(mutated)
    assert m["cases"][0]["derived_ceiling"] == "16.88" or m["cases"][0]["derived_ceiling"] == "14.5"
    assert m["cases"][0]["status"] == "mismatch"  # fixture still says null/0
    assert m["all_checks_ok"] is False

    # ------------------------------------------------------------ T07a replay
    c3_doc = json.loads((args.fixtures / "c3-events.json").read_text(encoding="utf-8"))
    replay = harness.run_c3_replay(c3_doc)
    assert replay["all_checks_ok"] is True, [s for s in replay["scenarios"] if not s["all_checks_ok"]]
    assert replay["counts"] == {"scenarios": 7, "passed": 7, "failed": 0}, replay["counts"]
    baseline = next(s for s in replay["scenarios"] if s["name"] == "baseline_original_order")
    assert baseline["summary"]["distinct_fills"] == 2
    assert baseline["summary"]["fill_quantities"] == ["4", "6"]
    assert baseline["summary"]["fill_qty_total"] == "10"
    assert baseline["summary"]["first_filled_transitions"] == 1
    assert baseline["summary"]["first_completion_sequence"] == 12
    assert baseline["summary"]["second_leg_posts_this_round"] == 0
    assert baseline["summary"]["fill_duplicate_sequences"] == []
    assert baseline["summary"]["completion_duplicate_sequences"] == [13]
    redelivered = [s for s in replay["scenarios"] if s["name"].startswith("restart_after_12_")]
    assert len(redelivered) == 2
    for scenario in redelivered:
        s = scenario["summary"]
        assert s["distinct_fills"] == 2 and s["first_filled_transitions"] == 1
        assert s["fill_duplicate_sequences"] == []
        assert scenario["checks"]["new_fills_after_restore"] is True
        assert scenario["checks"]["new_completions_after_restore"] is True
        assert scenario["all_checks_ok"] is True
    reverse = next(s for s in replay["scenarios"] if s["name"] == "reversed_supplement_13_before_12")
    assert reverse["summary"]["first_completion_sequence"] == 13
    assert reverse["summary"]["first_filled_transitions"] == 1
    late = next(s for s in replay["scenarios"] if s["name"] == "late_fill_after_first_terminal")
    assert late["summary"]["distinct_fills"] == 2
    assert late["summary"]["fill_qty_total"] == "10"
    # The replay actually validates against the fixture's declared expectations.
    broken = json.loads(json.dumps(c3_doc))
    broken["replay_variant"]["expected_distinct_fills"] = 3
    bad = harness.run_c3_replay(broken)
    assert bad["all_checks_ok"] is False
    # Duplicate fill_ref is deduped by business identity.
    consumer = harness.ReplayConsumer()
    consumer.consume(c3_doc["events"][0])
    consumer.consume(c3_doc["events"][0])
    assert consumer.summary()["distinct_fills"] == 1
    assert consumer.summary()["fill_duplicate_sequences"] == [7]

    # ------------------------------------------------------------ raw WSS peer
    with tempfile.TemporaryDirectory(prefix="p1-wss-test-") as tmp:
        tmp = Path(tmp)
        condition = "0x" + "00" * 32
        save(tmp / "peer.json", dict(
            version="v2", negative_risk=False, asset_id="512",
            fixture_claims={"512": condition}, condition=condition,
            case="full", tif="GTC",
            p1={"wss": True, "wss_ack": False}))
        witness = peer_mod.Witness(tmp)
        server = peer_mod.WssServer(witness, TLS / "localhost.pem", TLS / "localhost-test-key.pem")
        server.start()
        try:
            sock = ws_client(server.port)
            # Application heartbeat before/around auth.
            ws_send_text(sock, "PING")
            _, opcode, payload = ws_recv_frame(sock)
            assert opcode == 1 and payload == b"PONG", (opcode, payload)

            # Raw user subscription with the configured L2 credentials.
            sub = {"auth": {"apiKey": witness.api_key, "secret": witness.hmac_secret.decode(),
                            "passphrase": witness.passphrase}, "type": "user"}
            ws_send_text(sock, json.dumps(sub))
            assert wait_for(lambda: any("wss_subscribe" in row
                                        for row in harness._peer_rows(tmp)), timeout=5)
            assert wait_for(lambda: len(witness.wss_clients) == 1, timeout=2)

            # Wrong credentials must not subscribe.
            bad_sock = ws_client(server.port)
            bad_sub = {"auth": {"apiKey": witness.api_key, "secret": "wrong-secret",
                                "passphrase": witness.passphrase}, "type": "user"}
            ws_send_text(bad_sock, json.dumps(bad_sub))
            assert wait_for(lambda: any("wss_auth_failed" in row
                                        for row in harness._peer_rows(tmp)), timeout=5)
            bad_sock.close()

            # A resting 10-share GTC order (peer's own stored shape).
            oid = "0x" + "ab" * 32
            order = {"id": oid, "metadata": "0x" + "cd" * 32, "tx": "0x" + "ef" * 32,
                     "exchange": "0x" + "12" * 20, "shares": 0, "principal": 0, "fee": 0,
                     "resting": True, "canceled": False, "full_shares": 10,
                     "full_principal": 5_000_000, "full_fee": 500_000,
                     "original_price": "0.5", "asset": "512", "condition": condition,
                     "at_ns": 123456, "fills": []}
            witness.orders[oid] = order
            witness.p1_apply_action({
                "action": "fill", "venue_order_id": oid, "shares": 6,
                "rest_visible_after_ms": 250, "receipt_visible_after_ms": 250,
                "balance_visible_after_ms": 250,
                "hint": True, "hint_events": ["order", "trade"], "hint_status": "MATCHED"})
            scheduled = list(witness.p1_scheduled)
            witness.p1_scheduled = []
            for item in scheduled:
                witness.p1_dispatch(item)

            frames = []
            for _ in range(2):
                _, opcode, payload = ws_recv_frame(sock)
                assert opcode == 1, opcode
                frames.append(json.loads(payload.decode()))
            assert [frame["event_type"] for frame in frames] == ["order", "trade"], frames
            order_frame, trade_frame = frames
            assert order_frame["id"] == oid and order_frame["size_matched"] == "6"
            assert order_frame["original_size"] == "10" and order_frame["status"] == "LIVE"
            assert order_frame["associate_trades"] and order_frame["owner"] == witness.api_key
            assert trade_frame["status"] == "MATCHED" and trade_frame["event_type"] == "trade"
            assert "transaction_hash" not in trade_frame
            leg = trade_frame["maker_orders"][0]
            assert leg["order_id"] == oid and leg["matched_amount"] == "6"
            assert leg["side"] == "BUY" and trade_frame["side"] == "SELL"
            assert trade_frame["id"] == witness.trade_id(order["fills"][0]["tx"])

            # Independent visibility gates: immediately after the fill the REST,
            # receipt and balance reads all still report the old state.
            assert witness.visible_matched(order, "rest") == 0
            assert witness.visible_fills(order, "receipt") == []
            assert witness.units() == witness.starting_units()
            trade_row = witness.trade_row(order, order["fills"][0])
            assert trade_row["id"] == trade_frame["id"]
            assert trade_row["taker_order_id"] == trade_frame["taker_order_id"] != oid
            assert trade_row["maker_orders"][0]["order_id"] == oid
            assert trade_row["maker_orders"][0]["matched_amount"] == "6"
            assert trade_row["transaction_hash"] == order["fills"][0]["tx"]
            time.sleep(0.32)
            assert witness.visible_matched(order, "rest") == 6
            assert len(witness.visible_fills(order, "receipt")) == 1
            assert witness.units() == witness.starting_units() - 3_120_000

            # No raw credential or synthetic secret may appear in peer.jsonl.
            log_text = (tmp / "peer.jsonl").read_text(encoding="utf-8")
            for secret in (witness.hmac_secret.decode(), witness.passphrase, witness.api_key):
                assert secret not in log_text, "credential leaked into peer log"
            sock.close()
        finally:
            for client in list(witness.wss_clients):
                client.close()
            server.stop()

    # E05/E04 peer own-role separation and immutable chain cuts.
    check_peer_roles_and_chain(peer_mod, harness)
    # E01 live process identity capture (one real Win32_Process read).
    check_process_identity_capture(harness)

    # Phase parsing and boolean/units helpers used by the CLI.
    assert harness.parse_phases("after_poll,mid,near_next,0.25") == [
        ("after_poll", 0.08), ("mid", 0.5), ("near_next", 0.85), ("phase_0.25", 0.25)]
    assert harness.canonical("14.50") == "14.5"

    print("PASS P1 tooling: R1 derivation, T07a offline replay, raw WSS auth/PING/frames, independent REST/receipt/balance visibility, no credential leak")


if __name__ == "__main__":
    main()
