"""Controlled partial GTC, unredeemed inventory and an observed reverted claim fee."""
import argparse
from decimal import Decimal
import json
from pathlib import Path
import tempfile
import time
import uuid

from check_perp_order_loss import history, replica, retain
from check_r1_acceptance import Fixture, peer_events, peer_posts, peer_cancels, sha256_file, wallet_order_cycles
from check_supervised_execution import database, pg, read, save, stop_test_supervisor
from check_supervised_retirement import wait_for

KEY = "held-claim"
FEE = "prediction-reverted-fee/1"


def status(f, epoch):
    view = f.control("--config", str(f.out/"control.json"), "--action", "status",
                     "--performance", "historical")
    assert view["mode"] == "LIVE_CONTROLLED" and view["risk_domain"] == f.svc["domain"]["risk_domain"]
    wait_for(lambda: read(f.out/"supervisor-report.json"),
             lambda report: report.get("pid") == f.proc.pid and
             report.get("components", {}).get("service", {}).get("pid") == view["pid"], seconds=8)
    assert view["restore_epoch"] == epoch
    if epoch != 1:
        assert view["gateway_attempted"] == view["gateway_sent"] == 0
        assert view["stopped"] and view["gateway_stopped"]
    # The status file is published asynchronously. A writer ID alone can
    # pair the pre-ACK SENT snapshot with a control response after the ACK.
    # Take holds from that response and check the same cut on disk.
    resp = view["responsibilities"]
    prior = set()

    def same_cut(row):
        if row.get("writer_instance_id") != view["writer_instance_id"]:
            return False
        if row.get("seq") != view["seq"]:
            prior.add(row.get("seq"))
            return False
        return row.get("live_durable_prefix", -1) >= view["live_durable_prefix"]

    snapshot = wait_for(lambda: read(f.out/"service-status.json"), same_cut, seconds=8)
    assert snapshot["restore_epoch"] == epoch
    for key in ("orders", "reserved", "order_count"):
        assert snapshot["responsibilities"][key] == resp[key], key
    if prior:
        print("Waited for writer sequence", epoch, prior, "to", view["seq"], flush=True)
    view["status_sequence"] = snapshot["seq"]
    risk = resp.get("risk", {})
    watch = risk.get("account_watch", {})
    resource = risk.get("resource") or {}
    view["holds"] = dict(reserved=resp.get("reserved"), local=resp.get("orders"),
                         order_count=resp.get("order_count"), external_count=resource.get("external_count"),
                         external_holds=resource.get("external_holds"), watch_state=watch.get("state"),
                         trusted=watch.get("trusted"))
    return {k: view[k] for k in ("pid", "writer_instance_id", "status_sequence", "restore_epoch", "restore_reason",
            "economic_restore_complete", "restore_durable_prefix", "live_durable_prefix", "stopped",
            "gateway_stopped", "gateway_attempted", "gateway_sent", "open_orders", "fills",
            "unresolved_settlement", "financial_reconciliation", "holds")}


def events(rows):
    return [json.loads(r[4]) for r in rows]


def check_peer(f, tx):
    log = peer_events(f.out)
    assert not any("error" in r or r.get("method") == "eth_sendRawTransaction" for r in log)
    assert not peer_cancels(f.out)
    order, = peer_posts(f.out)
    assert order["asset"] == str(f.outcome_zero) and order["resting"] and order["full_shares"] == 10
    assert (order["shares"], order["principal"], order["fee"]) == (4, 2_000_000, 80_000)
    fill, = order["fills"]
    assert fill["tx"] != tx
    def receipts(identity):
        return [r["result"] for r in log if r.get("method") == "eth_getTransactionReceipt"
                and r["params"] == [identity] and r["result"] is not None]
    traded, failed = receipts(fill["tx"]), receipts(tx)
    assert traded and all(r == traded[0] for r in traded)
    assert failed and all(r == failed[0] for r in failed)
    assert traded[0]["status"] == "0x1" and failed[0]["status"] == "0x0"
    assert failed[0]["from"] == f.signer.lower() and failed[0]["logs"] == []
    assert failed[0]["transactionHash"] == tx and traded[0]["transactionHash"] == fill["tx"]
    return order, traded[0], failed[0]


def statement(f, order, failed):
    now = time.time_ns()
    gas = int(failed["gasUsed"], 16) * int(failed["effectiveGasPrice"], 16)
    assert gas == 3_000_000_000_000_000
    wallet = {"pUSD": Decimal(20) - Decimal(order["principal"] + order["fee"]) / 10**6,
              f.instrument: Decimal(order["shares"]), "POL": Decimal(2) - Decimal(gas) / 10**18}
    assert wallet == {"pUSD": Decimal("17.92"), f.instrument: Decimal(4), "POL": Decimal("1.997")}
    domain = f.svc["domain"]
    return dict(schema="myrmeon-account-witness/1", account=f.account, venue=domain["venue"],
                risk_domain=domain["risk_domain"], product=domain["product"], cutoff_ns=now,
                coverage=dict(from_ns=0, through_ns=now, complete=True), positions=[], settlements=[],
                balances=[dict(asset=k, free=format(v, "f"), locked="0") for k, v in wallet.items()])


def original(f, db, stream, tx):
    f.svc["balances"]["POL"] = "2"
    f.svc["domain"]["settlement_assets"] = [f.instrument, "pUSD", "POL"]
    f.venue["redemption_reconcile"] = dict(instrument=f.instrument, market=f.market,
        owners=[dict(strategy="desk-tickets", shares="4")], tx=tx)
    assert f.svc["mode"] == "LIVE_CONTROLLED" and not f.svc["execution_authorizations"]
    assert f.venue["adapter"] == "POLYMARKET_NATIVE_LOOPBACK" and "controlled_redemption" not in f.venue
    save(f.out/"service.json", f.svc)
    f.start()
    f.await_watch()
    assert not peer_posts(f.out)

    def snapshot(label):
        heads, rows = history(db, stream)
        head, = heads
        assert head == (1, len(rows), rows[-1][2])
        print("Journal", label, head[1], [(r[1], r[3]) for r in rows[-8:]], flush=True)
        return head, rows

    # A genuine nontrading prefix. No Reader is running, and this unrelated
    # request is withdrawn before any funds can be reserved.
    f.op("SUBMIT", "withdrawn", **f.review("withdrawn"))
    assert not f.until("withdrawn", "WAITING")["funds_reserved"]
    f.op("WITHDRAW", "withdrawn")
    f.until("withdrawn", "WITHDRAWN")
    assert not peer_posts(f.out)
    time.sleep(.4)
    previous = snapshot("withdrawn")
    f.op("SUBMIT", KEY, **f.review(KEY, duration=120))
    (f.out/"watch-release").touch()
    f.await_watch()
    reader = f.start_reader()
    wait_for(lambda: peer_events(f.out), lambda log: any("ack_blocked" in row for row in log))
    installed = snapshot("handed-off")
    assert any(r[3] == "ORDER_INSTALLED" for r in installed[1])
    assert not any(r[3] in ("ORDER_ACKNOWLEDGED", "FILL_APPLIED") for r in installed[1])
    (f.out/"ack-release").touch()
    partial = f.until(KEY, "PARTIALLY_FILLED")
    assert partial["funds_reserved"] and partial["orders"][0]["filled"] == "4"
    time.sleep(.4)
    matched = snapshot("partial")
    assert sum(r[3] == "FILL_APPLIED" for r in matched[1]) == 1
    assert all(e["payload"].get("source") != FEE for e in events(matched[1]))
    assert any(r.get("method") == "eth_getTransactionReceipt" and r.get("params") == [tx]
               and r["result"] is None for r in peer_events(f.out))
    cutoff = time.time_ns()
    (f.out/"claim-reverted").touch()
    wait_for(lambda: any(e["payload"].get("source") == FEE for e in events(history(db, stream)[1])),
             bool, seconds=15)
    reader.terminate()
    reader.wait(5)
    time.sleep(.4)
    view = status(f, 1)
    stop_test_supervisor(f.proc)
    head, rows = snapshot("reverted")
    assert view["live_durable_prefix"] == len(rows)
    assert view["unresolved_settlement"] and view["financial_reconciliation"]["reverted_fee_count"] == 1
    order, traded, failed = check_peer(f, tx)
    assert partial["order_id"] == order["metadata"][2:]
    for _, prefix in (previous, installed, matched):
        assert rows[:len(prefix)] == prefix
    return previous, installed, matched, head, rows, view, order, traded, failed, cutoff


