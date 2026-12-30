"""Hold the first PAPER sibling fill through a clean scoped STOP, then deliver once."""
import argparse
from pathlib import Path
import shutil

from check_managed_paper_pause import PEERS, artifact, deploy, observe_paused_owner
from check_prepared_paper_once import marker, peers, until
from check_shared_paper_inflight import stop_worker
from check_shared_paper_resume import scoped, verify_sibling
from check_shared_paper_settled import pending_row
from check_shared_pause_boundary import fixture, prepare
from check_strategy_paper import EXE, cli, read, save
from clean_paper_restore import strategy
from paper_fee_confirmation import purchases
from paper_inflight_journal import _digest, _purchase, _snapshot, _WRITES
from paper_pause_witness import _chain, prepare_witness


SIBLING = "second-paper"


def check_books(status, delivered):
    costs = purchases(True)

    def balance(free, reserved="0"):
        return dict(free=free, reserved=reserved, due="0")

    assert status["restore_epoch"] == 1 and status["gateway_sent"] == 1
    assert status["fills"] == int(delivered) and status["open_orders"] == int(not delivered)
    assert set(status["stopped_strategies"]) == {SIBLING}
    assert status["fixture_books"] == {
        SIBLING: dict(BTC=balance("1" if delivered else "0"),
                      USDT=balance(costs.sibling, "0" if delivered else costs.reserved)),
        "example-paper": dict(BTC=balance("0"), USDT=balance("300")),
    }, status["fixture_books"]
    book = status["responsibilities"]
    assert book["reserved"] == ([] if delivered else [dict(asset="USDT", amount=costs.reserved)])
    assert book["positions"] == ([dict(asset="BTC", quantity="1")] if delivered else [])
    assert not book["settlement_pending"]


def check_purchase(events, report, trade, settled_epoch):
    decisions = [e for e in events if e["type"].startswith("DECISION_")]
    assert all(e["strategy_instance"] == SIBLING and e["type"] == "DECISION_ACCEPTED" for e in decisions)
    purchase, = [e for e in decisions if e["payload"]["receipt"]["order_refs"]]
    payload = purchase["payload"]
    ref, = payload["receipt"]["order_refs"]
    proposal = payload["original_proposal"]
    key = _digest(proposal["decision_key"])
    assert key == payload["decision_key"] == payload["receipt"]["decision_key"]
    assert payload["receipt"]["disposition"]["disposition"] == "ACCEPTED"
    assert ref["strategy_instance"] == proposal["strategy_instance"] == SIBLING
    assert ref["auth_generation"] == purchase["auth_generation"] == proposal["auth_generation"]
    assert ref["domain"] == purchase["domain_id"] and ref["mode"] == "PAPER"
    assert ref["reserved_cash"] == purchases(True).reserved and ref["reserved_qty"] == "0"
    assert ref["logical_order_id"] == _digest(dict(schema="myrmeon-order/1", decision=key, action_index=0,
                                                  venue="binance-spot", instrument="BTCUSDT", side="BUY"))
    assert proposal["actions"] == [dict(kind="PLACE_IOC", product="SPOT", venue="binance-spot",
                                         instrument="BTCUSDT", side="BUY", qty="1", price="101")]
    group = [e for e in events if e["type"] in _WRITES]
    _purchase(purchase, [trade], group, settled_epoch, fee_confirmation=True)
    ack = group[3]["payload"]["report"]
    assert report["kind"] == "FILLED" and report["provenance"] == "sim-venue"
    assert report["native_trade_id"] == trade["native_trade_id"] == "binance-spott1"
    assert all(report[k] == ack[k] for k in ("client_order_id", "venue_order_id", "time", "account", "venue"))
    assert all(report[k] == trade[k] for k in ("instrument", "qty", "price", "gross_quote", "fee", "fee_asset"))
    assert report["time"]["ticks_ns"] == trade["at_ns"]
    if settled_epoch == 1:
        assert group[-2]["payload"]["report"] == report


def check_settlement(diagnostics, events, trade):
    """The third owner can prove a posting without having a paused Worker."""
    proof = diagnostics["paper_settlement_witness"]
    fill, = [e for e in events if e["type"] == "FILL_APPLIED"]
    terminal, = [e for e in events if e["type"] == "ORDER_TERMINAL"]
    anchor = events[fill["sequence"] - 2]
    assert events[-1]["payload"]["disposition"] == "ACCOUNT_DIFFERENCES"
    assert proof["schema"] == "myrmeon-paper-settlement/1"
    assert proof["pending_order"] == pending_row(events, fill["order_ref"], trade["client_order_id"])
    assert proof["pending_order"]["strategy"] == SIBLING
    assert proof["durable_prefix"] == anchor["sequence"] and proof["durable_digest"] == anchor["event_id"]
    assert proof["economic_revision"] == anchor["financial_revision"]
    assert proof["fill_event"] == fill["event_id"] and proof["terminal_event"] == terminal["event_id"]
    assert proof["prior_head"] == events[-1]["event_id"]
    assert proof["ledger_digest"] != proof["settled_ledger_digest"]
    assert all(len(bytes.fromhex(proof[k])) == 32 for k in ("ledger_digest", "settled_ledger_digest"))
    print("PASS settlement only, original t1 approval and ACK", anchor["sequence"],
          "fill", fill["sequence"], "terminal", terminal["sequence"], "prior head", events[-1]["sequence"], flush=True)


def check_restarts(lane, db, control, saved, report, trade, tape, initial, prior, loss):
    """No test owner participates in either replacement."""
    writers = {initial["writer_instance_id"]}
    stream, marks, events = prior
    cutoff = 0
    originals = saved["permissions"]
    for epoch in (2, 3):
        recovered = loss and epoch == 2
        config, statement = prepare_witness(lane, previous_cutoff=cutoff, stopped_sibling=True)
        cutoff = statement["cutoff_ns"]
        assert statement["balances"] == [dict(asset="BTC", free="1", locked="0"),
                                         dict(asset="USDT", free="398.899", locked="0")]
        assert statement["settlements"] == [] and not statement["positions"]
        path = lane / f"service-{epoch}.json"
        save(path, config)

        def stopped():
            status = control()
            assert status["stopped"] and status["gateway_stopped"] and status["economic_restore_complete"]
            assert status["restore_epoch"] == epoch and status["send_control"] == "AWAITING_SEND_GRANT"
            assert status["gateway_sent"] == status["gateway_attempted"] == status["gateway_in_flight"] == 0
            assert status["auth_generation"] == status["gateway_auth_generation"] == initial["auth_generation"]
            assert status["fills"] == 1 and status["open_orders"] == 0
            book = status["responsibilities"]
            assert not book["reserved"] and not book["settlement_pending"]
            assert book["positions"] == [dict(asset="BTC", quantity="1")]
            verify_sibling(control, saved)
            row = strategy(scoped(control, SIBLING))
            assert row["clean_completion"] and not row.get("pause") and not row.get("resume_attempt")
            assert not row.get("resume_verified") and row["worker_session"] is None
            assert not list(lane.rglob("resume-*")) and len(list(lane.rglob("worker.json"))) == 1
            return status

        with peers(lane, PEERS, service_config=path):
            status = stopped()
            assert status["writer_instance_id"] and status["writer_instance_id"] not in writers
            writers.add(status["writer_instance_id"])
            observe_paused_owner(lane, statement, status)
            diagnostics = read(lane / "service-status.recovery.json")
            assert diagnostics["terminal_witnesses"] == 1 and diagnostics["paper_terminal_coverage"] is (not recovered)
            if epoch == 2:
                assert "paper_settlement_witness" not in diagnostics
            else:
                check_settlement(diagnostics, events, trade)
            until(lambda: control()["last_cut_sequence"] > status["last_cut_sequence"], "fresh stopped sibling input")
            assert stopped()["writer_instance_id"] == status["writer_instance_id"]
            prefix = len(events) + (4 if recovered else 1)
            until(lambda: control()["live_durable_prefix"] >= prefix, "durable recovery suffix")
            history = cli["native"]("myrmeon-control", "history", lane.resolve(),
                                    saved["sibling"]["install_id"], "assets", "0", "10")
            assert history["source"] == "journal" and history["mode"] == "PAPER"
            assert history["status"] == "HISTORICAL" and history["strategy_id"] == SIBLING
            assert history["durable_prefix"] == prefix and history["data"]["balances"] == [
                dict(asset="BTC", free="1", reserved="0"), dict(asset="USDT", free="98.899", reserved="0")]
        current, heads, rows = _snapshot(db, epoch)
        assert current == stream and heads == marks + [[epoch, prefix]] and rows[:len(events)] == events
        extra = rows[len(events):]
        if recovered:
            fill, terminal, observation, account = extra
            assert [e["type"] for e in extra[:3]] == ["FILL_APPLIED", "ORDER_TERMINAL", "RECOVERY_OBSERVED"]
            assert observation["order_ref"] == terminal["order_ref"] == fill["order_ref"]
            assert observation["fill_ref"] == fill["fill_ref"]
            data = observation["payload"]
            assert data["source"] == "venue-account-trade-tape" and data["occurrence_ns"] == trade["at_ns"]
            assert all(data[k] == trade[k] for k in ("native_trade_id", "price", "qty"))
        else:
            account, = extra
        assert account["type"] == "RECOVERY_OBSERVED" and not account["order_ref"] and not account["fill_ref"]
        assert account["payload"] == dict(disposition="ACCOUNT_DIFFERENCES", differences=[], witness=statement)
        check_purchase(rows, report, trade, 2 if loss else 1)
        assert (lane / "venue-tape.jsonl").read_bytes() == tape
        assert all((lane / name).read_bytes() == raw for name, raw in originals.items())
        assert all(p.read_bytes() == data for p, data in saved["sibling_files"].items())
        marks, events = heads, rows
        print("PASS stopped sibling ordinary restart", epoch, marks, [e["type"] for e in extra],
              "one t1, 1 BTC and 98.899 USDT, frozen STOP, zero sends", flush=True)