EXTERNAL = "LIABILITY_COLLECTION: EXTERNAL_WALLET_ORDER_UNRESOLVED"
EXTERNAL_FILL = "LIABILITY_COLLECTION: EXTERNAL_WALLET_FILL_UNRESOLVED"
UNKNOWN_FILLS = "LIABILITY_COLLECTION: WALLET_FILL_HISTORY_UNVERIFIED"


def check_chain_anchor(chain, block_hash, *, fault=None):
    missing_trade = fault in ("hide-trade", "hide-both")
    missing_log = fault in ("hide-log", "hide-both")
    assert chain == dict(status="DISAGREEMENT" if missing_trade or missing_log else "MATCHED",
                         from_block="0", through_block="100", block_hash=block_hash,
                         log_count=int(not missing_log), missing_from_trades=int(missing_trade),
                         missing_from_logs=int(missing_log)), chain


def check_chain_reads(reads, receipt, fault):
    """Verify the actual filter and independent finalized range, including a one-micro fee discrepancy."""
    entry, = receipt["logs"]
    topics = entry["topics"]
    query = dict(address=[entry["address"].lower()], topics=[topics[0], None, topics[2]],
                 fromBlock="0x0", toBlock=entry["blockNumber"])
    expected = [] if fault in ("hide-log", "hide-both", "hide-both-changed") else [entry]
    if fault == "wrong-fee":
        data = bytearray.fromhex(entry["data"][2:])
        assert int.from_bytes(data[128:160], "big") == 80000
        data[128:160] = (80001).to_bytes(32, "big")
        expected = [dict(entry, data="0x" + data.hex())]
    calls = [dict(params=[query], result=expected)]
    if fault not in ("no-receipt", "wrong-fee", "wrong-qty", "hide-both-changed", "no-pin", "wrong-wallet"):
        calls.append(dict(params=[query], result=[] if fault == "second-read" else expected))
    assert reads == calls, reads


def check_fill_history(report, order, tx, *, owned, require_logs=False, fault=None, block_hash=None):
    """The two-page fixture has one real receipt log, regardless of duplicate discovery rows."""
    external = [] if owned else [
        dict(classification="EXTERNAL", venue_order_id=order["id"], native_trade_id="137:" + tx + ":5",
             asset_id=order["asset"], side="BUY", qty="4", gross_pusd="2", fee_pusd="0.08")]
    actual = dict(report["wallet_fill_history"])
    if require_logs or "chain_check" in actual:
        check_chain_anchor(actual.pop("chain_check"), block_hash or "0x" + "ac" * 32, fault=fault)
    assert actual == dict(status="OBSERVED", scope="REGISTERED_CONDITIONS", condition_count=1,
                          page_count=2, transaction_count=1, fill_count=1, external_count=len(external),
                          details_truncated=False, external_fills=external), actual
    return actual


def check_inventory(report, observed, order, *, owned):
    """Join the actual wallet page to the peer's post, then compare the native recovery report."""
    cycles = wallet_order_cycles(observed)
    assert cycles, "No complete wallet open-orders read for this replacement"
    expected = dict(id=order["id"], asset_id=order["asset"], market=order["condition"],
                    side="BUY", order_type="GTC", status="LIVE", price=order["original_price"],
                    original_size=str(order["full_shares"]), size_matched=str(order["shares"]))
    assert all(c["rows"] == [expected] for c in cycles)
    remaining = str(Decimal(expected["original_size"]) - Decimal(expected["size_matched"]))
    assert remaining in ("6", "10")
    foreign = [] if owned else [dict(venue_order_id=order["id"], asset_id=order["asset"],
                                    side="BUY", remaining_qty=remaining, classification="EXTERNAL")]
    inventory = report["wallet_open_inventory"]
    assert inventory["status"] == "OBSERVED" and inventory["open_count"] == 1
    assert not inventory["details_truncated"] and report["recorded_external_order_count"] == 0
    assert inventory["external_count"] == report["external_order_count"] == len(foreign)
    assert inventory["external_orders"] == foreign, inventory
    liability = report["liability_recovery"]
    assert liability["native_collector_ran"] and report["recovery_proof"]["reverse_inventory"] is False
    issues = [] if owned else [EXTERNAL]
    if not owned and "wallet_fill_history" in report:
        if order["shares"]:
            fill, = order["fills"]
            check_fill_history(report, order, fill["tx"], owned=False)
            issues.append(EXTERNAL_FILL)
        else:
            assert report["wallet_fill_history"]["fill_count"] == 0
    assert liability["issues"] == issues
    assert liability["expected_order_count"] == liability["open_count"] == int(owned)
    if owned:
        original, = liability["orders"]
        assert original["status"] == "OPEN" and original["venue_order_id"] == order["id"]
    else:
        assert not liability["orders"] and not liability["complete"]
        assert not liability["narrow_personal_recovery_eligible"]
    print("PASS wallet", report["current_epoch"], "remaining", remaining, "external", len(foreign), flush=True)
    return dict(wallet_open_inventory=inventory, recorded_external_order_count=report["recorded_external_order_count"],
                peer_open_order=expected, completed_wallet_reads=len(cycles))


def unverified_inventory(report, observed, row, fault):
    """An intact local ACK never substitutes for a consistent set of wallet pages."""
    assert report["wallet_open_inventory"] == {"status": "UNVERIFIED"}
    assert report["recorded_external_order_count"] == 0 and report["external_order_count"] is None
    liability = report["liability_recovery"]
    assert not liability["complete"] and not liability["narrow_personal_recovery_eligible"]
    assert not report["can_recheck_personal"] and not report["recovery_proof"]["reverse_inventory"]
    assert liability["issues"] == ["LIABILITY_COLLECTION: WALLET_OPEN_INVENTORY_UNVERIFIED"]
    original, = liability["orders"]
    assert original["status"] == "OPEN" and original["venue_order_id"] == row["id"]
    pages = [(e["get"], e["result"]) for e in observed
             if str(e.get("get", "")).startswith("/data/wallet-open-orders") and "result" in e]
    assert pages and pages[0][0] == "/data/wallet-open-orders"
    if fault == "cycle":
        assert not wallet_order_cycles(observed)
        assert pages[0][1] == dict(data=[row], next_cursor="repeat")
        assert "cursor=repeat" in pages[1][0] and pages[1][1] == dict(data=[], next_cursor="repeat")
    else:
        expected = [] if fault == "missing" else [row, row]
        assert pages[0][1] == dict(data=expected, next_cursor="LTE=")
    return dict(wallet_open_inventory=report["wallet_open_inventory"], external_order_count=None,
                recorded_external_order_count=0, fault=fault, first_pages=pages[:2])