def check(root, db, owner, loss):
    lane, control, source = prepare(root, True, callback_fixture=True, fee_confirmation=True)
    assert read(lane / "service.json")["fee_bps"] == read(lane / "venue.json")["fee_bps"] == 10
    (lane / "fixture-cut").write_text("shared-inflight", encoding="ascii")
    (lane / "fixture-sibling-pending").write_text("solo", encoding="ascii")
    for name in ("fixture-partial", "fixture-fee-confirmation"):
        (lane / name).touch(exist_ok=False)
    source["program"]["rules"] = [
        cli["rule"]("open", cli["compare"](dict(kind="BEST_BID"), "EQ", "100"), "1")
    ]
    tape = lane / "venue-tape.jsonl"
    with peers(lane, PEERS, owner) as running:
        initial = control()
        assert initial["restore_epoch"] == 1 and initial["gateway_sent"] == 0
        with artifact(root, dict(source, strategy_id=SIBLING)) as composed:
            other = deploy(root, lane, scoped(control, SIBLING), composed, initial["auth_generation"])
        held = marker(lane, "sibling-held")
        assert marker(lane, "sibling-waiting") == held
        original = tape.read_bytes()
        assert original.endswith(b"\n")
        (trade, digest), = _chain(original)
        def durable_ack():
            if not control()["live_durable_prefix"]:
                return None
            _, _, current = _snapshot(db, 1)
            return current if any(e["type"] == "ORDER_ACKNOWLEDGED" for e in current) else None

        accepted = until(durable_ack, "durable sibling ACK before scoped STOP")
        check_purchase(accepted, held, trade, None)
        assert control()["fills"] == 0 and not (lane / "fixture-release-sibling").exists()
        print("PASS durable ACK before scoped STOP", len(accepted), flush=True)
        files = stop_worker(lane, control, other, fee_confirmation=True, pending_sibling=True)
        stopped = strategy(scoped(control, SIBLING))
        permissions = {name: (lane / name).read_bytes()
                       for name in ("approvals.json", "service-status.paper-registry.json")}
        saved = dict(sibling=stopped, sibling_files=files, permissions=permissions)
        verify_sibling(control, saved)
        assert stopped["install_id"] == other["install_id"] and not stopped.get("resume_attempt")
        assert len(list(lane.rglob("worker.json"))) == 1
        before = control()
        check_books(before, False)
        stream, first_heads, anchor = _snapshot(db, 1)
        assert before["live_durable_prefix"] == len(anchor)
        assert anchor[:len(accepted)] == accepted
        assert all(e["type"] == "DECISION_ACCEPTED" and not e["payload"]["receipt"]["order_refs"]
                   for e in anchor[len(accepted):])
        check_purchase(anchor, held, trade, None)
        print("PASS scoped STOP with one held native fill", len(anchor), stopped["final_stop_proof_digest"],
              before["fixture_books"], digest, flush=True)
        if loss:
            service = running["service"]
            assert service.poll() is None and not (lane / "fixture-release-sibling").exists()
            service.terminate()
            assert service.wait(timeout=10) != 0
            print("PASS lost owner before initial delivery", service.pid, first_heads, flush=True)
        else:
            (lane / "fixture-release-sibling").touch(exist_ok=False)
            until(lambda: control()["live_durable_prefix"] >= len(anchor) + 2, "durable sibling fill and terminal")
            after = control()
            check_books(after, True)
            assert after["live_durable_prefix"] == len(anchor) + 2
            verify_sibling(control, saved)
        assert not list(lane.rglob("resume-*")) and len(list(lane.rglob("worker.json"))) == 1
        assert tape.read_bytes() == original
    current, marks, events = _snapshot(db, 1)
    assert tape.read_bytes() == original and all(path.read_bytes() == value for path, value in files.items())
    assert all((lane / name).read_bytes() == raw for name, raw in permissions.items())
    if loss:
        assert (current, marks, events) == (stream, first_heads, anchor)
    else:
        assert current == stream and events[:-2] == anchor
        assert [e["type"] for e in events[-2:]] == ["FILL_APPLIED", "ORDER_TERMINAL"]
        check_purchase(events, held, trade, 1)
        print("PASS original sibling report posted once after STOP", marks, events[-2]["fill_ref"],
              after["fixture_books"], "one send, unchanged tape and sealed files", flush=True)
    check_restarts(lane, db, control, saved, held, trade, original, initial, (current, marks, events), loss)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--pg-bin", type=Path, required=True)
    parser.add_argument("--test-owner", type=Path, required=True)
    parser.add_argument("--loss", action="store_true", help="Lose the owner before the held report is delivered")
    args = parser.parse_args()
    if not __debug__:
        parser.error("This test requires Python assertions")
    with fixture(args) as (root, db):
        owner = root / ("fixture-service" + EXE)
        shutil.copyfile(args.test_owner, owner)
        worker = args.bin_dir.resolve() / ("myrmeon-strategy-worker" + EXE)
        shutil.copyfile(worker, root / worker.name)
        check(root, db, owner, args.loss)