def unfilled_control(f, db, folder):
    """The same 20 pUSD, no fill and no fee in either view. Only the original order ownership changes."""
    assert f.svc["mode"] == "LIVE_CONTROLLED" and f.venue["adapter"] == "POLYMARKET_NATIVE_LOOPBACK"
    assert not f.svc["execution_authorizations"] and set(f.svc["recovery"]) == {"pg"}
    assert "controlled_redemption" not in f.venue and "redemption_reconcile" not in f.venue
    stream = "domain:" + f.svc["domain"]["risk_domain"]
    journal = read(f.out/"journal.json")
    source = journal["pg"]
    assert source == f.svc["recovery"]["pg"] == read(f.root/"test.json")["pg"]
    f.start()
    f.await_watch()
    f.op("SUBMIT", "withdrawn", **f.review("withdrawn"))
    assert not f.until("withdrawn", "WAITING")["funds_reserved"]
    f.op("WITHDRAW", "withdrawn")
    f.until("withdrawn", "WITHDRAWN")
    wait_for(lambda: history(db, stream)[0], lambda h: h and h[-1][1] == 2)
    prior_heads, prior_rows = history(db, stream)
    assert not peer_posts(f.out)
    assert [r[3] for r in prior_rows] == ["PERSONAL_REQUEST_CHANGED"] * 2
    assert prior_heads == [(1, 2, prior_rows[-1][2])]
    f.op("SUBMIT", KEY, **f.review(KEY, duration=120))
    (f.out/"watch-release").touch()
    reader = f.start_reader()
    current = f.until(KEY, "ACKED")
    assert current["funds_reserved"] and current["orders"][0]["filled"] == "0"
    post, = peer_posts(f.out)
    assert post["resting"] and post["full_shares"] == 10 and not post.get("fills")
    assert post["shares"] == post["principal"] == post["fee"] == 0
    assert current["order_id"] == post["metadata"][2:]
    assert not any(s in r[4] for r in prior_rows for s in (current["order_id"], post["id"], KEY))
    # Require a fresh, post-admission wallet observation before freezing the peer.
    start = len(peer_events(f.out))
    def peer_balances():
        observed = peer_events(f.out)[start:]
        amounts = {}
        for row in observed:
            if row.get("method") != "eth_call":
                continue
            request = row["params"][0]["data"]
            if request.startswith("0x70a08231"):
                asset = "pUSD"
            elif request.startswith("0x00fdd58e") and int(request[-64:], 16) == f.outcome_zero:
                asset = f.instrument
            else:
                continue
            amount = int(row["result"], 16)
            assert amounts.setdefault(asset, amount) == amount
        return amounts if wallet_order_cycles(observed) else {}

    balance = wait_for(peer_balances, lambda amounts: len(amounts) == 2, seconds=20)
    assert balance == {"pUSD": 20_000_000, f.instrument: 0}
    initial = status(f, 1)
    assert initial["gateway_sent"] == initial["gateway_attempted"] == initial["open_orders"] == 1
    assert initial["fills"] == 0 and initial["holds"]["reserved"] == [dict(asset="pUSD", amount="5.5")]
    local, = initial["holds"]["local"]
    assert local["state"] == "ACKED" and local["order_id"] == current["order_id"]
    reader.terminate()
    reader.wait(5)
    stop_test_supervisor(f.proc)
    heads, rows = history(db, stream)
    assert heads == [(1, len(rows), rows[-1][2])] and rows[:len(prior_rows)] == prior_rows
    assert rows[-1][3] == "ORDER_ACKNOWLEDGED" and not any(r[3] == "FILL_APPLIED" for r in rows)
    now = time.time_ns()
    page = dict(schema="myrmeon-account-witness/1", account=f.account, venue="polymarket",
                risk_domain=f.svc["domain"]["risk_domain"], product="PREDICTION_CLAIM", cutoff_ns=now,
                coverage=dict(from_ns=0, through_ns=now, complete=True), positions=[], settlements=[],
                balances=[dict(asset=k, free=str(v // 1_000_000), locked="0") for k, v in balance.items()])
    account = f.out/"account-snapshot.json"
    save(account, page)
    retain(folder, "unfilled-original", dict(head=heads, prior=prior_heads, order=post, status=initial,
           peer_balance_units=balance, account=page))
    writers = {initial["writer_instance_id"]}
    faults = {5: "missing", 6: "duplicate", 7: "cycle"}
    for epoch in range(2, 9):
        owned = epoch >= 4
        fault = faults.get(epoch)
        if epoch >= 5:
            fixture = {
                "missing": dict(data=[], next_cursor="LTE=", omit_local_id=post["id"]),
                "duplicate": dict(data=[original], next_cursor="LTE="),
                "cycle": dict(pages=[dict(data=[], next_cursor="repeat"), dict(data=[], next_cursor="repeat")]),
                None: dict(data=[], next_cursor="LTE="),
            }[fault]
            save(f.out/"external-orders.json", fixture)
        if epoch == 3:
            with pg.connect(**target) as copy:
                marks, keep = history(copy, stream)
        else:
            marks, keep = (heads, rows) if owned else (prior_heads, prior_rows)
            target = replica(db, source, stream, epoch, marks, keep)
        save(f.out/"journal.json", dict(journal, pg=target))
        save(f.out/"service.json", dict(f.svc, recovery=dict(pg=target, account_witness=str(account))))
        start = len(peer_events(f.out))
        proc = f.start()
        try:
            path = f.out/"service-ready.json"
            wait_for(lambda: read(path).get("restore_epoch") if path.exists() else None,
                     lambda value: value == epoch)
            first = status(f, epoch)
            detail = read(f.out/"service-status.recovery.json")
            print("Status", "unfilled", epoch, first["restore_reason"], detail.get("witness_differences"), flush=True)
            assert first["writer_instance_id"] not in writers
            writers.add(first["writer_instance_id"])
            time.sleep(1.3)
            later = status(f, epoch)
            assert first["writer_instance_id"] == later["writer_instance_id"]
        finally:
            stop_test_supervisor(proc)
        assert history(db, stream) == (heads, rows)
        observed = peer_events(f.out)[start:]
        assert peer_posts(f.out) == [post] and not peer_cancels(f.out)
        assert not any("error" in r or r.get("method") == "eth_sendRawTransaction" for r in observed)
        assert detail["current_epoch"] == epoch and detail["account_witness_configured"]
        assert detail["durable_prefix"] == len(keep) and detail["durable_digest"] == keep[-1][2]
        assert detail["account_history_floor_ns"] <= now <= detail["observation_utc_ns"]
        assert detail["recovery_proof"]["account_history"] and detail["account_authority"] == "EXTERNAL"
        complete = owned and fault is None
        if fault:
            assert detail["witness_differences"] == ["LIABILITY_COLLECTION: WALLET_OPEN_INVENTORY_UNVERIFIED"]
            proof = unverified_inventory(detail, observed, original, fault)
        else:
            assert detail["witness_differences"] == ([] if owned else [EXTERNAL])
            proof = check_inventory(detail, observed, post, owned=owned)
            if epoch == 4:
                original = proof["peer_open_order"]
        reason = "DURABLE_REPLAY_AND_VENUE_RECONCILIATION_COMPLETE" if complete else "VENUE_RECONCILIATION_INCOMPLETE"
        for view in (first, later):
            assert view["restore_reason"] == detail["reason"] == reason
            assert view["economic_restore_complete"] is complete
            assert view["fills"] == 0 and view["open_orders"] == int(owned)
            assert view["holds"]["local"] == (initial["holds"]["local"] if owned else [])
            assert view["holds"]["reserved"] == (initial["holds"]["reserved"] if owned else [])
            assert view["financial_reconciliation"]["account_differences"] == []
        with pg.connect(**target) as copy:
            after_heads, after = history(copy, stream)
        assert after[:len(keep)] == keep and after_heads[:len(marks)] == marks
        added = events(after[len(keep):])
        assert len(added) == int(epoch != 3)
        for event in added:
            assert event["type"] == "RECOVERY_OBSERVED"
            item = event["payload"]
            assert item["disposition"] == "ACCOUNT_DIFFERENCES" and item["differences"] == []
            assert item["witness"] == page
        assert later["live_durable_prefix"] == len(after)
        retain(folder, f"unfilled-{epoch}", dict(before=marks, after=after_heads, status=later,
               account_witness=page, differences=detail["witness_differences"], proof=detail["recovery_proof"],
               liability=detail["liability_recovery"], posts=0, cancels=0, broadcasts=0, **proof))
        print("PASS unfilled", epoch, reason, "wallet unchanged, no executions", flush=True)


def cuts(f, db, stream, tx, folder, *, wallet_inventory=False):
    previous, installed, matched, head, rows, initial, order, traded, failed, cutoff = original(f, db, stream, tx)
    evidence = statement(f, order, failed)
    journal = read(f.out/"journal.json")
    source = journal["pg"]
    assert source == f.svc["recovery"]["pg"] == read(f.root/"test.json")["pg"]
    assert head[1] == len(rows) and len(rows) == len(matched[1]) + 1
    assert initial["fills"] == initial["open_orders"] == initial["gateway_attempted"] == initial["gateway_sent"] == 1
    identity = order["metadata"][2:]
    origin = events(rows)
    fill, = [e for e in origin if e["type"] == "FILL_APPLIED"]
    fee = origin[-1]
    assert fee["type"] == "RECONCILIATION_INSTALLED" and fee["payload"]["source"] == FEE
    receipt = fee["payload"]["receipt"]
    assert receipt["fee_wei"] == "3000000000000000" and receipt["fee_asset"] == "POL"
    assert receipt["wallet"] == receipt["fee_payer"] == f.signer.lower() and receipt["tx"] == tx
    assert receipt["status"] == "TRANSACTION_REVERTED" and receipt["block_hash"] == failed["blockHash"]
    assert initial["financial_reconciliation"]["reverted_fees"] == [receipt]
    assert fill["order_ref"] == identity
    def verify_fill(row):
        assert row["order_ref"] == identity and row["strategy_instance"] == "desk-tickets"
        item = row["payload"]
        assert item["native_trade_id"] == "137:" + traded["transactionHash"] + ":5"
        assert (item["qty"], item["price"], item["fee"]) == ("4", "0.5", "0.08")
        assert item["report"]["venue_order_id"] == order["id"]
        assert item["report"]["gross_quote"] == "2" and item["report"]["fee_asset"] == "pUSD"
        assert item["settlement"] == fill["payload"]["settlement"]
    verify_fill(fill)
    hold, = initial["holds"]["local"]
    assert hold["order_id"] == identity and hold["strategy"] == "desk-tickets"
    assert hold["state"] == "PARTIALLY_FILLED" and hold["installed_qty"] == "4"
    assert hold["reserved_cash"] == "3.42" and initial["holds"]["reserved"] == [dict(asset="pUSD", amount="3.42")]
    assert order["full_shares"] - int(hold["installed_qty"]) == 6
    print("Opening", initial["holds"]["reserved"], initial["holds"]["order_count"], flush=True)
    prior = dict(evidence, cutoff_ns=cutoff, coverage=dict(from_ns=0, through_ns=cutoff, complete=True),
                 balances=[dict(row, free="2") if row["asset"] == "POL" else row for row in evidence["balances"]])
    omitted = rows[len(previous[1]):-1]
    assert all(r[3] in ("PERSONAL_REQUEST_CHANGED", "ORDER_INSTALLED", "TRANSPORT_INSTALLED",
                         "ORDER_ACKNOWLEDGED", "FILL_APPLIED") for r in omitted)
    other = previous[1] + rows[-1:]
    assert not any(value in row[4] for row in other for value in (KEY, identity, order["id"]))
    retain(folder, "original", dict(head=head, peer_order=order, status=initial, evidence=evidence, prior=prior,
           trade_receipt=traded, external_revert=failed, order_loss=[r[1] for r in omitted],
           history=[dict(sequence=r[1], event_id=r[2], kind=r[3]) for r in rows],
           heads=[pair[0] for pair in (previous, installed, matched)], fill=fill, fee=fee))
    cases = [("single-fill", [head], [r for r in rows if r[1] != fill["sequence"]], "RESTORE_FAILED"),
             ("all-orders", [head], other, "RESTORE_FAILED"),
             ("without-watermark", [], other, "NO_DURABLE_PREFIX"),
             ("before-order", [previous[0]], previous[1], "VENUE_RECONCILIATION_INCOMPLETE"),
             ("before-ack", [installed[0]], installed[1], "VENUE_RECONCILIATION_INCOMPLETE"),
             ("before-revert", [matched[0]], matched[1], "VENUE_RECONCILIATION_INCOMPLETE"),
             ("then-revert", [matched[0]], matched[1], "DURABLE_REPLAY_AND_VENUE_RECONCILIATION_COMPLETE"),
             ("intact", [head], rows, "VENUE_RECONCILIATION_INCOMPLETE"),
             ("intact-repeat", None, None, "VENUE_RECONCILIATION_INCOMPLETE"),
             ("then-repeat", None, None, "VENUE_RECONCILIATION_INCOMPLETE")]
    writers = {initial["writer_instance_id"]}
    account = f.out/"account-snapshot.json"
    late_target = None
    for epoch, (label, marks, keep, expected) in enumerate(cases, 2):
        page = prior if label == "then-revert" else evidence
        if label == "then-repeat":
            assert late_target
            target = late_target
            page = statement(f, order, failed)
        save(account, page)
        if marks is None:
            with pg.connect(**target) as copy:
                marks, keep = history(copy, stream)
        else:
            target = replica(db, source, stream, epoch, marks, keep)
        if label == "then-revert":
            late_target = target
        save(f.out/"journal.json", dict(journal, pg=target))
        save(f.out/"service.json", dict(f.svc, recovery=dict(pg=target, account_witness=str(account))))
        print("CUT", label, epoch, len(keep), flush=True)
        start = len(peer_events(f.out))
        proc = f.start()
        try:
            def ready():
                assert proc.poll() is None
                path = f.out/"service-ready.json"
                return read(path).get("restore_epoch") if path.exists() else None
            wait_for(ready, lambda current: current == epoch, seconds=20)
            view = status(f, epoch)
            assert view["writer_instance_id"] not in writers
            writers.add(view["writer_instance_id"])
            detail = read(f.out/"service-status.recovery.json")
            differences = detail.get("witness_differences", [])
            print("Status", label, view["restore_reason"], view["open_orders"], view["fills"],
                  view["financial_reconciliation"].get("reverted_fee_count", 0), differences, flush=True)
            time.sleep(1.3)
            if label == "then-revert":
                wait_for(lambda: read(f.out/"service-status.json")["financial_reconciliation"].get("reverted_fee_count"),
                         lambda count: count == 1, seconds=12)
            later = status(f, epoch)
            assert later["writer_instance_id"] == view["writer_instance_id"]
            assert later["restore_reason"] == view["restore_reason"] == detail["reason"] == expected
            assert view["economic_restore_complete"] == later["economic_restore_complete"] == (label == "then-revert")
        finally:
            stop_test_supervisor(proc)
        assert check_peer(f, tx) == (order, traded, failed)
        observed = peer_events(f.out)[start:]
        assert history(db, stream) == ([head], rows)
        with pg.connect(**target) as copy:
            after_heads, after = history(copy, stream)
        assert after[:len(keep)] == keep and after_heads[:len(marks)] == marks
        added = events(after[len(keep):])
        print("Events", label, [(e["type"], e["payload"].get("disposition")) for e in added], flush=True)
        info = {key: detail[key] for key in ("reason", "current_epoch", "durable_prefix", "durable_digest",
               "recovery_proof", "witness_differences", "account_authority", "liability_recovery",
               "external_order_count", "reconciled_in_memory") if key in detail}
        if expected == "RESTORE_FAILED":
            gap = f"expected {len(rows)} stored rows (absolute sequences 1..={len(rows)}), found {len(keep)}"
            assert "durable prefix gap for stream " + stream in detail["error"] and gap in detail["error"]
            info["verified_gap"] = gap
        if wallet_inventory and expected not in ("RESTORE_FAILED", "NO_DURABLE_PREFIX"):
            info.update(check_inventory(detail, observed, order, owned=label != "before-order"))
        # A wallet collection issue blocks recovery without becoming a ledger discrepancy.
        issues = [EXTERNAL] if wallet_inventory and label == "before-order" else []
        discovered_fill = wallet_inventory and label == "before-order" and "wallet_fill_history" in detail
        if discovered_fill:
            issues.append(EXTERNAL_FILL)
            info["wallet_fill_history"] = detail["wallet_fill_history"]
        assert differences[:len(issues)] == issues
        account_gaps = differences[len(issues):]
        dispositions = [e["payload"].get("disposition") for e in added]
        expected_rows = {
            "before-order": ["ACCOUNT_DIFFERENCES"],
            "before-ack": [None, None, None, "ACCOUNT_DIFFERENCES"],
            "before-revert": ["ACCOUNT_DIFFERENCES"],
            "then-revert": ["ACCOUNT_DIFFERENCES", None],
            "then-repeat": ["ACCOUNT_DIFFERENCES"],
            "intact": ["ACCOUNT_DIFFERENCES"],
        }
        assert dispositions == expected_rows.get(label, [])
        if label == "before-ack":
            assert [e["type"] for e in added[:3]] == ["ORDER_ACKNOWLEDGED", "FILL_APPLIED", "RECOVERY_OBSERVED"]
        for e in added:
            if e["payload"].get("disposition") == "ACCOUNT_DIFFERENCES":
                assert e["payload"]["witness"] == page and e["payload"]["differences"] == account_gaps
        if expected in ("RESTORE_FAILED", "NO_DURABLE_PREFIX"):
            assert not added and later["fills"] == later["open_orders"] == 0
            assert later["holds"]["local"] == later["holds"]["reserved"] == []
        else:
            assert detail["current_epoch"] == epoch and detail["account_witness_configured"]
            assert detail["liability_recovery"]["native_collector_ran"]
            assert detail["durable_prefix"] == len(keep) and detail["durable_digest"] == keep[-1][2]
            assert detail["account_history_floor_ns"] <= page["cutoff_ns"] <= detail["observation_utc_ns"]
            assert not detail["recovery_proof"]["reverse_inventory"] and detail["external_order_count"] == int(EXTERNAL in issues)
            known = int(label != "before-order")
            liability = detail["liability_recovery"]
            assert liability["expected_order_count"] == liability["open_count"] == known
            assert later["fills"] == later["open_orders"] == known
            assert later["holds"]["order_count"] == known
            assert later["holds"]["reserved"] == (initial["holds"]["reserved"] if known else [])
            assert later["holds"]["local"] == ([hold] if known else [])
            assert after_heads[-1][1:] == (len(after), after[-1][2])
            assert detail["recovery_proof"]["account_history"] == (label == "then-revert")
            assert later["live_durable_prefix"] == len(after)
            if known:
                verify_fill(next(e for e in events(after) if e["type"] == "FILL_APPLIED"))
            gaps = [] if label == "then-revert" else ["POL external 1.997, accounted 2"]
            if not known:
                gaps += ["pUSD external 17.92, accounted 20", f"{f.instrument} external 4, accounted 0"]
            assert account_gaps == sorted(gaps)
            assert later["financial_reconciliation"]["account_differences"] == account_gaps
        expected_fees = int(label in ("then-revert", "then-repeat", "intact", "intact-repeat"))
        assert later["financial_reconciliation"].get("reverted_fee_count", 0) == expected_fees
        if expected_fees:
            assert later["financial_reconciliation"]["reverted_fees"] == [receipt]
            assert later["unresolved_settlement"]
        assert all(e["type"] not in ("ORDER_INSTALLED", "TRANSPORT_INSTALLED", "ORDER_SENT") for e in added)
        assert not any(e["payload"].get("disposition") in ("PREDICTION_REDEMPTION_SETTLED",
                       "PREDICTION_REDEMPTION_RESERVED") for e in events(after))
        assert sum(r[3] == "FILL_APPLIED" for r in after) <= 1
        charged = [e["payload"]["receipt"] for e in events(after) if e["payload"].get("source") == FEE]
        assert charged == ([] if label in ("before-order", "before-ack", "before-revert") else [receipt])
        reads = [r for r in observed if r.get("method") == "eth_getTransactionReceipt" and r.get("result")]
        trade_reads = sum(r["params"] == [traded["transactionHash"]] for r in reads)
        gas_reads = sum(r["params"] == [tx] for r in reads)
        assert bool(trade_reads) == (bool(later["fills"]) or discovered_fill)
        assert gas_reads == int(label == "then-revert")
        retain(folder, label, dict(before=marks, retained=[r[1] for r in keep], after=after_heads, witness=page,
               additions=[dict(sequence=e["sequence"], kind=e["type"], event_id=e["event_id"],
                               disposition=e["payload"].get("disposition")) for e in added],
               status=later, proof=info, posts=0, cancels=0, broadcasts=0,
               local_fee_facts=len(charged), recovered_fills=[e for e in added if e["type"] == "FILL_APPLIED"],
               trade_receipt_reads=trade_reads, reverted_receipt_reads=gas_reads))
        print("PASS", label, expected, "zero order or redemption writes", flush=True)


def closed_original(f, db, stream, folder, custody):
    """A real durable pre-submit head and a complete closed GTC on the same synthetic account."""
    assert f.svc["mode"] == "LIVE_CONTROLLED" and f.venue["adapter"] == "POLYMARKET_NATIVE_LOOPBACK"
    assert not f.svc["execution_authorizations"] and set(f.svc["recovery"]) == {"pg"}
    assert "controlled_redemption" not in f.venue and "redemption_reconcile" not in f.venue
    f.start()
    f.await_watch()
    f.op("SUBMIT", "withdrawn", **f.review("withdrawn"))
    assert not f.until("withdrawn", "WAITING")["funds_reserved"]
    f.op("WITHDRAW", "withdrawn")
    f.until("withdrawn", "WITHDRAWN")
    wait_for(lambda: history(db, stream)[0], lambda h: h and h[-1][1] == 2)
    prior = history(db, stream)
    assert not peer_posts(f.out) and [r[3] for r in prior[1]] == ["PERSONAL_REQUEST_CHANGED"] * 2
    assert prior[0] == [(1, 2, prior[1][-1][2])]
    f.op("SUBMIT", KEY, **f.review(KEY, duration=120))
    (f.out/"watch-release").touch()
    reader = f.start_reader()
    current = f.until(KEY, "ACKED")
    post, = peer_posts(f.out)
    assert current["order_id"] == post["metadata"][2:] and current["funds_reserved"]
    assert post["resting"] and post["full_shares"] == 10 and not post.get("fills")
    assert post["asset"] == str(f.outcome_zero) and post["original_price"] == "0.5"
    staged = dict(venue_order_id=post["id"], fills=[dict(shares=4, principal=2_000_000, fee=80_000)], canceled=True)
    save(f.out/"peer-evidence.json", staged)
    done = f.until(KEY, "CANCELED", "CANCELLED", seconds=20)
    assert not done["funds_reserved"] and done["orders"][0]["filled"] == "4"
    start = len(peer_events(f.out))

    def balances():
        observed = peer_events(f.out)[start:]
        amounts = {}
        for row in observed:
            if row.get("method") != "eth_call":
                continue
            call = row["params"][0]["data"]
            if call.startswith("0x70a08231"):
                asset = "pUSD"
            elif call.startswith("0x00fdd58e") and int(call[-64:], 16) == f.outcome_zero:
                asset = f.instrument
            else:
                continue
            value = int(row["result"], 16)
            assert amounts.setdefault(asset, value) == value
        return amounts if wallet_order_cycles(observed) else {}

    actual = wait_for(balances, lambda b: len(b) == 2, seconds=20)
    assert actual == {"pUSD": 17_920_000, f.instrument: 4_000_000}
    initial = status(f, 1)
    assert initial["gateway_attempted"] == initial["gateway_sent"] == initial["fills"] == 1
    assert initial["open_orders"] == 0 and initial["holds"]["reserved"] == []
    if custody:
        from spot_archive_custody import canonical, digest
        # Retain the pre-loss peer observation in the parent, outside the
        # service, replacement database, working list and future query pages.
        originals = [e["result"] for e in peer_events(f.out)
                     if e.get("method") == "eth_getTransactionReceipt" and e["result"]]
        assert originals and all(r == originals[0] for r in originals)
        original = originals[0]
        assert original["status"] == "0x1" and len(original["logs"]) == 1
        proof = dict(schema="controlled-polygon-receipts/1", account=f.account, wallet=f.signer.lower(),
                     receipts=[dict(tx=original["transactionHash"], sha256=digest(original))])
        f.env["MYRMEON_RV1_CLAIM_RECEIPTS"] = canonical(proof)
        retain(folder, "pre-loss-receipt", dict(proof=proof, receipt=original))
    reader.terminate()
    reader.wait(5)
    stop_test_supervisor(f.proc)
    heads, rows = history(db, stream)
    print("Journal", [(r[1], r[3]) for r in rows], flush=True)
    assert heads == [(1, len(rows), rows[-1][2])] and rows[:2] == prior[1]
    assert initial["live_durable_prefix"] == len(rows)
    ack, fill, terminal = [e for e in events(rows) if e["type"] in
                           ("ORDER_ACKNOWLEDGED", "FILL_APPLIED", "ORDER_TERMINAL")]
    assert ack["type"] == "ORDER_ACKNOWLEDGED" and ack["payload"]["venue_order_id"] == post["id"]
    assert fill["type"] == "FILL_APPLIED" and fill["strategy_instance"] == "desk-tickets"
    assert terminal["type"] == "ORDER_TERMINAL" and terminal["payload"]["state"] in ("CANCELED", "CANCELLED")
    assert ack["order_ref"] == fill["order_ref"] == terminal["order_ref"] == current["order_id"]
    item = fill["payload"]
    assert (item["qty"], item["price"], item["fee"]) == ("4", "0.5", "0.08")
    assert item["report"]["venue_order_id"] == post["id"]
    assert item["report"]["gross_quote"] == "2" and item["report"]["fee_asset"] == "pUSD"
    assert not any(s in r[4] for r in prior[1] for s in (current["order_id"], post["id"], KEY, item["native_trade_id"]))
    log = peer_events(f.out)
    assert [r["applied_peer_evidence"] for r in log if "applied_peer_evidence" in r] == [staged]
    direct = [r["result"] for r in log if r.get("get") == "/data/order/" + post["id"]]
    assert direct[-1]["status"] == "CANCELED" and direct[-1]["size_matched"] == "4"
    assert all(not cycle["rows"] for cycle in wallet_order_cycles(log[start:]))
    trades = [r["result"]["data"] for r in log if r.get("get", "").startswith("/data/trades?")
              and r["result"]["data"]]
    trade, duplicate = trades[-1]
    assert trade == duplicate and trade["asset_id"] == post["asset"] and trade["market"] == post["condition"]
    assert trade["size"] == "4" and trade["price"] == "0.5"
    maker, = trade["maker_orders"]
    assert maker["maker_address"].lower() == f.signer.lower() and maker["order_id"] == post["id"]
    assert maker["side"] == "BUY" and maker["matched_amount"] == "4"
    tx = trade["transaction_hash"]
    assert item["native_trade_id"] == "137:" + tx + ":5"
    receipts = [r["result"] for r in log if r.get("method") == "eth_getTransactionReceipt" and r["params"] == [tx]]
    receipt = receipts[0]
    assert receipt["status"] == "0x1" and receipt["transactionHash"] == tx and all(r == receipt for r in receipts)
    entry, = receipt["logs"]
    assert entry["logIndex"] == "0x5" and entry["transactionHash"] == tx
    now = time.time_ns()
    page = dict(schema="myrmeon-account-witness/1", account=f.account, venue="polymarket",
                risk_domain=f.svc["domain"]["risk_domain"], product="PREDICTION_CLAIM", cutoff_ns=now,
                coverage=dict(from_ns=0, through_ns=now, complete=True), positions=[], settlements=[],
                balances=[dict(asset=k, free=format(Decimal(v)/10**6, "f"), locked="0") for k, v in actual.items()])
    retain(folder, "closed-original", dict(heads=heads, prior=prior[0], status=initial, post=post,
           staged=staged, direct=direct[-1], peer_trade_rows=trades[-1], receipt=receipt, account=page,
           peer_balance_units=actual, ack=ack, fill=fill, terminal=terminal,
           history=[dict(sequence=r[1], event_id=r[2], kind=r[3]) for r in rows]))
    return prior, (heads, rows), page, post, trade, receipt, initial


def closed_history(f, db, folder, *, crosscheck, custody):
    stream = "domain:" + f.svc["domain"]["risk_domain"]
    journal = read(f.out/"journal.json")
    source = journal["pg"]
    assert source == f.svc["recovery"]["pg"] == read(f.root/"test.json")["pg"]
    prior, full, page, post, trade, receipt, initial = closed_original(f, db, stream, folder, custody)
    account = f.out/"account-snapshot.json"
    save(account, page)
    writers = {initial["writer_instance_id"]}
    cases = ["intact", "missing", "repeat"]
    if crosscheck:
        cases.extend(["silent", "silent-repeat", "intact-silent", "omitted-log", "no-receipt",
                      "wrong-fee", "wrong-qty", "intact-second-read", "intact-again"])
    cases.extend(["unavailable", "intact-unavailable"])
    if custody:
        cases = ["intact", "missing", "both", "both-repeat", "both-changed", "intact-both",
                 "intact-no-pin", "intact-wrong-wallet", "intact-again"]
        key = "MYRMEON_RV1_CLAIM_RECEIPTS"
        original = f.env[key]
    # Slots name fresh databases only. A repeated cut reuses its actual post-restore head.
    slots = iter(range(2, 10))
    targets = {}
    reuse = {"repeat": "missing", "silent-repeat": "silent", "wrong-fee": "no-receipt",
             "wrong-qty": "no-receipt", "intact-second-read": "intact", "intact-again": "intact"}
    faults = {"silent": "hide-trade", "silent-repeat": "hide-trade", "intact-silent": "hide-trade",
              "omitted-log": "hide-log", "wrong-fee": "wrong-fee", "no-receipt": "no-receipt",
              "wrong-qty": "wrong-qty", "intact-second-read": "second-read"}
    if custody:
        reuse.update({"both-repeat": "both", "both-changed": "both", "intact-both": "intact",
                      "intact-no-pin": "intact", "intact-wrong-wallet": "intact"})
        faults.update({"both": "hide-both", "both-repeat": "hide-both", "both-changed": "hide-both-changed",
                       "intact-both": "hide-both", "intact-no-pin": "no-pin", "intact-wrong-wallet": "wrong-wallet"})
    for epoch, label in enumerate(cases, 2):
        owned = label.startswith("intact")
        unavailable_fixture = label.endswith("unavailable")
        fault = faults.get(label)
        complete = owned and not unavailable_fixture and not fault
        if label in reuse:
            target = targets[reuse[label]]
            with pg.connect(**target) as copy:
                marks, keep = history(copy, stream)
        else:
            marks, keep = full if owned else prior
            target = replica(db, source, stream, next(slots), marks, keep)
            targets[label] = target
        if crosscheck:
            if custody:
                f.env[key] = original
                if fault == "no-pin":
                    del f.env[key]
                elif fault == "wrong-wallet":
                    f.env[key] = json.dumps(dict(json.loads(original), wallet="0x" + "00" * 20))
            save(f.out/"history-fault.json", dict(fault=None if fault in ("no-pin", "wrong-wallet") else fault))
        if label == "unavailable":
            (f.out/"fail-order-queries").touch()
        save(f.out/"journal.json", dict(journal, pg=target))
        save(f.out/"service.json", dict(f.svc, recovery=dict(pg=target, account_witness=str(account))))
        start = len(peer_events(f.out))
        proc = f.start()
        try:
            path = f.out/"service-ready.json"
            wait_for(lambda: read(path).get("restore_epoch") if path.exists() else None,
                     lambda value: value == epoch, seconds=25)
            first = status(f, epoch)
            assert first["writer_instance_id"] not in writers
            writers.add(first["writer_instance_id"])
            time.sleep(1.3)
            later = status(f, epoch)
            assert first["writer_instance_id"] == later["writer_instance_id"]
            detail = read(f.out/"service-status.recovery.json")
        finally:
            stop_test_supervisor(proc)
        log = peer_events(f.out)
        observed = log[start:]
        assert peer_posts(f.out) == [post] and not peer_cancels(f.out)
        assert not any("error" in r or r.get("method") == "eth_sendRawTransaction" for r in log)
        assert history(db, stream) == full
        with pg.connect(**target) as copy:
            after_heads, after = history(copy, stream)
        assert after[:len(keep)] == keep and after_heads[:len(marks)] == marks
        added = events(after[len(keep):])
        cycles = wallet_order_cycles(observed)
        pages = [r["result"] for r in observed if r.get("get", "").startswith("/data/trades?")]
        unavailable = sum(r.get("queries_failed") == "/data/trades" for r in observed)
        receipts = [r["result"] for r in observed if r.get("method") == "eth_getTransactionReceipt"]
        log_reads = [dict(params=r["params"], result=r["result"]) for r in observed
                     if r.get("method") == "eth_getLogs"]
        info = {k: detail[k] for k in ("recovery_proof", "reason", "liability_recovery", "wallet_open_inventory",
               "wallet_fill_history", "recorded_external_order_count", "external_order_count", "durable_prefix",
               "current_epoch", "account_authority", "witness_differences", "durable_digest") if k in detail}
        retain(folder, "closed-" + label, dict(before=marks, after=after_heads, proof=info, account=page, status=later,
               additions=[dict(kind=e["type"], sequence=e["sequence"], disposition=e["payload"].get("disposition")) for e in added],
               wallet_cycles=cycles, trade_pages=pages, trade_queries_failed=unavailable,
               log_reads=log_reads, fault=fault, receipt_reads=len(receipts),
               receipt_results=receipts, posts=0, cancels=0, broadcasts=0))
        print("READ", label, info.get("wallet_fill_history"), info["witness_differences"],
              "pages", len(pages), "receipts", len(receipts), "failed", unavailable, flush=True)
        assert cycles and all(not cycle["rows"] for cycle in cycles)
        assert detail["wallet_open_inventory"] == dict(status="OBSERVED", open_count=0, external_count=0,
                                                        external_orders=[], details_truncated=False)
        assert detail["external_order_count"] == detail["recorded_external_order_count"] == 0
        assert detail["current_epoch"] == epoch and detail["account_witness_configured"]
        assert detail["durable_prefix"] == len(keep) and detail["durable_digest"] == keep[-1][2]
        assert detail["account_history_floor_ns"] <= page["cutoff_ns"] <= detail["observation_utc_ns"]
        assert not detail["recovery_proof"]["reverse_inventory"]
        liability = detail["liability_recovery"]
        assert liability["native_collector_ran"] and liability["complete"] is complete
        assert liability["expected_order_count"] == 0 and not liability["orders"]
        assert not liability["narrow_personal_recovery_eligible"]
        assert detail["account_authority"] == "EXTERNAL" and detail["recovery_proof"]["account_history"] is owned
        if fault == "hide-both-changed":
            entry, = receipt["logs"]
            assert receipts == [dict(receipt, logs=[dict(entry, logIndex="0x6")])]
        elif fault == "no-receipt":
            assert receipts and all(row is None for row in receipts)
        else:
            assert all(row == receipt for row in receipts)
        if unavailable_fixture:
            assert unavailable and not pages and not log_reads
            assert not owned or receipts
        else:
            expected_trades = [] if fault in ("hide-trade", "hide-both", "hide-both-changed") else [trade, trade]
            if fault == "wrong-qty":
                maker, = trade["maker_orders"]
                fewer = dict(trade, size="3", maker_orders=[dict(maker, matched_amount="3")])
                expected_trades = [fewer, fewer]
            assert pages == [dict(data=[], next_cursor="cGFnZT0="),
                             dict(data=expected_trades, next_cursor="LTE=")]
            assert (receipts or fault in ("no-pin", "wrong-wallet")) and not unavailable
            if crosscheck or log_reads:
                check_chain_reads(log_reads, receipt, fault)
        if unavailable_fixture or fault in ("wrong-fee", "wrong-qty", "second-read", "no-receipt",
                                             "hide-both-changed", "no-pin", "wrong-wallet"):
            assert detail["wallet_fill_history"] == {"status": "UNVERIFIED"}
            issues = [UNKNOWN_FILLS]
        else:
            check_fill_history(detail, post, trade["transaction_hash"], owned=owned,
                               require_logs=crosscheck, fault=fault, block_hash=receipt["blockHash"])
            issues = [] if owned else [EXTERNAL_FILL]
            if fault:
                issues.append("LIABILITY_COLLECTION: WALLET_FILL_INDEX_DISAGREEMENT")
        assert liability["issues"] == issues
        gaps = [] if owned else sorted(["pUSD external 17.92, accounted 20", f"{f.instrument} external 4, accounted 0"])
        assert detail["witness_differences"] == issues + gaps
        expected = "DURABLE_REPLAY_AND_VENUE_RECONCILIATION_COMPLETE" if complete else "VENUE_RECONCILIATION_INCOMPLETE"
        for view in (first, later):
            assert view["restore_reason"] == detail["reason"] == expected
            assert view["economic_restore_complete"] is complete
            assert view["open_orders"] == 0 and view["fills"] == int(owned)
            assert view["holds"]["local"] == view["holds"]["reserved"] == []
            assert view["financial_reconciliation"]["account_differences"] == gaps
        assert later["live_durable_prefix"] == len(after)
        assert len(added) == int(label not in reuse)
        for event in added:
            assert event["type"] == "RECOVERY_OBSERVED"
            payload = event["payload"]
            assert payload["disposition"] == "ACCOUNT_DIFFERENCES" and payload["differences"] == gaps
            assert payload["witness"] == page
        assert sum(e["type"] == "FILL_APPLIED" for e in events(after)) == int(owned)
        print("PASS", label, expected, "no venue writes or new fees", flush=True)


def run_closed(args):
    with tempfile.TemporaryDirectory(prefix="cl-closed-") as root:
        root = Path(root)
        with database(root, args.pg_bin.resolve()) as db:
            f = Fixture(root, args.bin_dir, args.pg_bin,
                        dict(missing_from_open_list=True, duplicate_fill_rows=True,
                             controlled_history_faults=args.log_crosscheck), "closed")
            try:
                f.outcome_zero = 1 << 248
                f.build()
                closed_history(f, db, args.evidence, crosscheck=args.log_crosscheck, custody=args.receipt_custody)
            finally:
                f.close()


def main(args):
    args.evidence.mkdir()
    args.bin_dir = args.bin_dir.resolve()
    retain(args.evidence, "binaries", {p.name: sha256_file(p) for p in args.bin_dir.glob("*.exe")})
    if args.closed_history:
        return run_closed(args)
    if args.wallet_inventory:
        with tempfile.TemporaryDirectory(prefix="cl-open-") as root:
            root = Path(root)
            with database(root, args.pg_bin.resolve()) as db:
                f = Fixture(root, args.bin_dir, args.pg_bin, dict(external_order_fixture=True, fixture_wallet_gap=True), "unfilled")
                try:
                    f.outcome_zero = 1 << 248
                    f.build()
                    unfilled_control(f, db, args.evidence)
                finally:
                    f.close()
    tx = "0x" + uuid.uuid4().hex + uuid.uuid4().hex
    scenario = dict(block_ack=True, fill_gtc=True, partial_gtc=4, reverted_claim_tx=tx)
    with tempfile.TemporaryDirectory(prefix="cl-") as root:
        root = Path(root)
        with database(root, args.pg_bin.resolve()) as db:
            f = Fixture(root, args.bin_dir, args.pg_bin, scenario, "unpaid")
            try:
                f.outcome_zero = 1 << 248
                f.build()
                stream = "domain:" + f.svc["domain"]["risk_domain"]
                cuts(f, db, stream, tx, args.evidence, wallet_inventory=args.wallet_inventory)
            finally:
                f.close()


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Assertions required")
    parser = argparse.ArgumentParser()
    parser.add_argument("bin_dir", type=Path)
    parser.add_argument("pg_bin", type=Path)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--closed-history", action="store_true",
                       help="Verify closed GTC discovery from mapped claim trade pages and finalized receipts")
    modes.add_argument("--wallet-inventory", action="store_true",
                       help="Require native wallet inventory proof, including an unchanged-balance control")
    parser.add_argument("--evidence", type=Path, required=True)
    parser.add_argument("--log-crosscheck", action="store_true",
                        help="Also compare finalized wallet logs and trade hints, including silent omissions")
    parser.add_argument("--receipt-custody", action="store_true",
                        help="Require the controlled parent receipt profile and paired index omission controls")
    args = parser.parse_args()
    if args.receipt_custody and not args.log_crosscheck:
        parser.error("--receipt-custody requires --log-crosscheck")
    if args.log_crosscheck and not args.closed_history:
        parser.error("--log-crosscheck requires --closed-history")
    main(args)
