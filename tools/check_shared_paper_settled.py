"""Pause a shared PAPER Worker before fill delivery, settle, then authorize one sale."""
import argparse
import json
import time
from contextlib import ExitStack
from hashlib import sha256
from pathlib import Path
import shutil
import subprocess

from check_managed_paper_pause import (
    PEERS, PROTOCOL, artifact, deploy, observe_paused_owner, request_pause, verify_paused,
)
from check_prepared_paper_once import marker, peers, until
from check_shared_paper_inflight import stop_worker
from check_shared_paper_resume import audit_use, scoped, verify_sibling
from check_shared_pause_boundary import fixture, prepare
from check_strategy_paper import EXE, cli, read, save
from clean_paper_restore import strategy
from paper_inflight_journal import _snapshot, inspect_prefix
from paper_fee_confirmation import purchases, verify_confirmation
from paper_pause_witness import _canonical, _chain, prepare_witness
from paper_resume_probe import add_resume_approvals, first_decision, market_images, resume, resume_requests, unchanged
from paper_resume_trade import TradeFeed


CALLBACK_CUTS = {"before-callback": 0, "first-fill": 1, "first-terminal": 2, "second-fill": 3, "before-save": 4}
PARTIAL_CUTS = {"before-callback": 0, "first-partial": 1, "first-fill": 2, "first-terminal": 3,
                "second-fill": 4, "before-save": 5}


def check_books(status, *, held, batch=False, partial=False, fee_confirmation=False, interleaved=False,
                first_fee=False):
    costs = purchases(fee_confirmation)
    assert not first_fee or (not held and partial and fee_confirmation and batch)
    target_hold = costs.reserved if held else ("0.0202" if first_fee else "0")

    def balance(free, reserved="0"):
        return dict(free=free, reserved=reserved, due="0")

    pending = held and interleaved
    assert not interleaved or (fee_confirmation and partial and batch)
    assert status["fixture_books"] == {
        "second-paper": dict(BTC=balance("0" if pending else "1"),
                             USDT=balance(costs.sibling, costs.reserved if pending else "0")),
        "example-paper": dict(BTC=balance("0" if held else "1"), USDT=balance(costs.target, target_hold)),
    }, status["fixture_books"]
    buys = 3 if batch else 2
    assert status["fills"] == (1 - int(pending) if held else buys + int(partial))
    assert status["open_orders"] == (buys - 1 + int(pending) if held else 0)
    assert status["gateway_sent"] == (buys if status["restore_epoch"] == 1 else 0)
    book = status["responsibilities"]
    reserve = "202.202" if pending else target_hold
    assert book["reserved"] == ([dict(asset="USDT", amount=reserve)] if held or first_fee else [])
    assert book["positions"] == ([] if pending else [dict(asset="BTC", quantity="1" if held else "2")])
    assert book["settlement_pending"] is first_fee


def freeze_reader(reader, state, barrier, *, fill_policy=None):
    def observed():
        try:
            checkpoint = read(state)
        except (FileNotFoundError, PermissionError):
            return None
        account = checkpoint["account"]
        costs = purchases(bool(fill_policy and fill_policy.get("fee_confirmation")))
        expected = dict(cash_free=costs.target, base_free="0", position="0", projected_position="1")
        pending = checkpoint["resume"]["pending_decisions"]
        if (checkpoint["accepted_cursor"] > barrier and len(pending) <= (1 if fill_policy else 0)
                and all(account[k] == v for k, v in expected.items())):
            return checkpoint

    frozen = until(observed, "Worker decision with purchase funds reserved and no delivered BTC")
    assert reader.poll() is None
    reader.terminate()
    reader.wait(timeout=8)
    # A coalesced callback checkpoint may precede one receipt. Retain the
    # exact observed key for independent Journal proof before requesting PAUSE.
    return frozen if fill_policy else until(observed, "quiet Worker checkpoint before PAUSE")


def reject_old_pause(target, row, initial):
    command = "pause-inflight-v2"
    generation = initial["auth_generation"]
    identity = {k: row[k] for k in ("strategy_id", "install_id", "manifest_digest",
                                    "program_digest", "validation_digest")}
    req = dict(identity, schema="myrmeon-paper-pause/2", control_protocol=PROTOCOL,
               lifecycle_command_id=command, expected_auth_generation=generation, service_epoch=1)
    denied = target("pause-strategy", req, "--strategy", row["strategy_id"], "--command-id", command,
                    "--expected-generation", str(generation))
    assert denied["status"] == "REJECTED" and denied["reason"] == "SHARED_PAPER_OPEN_OBLIGATION", denied
    current = strategy(target)
    assert current["active"] and current["worker_session"] == row["worker_session"] and not current.get("pause")


def check_pending(anchor, pause, batch):
    events = anchor["events"]
    if batch:
        expected = [pending_row(events, order, target)
                    for order, target in zip(anchor["orders"], anchor["targets"], strict=True)]
        assert len(expected) == 2
        expected = dict(schema="myrmeon-paper-pending-batch/1", orders=expected)
        if "sibling_order" in anchor:
            expected["sibling_order"] = pending_row(events, anchor["sibling_order"], anchor["sibling_target"])
            assert expected["sibling_order"]["strategy"] == "second-paper"
    else:
        expected = pending_row(events, anchor["order"], anchor["target"])
    assert pause["pending_order"] == expected, (pause["pending_order"], expected)
    assert pause["economic_revision"] == events[-1]["financial_revision"]
    assert len(bytes.fromhex(pause["ledger_digest"])) == 32


def pending_row(events, order, target):
    approved, = [ref for e in events if e["type"] == "DECISION_ACCEPTED"
                 for ref in e["payload"]["receipt"]["order_refs"] if ref["logical_order_id"] == order]
    installed, started, sent, ack = [e for e in events if e["order_ref"] == order and e["type"] in
                                     ("ORDER_INSTALLED", "TRANSPORT_INSTALLED", "ORDER_ACKNOWLEDGED")]
    report = ack["payload"]["report"]
    assert report["kind"] == "ACCEPTED" and ack["payload"]["state"] == "ACKED"
    assert report["client_order_id"] == approved["client_order_id"] == target
    assert report["venue_order_id"] == ack["payload"]["venue_order_id"]
    assert started["attempt_ref"] == sent["attempt_ref"] == ack["attempt_ref"]
    # Reconstruct the unfilled Spot IOC state from the installation and transport facts.
    state = dict(installed["payload"])
    del state["decision_key"]
    state.update(schema="myrmeon-order-state/1", id=state.pop("order_id"), state="ACKED",
                 filled_qty="0", fees="0", released="0", attempt_id=sent["attempt_ref"],
                 venue_order_id=report["venue_order_id"], fills=[], writer_started=True,
                 handed_off=True, terminal_cumulative_qty=None)
    return dict(order_ref=order, client_order_id=report["client_order_id"],
                    venue_order_id=report["venue_order_id"], strategy=ack["strategy_instance"],
                    approved_digest=cli["_desk_digest"](approved), order_digest=cli["_desk_digest"](state))


def pause_held(lane, db, control, running, initial, row, sibling_files, loss, batch, *, fill_policy=None, advance=None):
    target = scoped(control, row["strategy_id"])
    held = marker(lane, "fill-held")
    tape = (lane / "venue-tape.jsonl").read_bytes()
    _, purchase, *others = [trade for trade, _ in _chain(tape)]
    partial = bool(fill_policy and fill_policy.get("partial"))
    fee_confirmation = bool(fill_policy and fill_policy.get("fee_confirmation"))
    interleaved = bool(fill_policy and fill_policy.get("interleaved"))
    assert len(others) == int(batch) + int(partial)
    if batch:
        pair = read(lane / "fill-pair.json")
        if partial:
            assert [row["kind"] for row in pair] == ["PARTIALLY_FILLED", "FILLED", "FILLED"]
            assert [row["qty"] for row in pair] == ["0.2", "0.2", "0.6"]
            assert len({row["native_trade_id"] for row in pair}) == 3
            for field in ("client_order_id", "venue_order_id"):
                assert pair[0][field] == pair[1][field] != pair[2][field]
            print("PASS held native reports", [(r["native_trade_id"], r["qty"], r["kind"]) for r in pair], flush=True)
        for report, trade in zip(pair, [purchase, *others], strict=True):
            for field in ("client_order_id", "venue_order_id", "native_trade_id", "qty", "price"):
                assert report[field] == trade[field], (field, report, trade)
    assert all(held[k] == purchase[k] for k in held), (held, purchase)
    config, = lane.rglob(row["validation_digest"] + "/worker.json")
    state = config.with_name("private-state.json")
    if advance:
        assert interleaved and fill_policy["builtin_snapshot"]

        def acknowledged():
            _, _, rows = _snapshot(db, 1)
            return rows if sum(e["type"] == "ORDER_ACKNOWLEDGED" for e in rows) == 3 else None

        barrier = until(acknowledged, "all three ACKs before final initial market input")[-1]["sequence"]
        advance("52")
    else:
        barrier = control()["responsibilities"]["economic_sequence"]
    checkpoint = freeze_reader(running["reader"], state, barrier, fill_policy=fill_policy)
    if fill_policy:
        frozen = checkpoint["resume"]
        assert frozen["owner_session"] == row["worker_session"] and frozen["service_epoch"] == 1
        assert frozen["accepted_cursor"] == checkpoint["accepted_cursor"]
        assert checkpoint["manifest_digest"] == row["manifest_digest"] and frozen["program_digest"] == row["program_digest"]
        if frozen["pending_decisions"]:
            (key, digest), = frozen["pending_decisions"].items()

            def accepted_pending():
                stream, _, rows = _snapshot(db, 1)
                assert stream == row["order_timeline"]["stream_id"]
                matches = [e for e in rows if e["type"].startswith("DECISION_") and e["payload"]["decision_key"] == key]
                if not matches:
                    return None
                event, = matches
                payload = event["payload"]
                proposal, receipt = payload["original_proposal"], payload["receipt"]
                assert event["type"] == "DECISION_ACCEPTED" and event["stream_epoch"] == 1
                assert event["strategy_instance"] == proposal["strategy_instance"] == row["strategy_id"]
                assert event["auth_generation"] == proposal["auth_generation"] == row["generation"]
                assert key == receipt["decision_key"] == cli["_desk_digest"](proposal["decision_key"])
                assert digest == payload["payload_digest"] == proposal["payload_digest"]
                assert proposal["actions"] == [dict(kind="NO_ORDER")] and not payload.get("cancellations")
                assert receipt["disposition"]["disposition"] == "ACCEPTED" and not receipt["order_refs"]
                assert receipt["accepted_cursor"] == event["sequence"] > frozen["accepted_cursor"]
                return event

            accepted = until(accepted_pending, "durable NO_ORDER for the exact pending callback proposal")
            print("PASS frozen callback proposal matched durable NO_ORDER", key, accepted["sequence"], flush=True)
    check_books(control(), held=True, batch=batch, partial=partial, fee_confirmation=fee_confirmation,
                interleaved=interleaved)
    before = inspect_prefix(db, tape, settled_epoch=None, through_epoch=1, batch=batch, partial=partial,
                            fee_confirmation=fee_confirmation, interleaved=interleaved)
    assert (before["targets"][0] if batch else before["target"]) == held["client_order_id"]
    reject_old_pause(target, row, initial)
    if batch:
        gen = initial["auth_generation"]
        identity = {k: row[k] for k in ("strategy_id", "install_id", "manifest_digest", "program_digest", "validation_digest")}
        req = dict(identity, schema="myrmeon-paper-pause/3", control_protocol=PROTOCOL,
                   lifecycle_command_id="reject-single", expected_auth_generation=gen, service_epoch=1)
        result = target("pause-strategy", req, "--strategy", row["strategy_id"], "--command-id", "reject-single",
                        "--expected-generation", str(gen))
        assert result["reason"] == "SHARED_PAPER_PENDING_ORDER_UNPROVEN" and result["status"] == "REJECTED", result
    pause = request_pause(target, row, initial, lane, shared=True, inflight=True, batch=batch)
    assert pause["schema"] == ("myrmeon-paper-pause/4" if batch else "myrmeon-paper-pause/3")
    sibling = strategy(scoped(control, "second-paper"))
    binding = pause["shared_lane"]
    assert set(binding) == {"example-paper", "second-paper"}
    assert binding["example-paper"]["quote"] == "300" and binding["second-paper"]["quote"] == "200"
    assert binding["second-paper"]["stop_command_id"] == sibling["scoped_stop_command_id"]
    paused = strategy(target)
    assert paused["stage"] == "PAUSED" and paused["pause"] == pause and paused["clean_completion"]
    assert paused["stopped"] and not paused["active"] and not paused["worker_ready"] and paused["worker_pid"] is None
    path = config.with_name("final-stop-proof.json")
    proof = read(path)
    assert proof.pop("seal") == cli["_desk_digest"](proof) == pause["proof_digest"] == paused["final_stop_proof_digest"]
    assert cli["_desk_digest"]({k: v for k, v in pause.items() if k != "seal"}) == pause["seal"]
    assert sha256(state.read_bytes()).hexdigest() == proof["checkpoint_file_digest"]
    sealed = read(state)
    if not fill_policy:
        assert sealed["account"] == checkpoint["account"]
    assert not sealed["resume"]["pending_decisions"]
    anchor = inspect_prefix(db, tape, settled_epoch=None, through_epoch=1, batch=batch, partial=partial,
                            fee_confirmation=fee_confirmation, interleaved=interleaved)
    assert anchor["events"][:len(before["events"])] == before["events"]
    assert anchor["stream"] == pause["book"]["stream_id"]
    assert anchor["events"][-1]["sequence"] == pause["durable_prefix"]
    assert anchor["events"][-1]["event_id"] == pause["durable_digest"]
    check_pending(anchor, pause, batch)
    latest = [e["payload"]["receipt"] for e in anchor["events"]
              if e["type"] == "DECISION_ACCEPTED" and e["strategy_instance"] == row["strategy_id"]][-1]
    assert latest["accepted_cursor"] == pause["accepted_cursor"] == sealed["accepted_cursor"]
    if fill_policy:
        final = sealed["resume"]
        assert final["clean_close"] and final["owner_session"] == frozen["owner_session"]
        assert final["input_cursor"] == pause["input_cursor"] >= frozen["input_cursor"]
        assert final["accepted_cursor"] == latest["accepted_cursor"] >= frozen["accepted_cursor"]
        assert final["last_decision_key"] == latest["decision_key"]
        if frozen["pending_decisions"]:
            assert anchor["events"][accepted["sequence"] - 1] == accepted
            assert accepted["sequence"] <= latest["accepted_cursor"]
        last = anchor["events"][latest["accepted_cursor"] - 1]
        assert last["type"] == "DECISION_ACCEPTED" and last["payload"]["receipt"] == latest
        proposal = last["payload"]["original_proposal"]
        assert proposal["actions"] == [dict(kind="NO_ORDER")] and not latest["order_refs"]
        revision = proposal["predecessor_revision"]
        assert revision == proposal["decision_key"]["predecessor_revision"] >= checkpoint["account"]["economic_revision"]
        assert sealed["account"] == dict(checkpoint["account"], economic_revision=revision)
        cut, = sealed["source_cuts"]
        assert cut["cut"]["cut_ref"] == proposal["cut_ref"]
        mode = "built-in" if advance else "callback"
        print(f"PASS clean {mode} PAUSE, no pending proposals, final market revision", revision,
              "accepted", latest["accepted_cursor"], flush=True)

    # The immutable pause prefix ends before settlement, even for same-epoch delivery.
    def journal_check(connection, record):
        assert record == pause
        stream, _, events = _snapshot(connection, saved["epoch"])
        assert stream == anchor["stream"] and events[:pause["durable_prefix"]] == anchor["events"]
        return latest

    sibling_state, = [p for p in sibling_files if p.name == "private-state.json"]
    saved = dict(pause=pause, path=path, proof_bytes=path.read_bytes(), state_bytes=state.read_bytes(),
                 tape=tape, owner_session=row["worker_session"], writer=initial["writer_instance_id"],
                 buys=3 if batch else 2, buy_fills=2 + int(batch) + int(partial), partial=partial,
                 fee_confirmation=fee_confirmation, interleaved=interleaved,
                 first_fee=bool(fill_policy and fill_policy.get("first_fee")),
                 sibling=sibling, sibling_state=sibling_state, sibling_files=sibling_files,
                 inflight=True, settled_epoch=2 if loss else 1, epoch=1, journal_check=journal_check,
                 audit_use=lambda args, reply: audit_use(lane, args, reply))
    verify_sibling(control, saved)
    check_books(control(), held=True, batch=batch, partial=partial, fee_confirmation=fee_confirmation,
                interleaved=interleaved)
    assert (lane / "venue-tape.jsonl").read_bytes() == tape
    print("PASS older pause refused, PAUSED before delivery", pause["schema"], anchor["marks"], held, checkpoint["account"], flush=True)
    return saved, anchor


def split_delivery(lane, db, control, anchor, saved):
    costs = purchases(saved["fee_confirmation"], first_fee=saved.get("first_fee", False))
    (lane / "fixture-release-one").touch()
    if saved["interleaved"]:
        from paper_interleaved import release_between
        after_sibling = release_between(lane, db, control, anchor, saved)
    elif saved["partial"]:
        try:
            reports = read(lane / "fill-pair.json")
            assert marker(lane, "partial-held") == reports[1]
            seq = saved["pause"]["durable_prefix"] + 1
            until(lambda: control()["live_durable_prefix"] >= seq, "first 0.2 BTC trade committed")
            status = control()
            assert status["live_durable_prefix"] == seq and status["gateway_sent"] == 3
            assert status["fills"] == 2 and status["open_orders"] == 2
            book = status["responsibilities"]
            assert book["reserved"] == [dict(asset="USDT", amount=costs.after_first)]
            assert book["positions"] == [dict(asset="BTC", quantity="1.2")]
            assert not book["settlement_pending"]
            for name, btc, cash, hold in (("example-paper", "0.2", costs.target, costs.after_first),
                                          ("second-paper", "1", costs.sibling, "0")):
                balances = status["fixture_books"][name]
                assert balances["BTC"] == dict(free=btc, reserved="0", due="0")
                assert balances["USDT"] == dict(free=cash, reserved=hold, due="0")
            stream, heads, rows = _snapshot(db, 1)
            assert stream == anchor["stream"] and heads == [[1, seq]] and rows[:-1] == anchor["events"]
            fill = rows[-1]
            assert fill["type"] == "FILL_APPLIED" and fill["order_ref"] == anchor["orders"][0]
            assert fill["payload"]["report"] == reports[0]
            assert fill["payload"]["settlement"]["cost_basis"] == "20.2"
            if saved["fill_policy"].get("repeat_reports"):
                sibling, = [e["payload"]["report"] for e in anchor["events"]
                            if e["type"] == "FILL_APPLIED" and e["strategy_instance"] == "second-paper"]
                received = marker(lane, "reports-received")
                ledger = received[0]["ledger"]
                assert len(bytes.fromhex(ledger)) == 32 and ledger != saved["pause"]["ledger_digest"]
                assert received == [dict(report=cli["_desk_digest"](r), sequence=seq,
                                         event_id=fill["event_id"], revision=fill["financial_revision"], ledger=ledger)
                                    for r in (reports[0], reports[0], sibling)]
                assert _snapshot(db, 1) == (stream, heads, rows)
                assert control()["fixture_books"] == status["fixture_books"]
                print("PASS applied first partial, exact retry and sibling redelivery at one head",
                      [r["native_trade_id"] for r in (reports[0], reports[0], sibling)], seq, ledger, flush=True)
            assert not (lane / "overlap-selected.json").exists()
            assert (lane / "venue-tape.jsonl").read_bytes() == saved["tape"]
            verify_sibling(control, saved)
            print("PASS first 0.2 booked before second report", seq, "two open orders", status["fixture_books"], flush=True)
        finally:
            (lane / "fixture-release-rest").touch(exist_ok=False)
    held = marker(lane, "second-fill-held")
    assert held["client_order_id"] == anchor["targets"][1] and held["qty"] == "0.6"
    span = 2 + int(saved["partial"])
    end = saved["pause"]["durable_prefix"] + span + 2 * int(saved["interleaved"])
    until(lambda: control()["live_durable_prefix"] >= end, "first IOC fill and terminal committed")
    status = control()
    assert status["fills"] == span and status["open_orders"] == 1 and status["gateway_sent"] == 3
    assert status["responsibilities"]["reserved"] == [dict(asset="USDT", amount=costs.after_terminal)]
    assert status["responsibilities"]["settlement_pending"] is saved.get("first_fee", False)
    assert status["responsibilities"]["positions"] == [dict(asset="BTC", quantity="1.4")]
    books = status["fixture_books"]
    for name, btc, free, locked in (("second-paper", "1", costs.sibling, "0"),
                                    ("example-paper", "0.4", costs.target, costs.after_terminal)):
        assert books[name]["BTC"] == dict(free=btc, reserved="0", due="0")
        assert books[name]["USDT"] == dict(free=free, reserved=locked, due="0")
    verify_sibling(control, saved)
    if saved["interleaved"]:
        from paper_interleaved import first_terminal
        current = first_terminal(db, anchor, after_sibling, end)
    else:
        current = inspect_prefix(db, saved["tape"], settled_epoch=1, through_epoch=1, batch=True, split=True,
                                 partial=saved["partial"],
                                 fee_confirmation=saved["fee_confirmation"])
        assert len(current["events"]) == end and current["events"][:-span] == anchor["events"]
        assert [e["order_ref"] for e in current["events"][-span:]] == [anchor["orders"][0]] * span
    print("PASS first IOC committed, second held", current["marks"], books, flush=True)
    return current


def initial_owner(root, db, lane, control, source, owner, loss, batch, split, overlap=False, observe=False,
                  fill_policy=None):
    interleaved = bool(fill_policy and fill_policy.get("interleaved"))
    if interleaved:
        (lane / "fixture-sibling-pending").write_bytes(b"between")
        if fill_policy.get("first_fee"):
            (lane / "fixture-first-fee").touch(exist_ok=False)
    builtin = bool(fill_policy and fill_policy.get("builtin_snapshot"))
    if fill_policy:
        marker_name = "fixture-builtin-snapshot" if builtin else "fixture-fill-policy"
        (lane / marker_name).touch(exist_ok=False)
        if fill_policy.get("partial"):
            (lane / "fixture-partial").touch(exist_ok=False)
            if fill_policy.get("fee_confirmation"):
                (lane / "fixture-fee-confirmation").touch(exist_ok=False)
            if fill_policy.get("repeat_reports"):
                (lane / "fixture-repeat-reports").touch(exist_ok=False)
    if observe:
        (lane / "fixture-observe").touch(exist_ok=False)
    if overlap:
        (lane / "fixture-overlap").touch(exist_ok=False)
    (lane / "fixture-cut").write_text("shared-inflight", encoding="ascii")
    release = lane / "fixture-release"
    with ExitStack() as stack:
        if builtin:
            from paper_snapshot import initial_market, with_snapshot
            connect = initial_market(lane, stack)
        running = stack.enter_context(peers(lane, PEERS, owner))
        advance = connect(control) if builtin else None
        initial = control()
        assert initial["restore_epoch"] == 1

        def start(name, second):
            plan = dict(source, strategy_id=name)
            if builtin and name == source["strategy_id"]:
                plan = with_snapshot(plan)
                if fill_policy.get("first_zero"):
                    # Keep the same price and position guards. A second 100.5
                    # observation raises the built-in EMA above its first value.
                    gate = plan["program"]["rules"][-1]["when"]["items"][-1]
                    assert gate == cli["compare"](dict(kind="COMPONENT", instance_id="ema"), "EQ", "100.33333333")
                    gate["op"] = "GE"
            elif fill_policy and name == source["strategy_id"]:
                from paper_paused_fills import with_callback
                plan = with_callback(plan, fill_policy)
            with artifact(root, plan) as composed:
                if fill_policy and name == source["strategy_id"]:
                    manifest = composed["request"]["manifest"]
                    expected = ["BACKTEST", "PAPER"] + (["LIVE_CONTROLLED"] if builtin else [])
                    assert manifest["mode_compat"] == expected and not manifest.get("native_program_digest")
                    if builtin:
                        assert composed["request"]["program"]["rules"] == plan["program"]["rules"]
                        assert manifest["calculation_plan"]["instances"] == plan["component_plan"]["instances"]
                    assert composed["request"]["program"]["rules"][0] == plan["program"]["rules"][0]
                return deploy(root, lane, scoped(control, name), composed, initial["auth_generation"], sibling=second)

        other = start("second-paper", False)
        if builtin:
            advance("52")
            marker(lane, "sibling-held")
            until(lambda: control()["open_orders"] == 1 and control()["gateway_sent"] == 1, "sibling ACK")
            advance("53")
        if interleaved:
            from paper_interleaved import stop_before_posting
            files, stopped = stop_before_posting(lane, db, control, other)
        else:
            until(lambda: control()["fills"] == 1, "sibling purchase")
            files = stop_worker(lane, control, other, fee_confirmation=bool(fill_policy and fill_policy.get("fee_confirmation")))
        if batch:
            (lane / "fixture-pair").touch()
        (lane / "fixture-arm").touch()
        service = running["service"]
        try:
            row = start(source["strategy_id"], True)
            if builtin:
                advance("54")
            saved, anchor = pause_held(lane, db, control, running, initial, row, files, loss, batch,
                                       fill_policy=fill_policy, advance=advance)
            saved["split"] = split
            if interleaved:
                assert anchor["events"][:len(stopped)] == stopped
                assert anchor["sibling_order"] == saved["pause"]["pending_order"]["sibling_order"]["order_ref"]
                assert saved["sibling"]["final_stop_states"]["accepted_cursor"] < saved["pause"]["accepted_cursor"]
            if builtin:
                from paper_snapshot import initial_decisions, inspect_builtin
                initial_decisions(lane, anchor["events"])
                saved["builtin_snapshot"] = True
                print("PASS built-in before PAUSE", inspect_builtin(json.loads(saved["state_bytes"]), "held"), flush=True)
            elif fill_policy:
                from paper_paused_fills import check_initial
                saved["fill_policy"] = fill_policy
                check_initial(saved, anchor)
            if observe:
                from paper_paused_observer import registration
                saved["observer"] = registration(saved)
            assert service.poll() is None and not release.exists()
            if loss:
                if split:
                    split_delivery(lane, db, control, anchor, saved)
                service.terminate()
                code = service.wait(timeout=10)
                assert code != 0 and not release.exists()
                print("PASS lost paused Service with pending delivery", service.pid, code, flush=True)
            else:
                if overlap:
                    from paper_pause_overlap import ordered_delivery
                    saved["overlap_digest"] = ordered_delivery(lane, db, control, anchor, saved,
                                                               split_delivery, check_books)
                else:
                    release.touch()
                until(lambda: control()["fills"] == saved["buy_fills"], "delivery after PAUSED")
                status = verify_paused(lane, db, scoped(control, row["strategy_id"]), saved, 1)
                check_books(status, held=False, batch=batch, partial=saved["partial"],
                            fee_confirmation=saved["fee_confirmation"], first_fee=saved["first_fee"])
                verify_sibling(control, saved)
        finally:
            if service.poll() is None:
                release.touch(exist_ok=True)
    current = inspect_prefix(db, saved["tape"], settled_epoch=None if loss and not split else 1,
                             through_epoch=1, batch=batch, split=split, partial=saved["partial"],
                             fee_confirmation=saved["fee_confirmation"], interleaved=interleaved)
    assert current["events"][:len(anchor["events"])] == anchor["events"]
    if overlap:
        proof = read(lane / "overlap-closed.json")
        assert cli["_desk_digest"](proof) == saved["overlap_digest"]
        delivered = current["events"][saved["pause"]["durable_prefix"]:]
        assert _canonical(delivered) == _canonical(proof["events"])
        if interleaved:
            assert saved["observed_events"] == [r for r in delivered if r["strategy_instance"] == source["strategy_id"]]
        elif fill_policy:
            saved["observed_events"] = delivered
    assert (lane / "venue-tape.jsonl").read_bytes() == saved["tape"]
    (lane / "fixture-arm").unlink()
    print("PASS epoch 1", "held" if loss else "delivered", current["marks"], flush=True)
    return saved, current


def check_settlement(report, prior, saved):
    pause = saved["pause"]
    witness = report["paper_settlement_witness"]
    batch = saved["buys"] == 3
    version = 3 if saved["partial"] else (2 if batch else 1)
    if saved["fee_confirmation"]:
        assert saved["partial"] and batch
        version = 4
        assert report["fixture_fee_rejections"] == [
            "fee-owner", "fee-amount", "fee-missing-copy", "fee-repeat-conflict",
            "fee-row-header", "fee-other-trade", "fee-refresh-missing", "fee-refresh-changed",
            "fee-refresh-extra", "fee-refresh-other-trade"]
        print("PASS fee statement mutations refused", report["fixture_fee_rejections"], flush=True)
    else:
        assert "fixture_fee_rejections" not in report and "fee_event" not in witness
    if saved["partial"]:
        assert report["fixture_partial_rejections"] == [
            "trade-swap", "trade-repeat", "other-order", "other-owner", "wrong-principal", "short-terminal"]
        print("PASS replay refused changed in-memory copies", report["fixture_partial_rejections"], flush=True)
    else:
        assert "fixture_partial_rejections" not in report
    if saved["interleaved"]:
        assert version == 4
        version = 6 if saved.get("first_fee") else 5
        if version == 6:
            ledgers = [witness[k] for k in ("ledger_digest", "pending_ledger_digest", "settled_ledger_digest")]
            assert len(set(ledgers)) == 3 and all(len(bytes.fromhex(h)) == 32 for h in ledgers)
        assert report["fixture_sibling_rejections"] == [
            "sibling-owner", "sibling-order", "sibling-trade", "sibling-fee", "sibling-terminal", "sibling-displaced",
            "sibling-after-terminal"]
        print("PASS sibling replay mutations refused", report["fixture_sibling_rejections"], flush=True)
    else:
        assert "fixture_sibling_rejections" not in report and "sibling_execution" not in witness
    assert witness["schema"] == f"myrmeon-paper-settlement/{version}"
    for key in ("pending_order", "durable_prefix", "durable_digest", "ledger_digest", "economic_revision"):
        assert witness[key] == pause[key], key
    assert len(bytes.fromhex(witness["settled_ledger_digest"])) == 32
    assert witness["settled_ledger_digest"] != pause["ledger_digest"]
    # The epoch-2 account observation is the last verified head before this restart.
    tail = prior["events"][pause["durable_prefix"]:]
    executions = []
    pending = pause["pending_order"]
    if saved["interleaved"]:
        sibling, terminal = tail[1:3]
        assert sibling["type"] == "FILL_APPLIED" and terminal["type"] == "ORDER_TERMINAL"
        assert sibling["order_ref"] == terminal["order_ref"] == pending["sibling_order"]["order_ref"]
        assert witness["sibling_execution"] == dict(order_ref=sibling["order_ref"], fill_event=sibling["event_id"],
                                                     terminal_event=terminal["event_id"])
        del tail[1:3]
    orders = pending["orders"] if batch else [pending]
    for index, order in enumerate(orders):
        count = 2 if saved["partial"] and index == 0 else 1
        fills, terminal, tail = tail[:count], tail[count], tail[count + 1:]
        assert terminal["type"] == "ORDER_TERMINAL"
        epoch = 1 if saved["split"] and index == 0 else saved["settled_epoch"]
        for fill in fills:
            assert fill["type"] == "FILL_APPLIED"
            assert fill["order_ref"] == terminal["order_ref"] == order["order_ref"]
            assert fill["stream_epoch"] == terminal["stream_epoch"] == epoch
        linked = dict(order_ref=order["order_ref"], terminal_event=terminal["event_id"])
        if saved["partial"]:
            linked["fill_events"] = [row["event_id"] for row in fills]
        else:
            linked["fill_event"] = fill["event_id"]
        executions.append(linked)
        if epoch == 2:
            observation = tail.pop(0)
            assert observation["type"] == "RECOVERY_OBSERVED" and observation["fill_ref"] == fill["fill_ref"]
            assert observation["payload"]["source"] == "venue-account-trade-tape"
    if batch:
        assert witness["executions"] == executions
    else:
        assert witness["fill_event"] == fill["event_id"] and witness["terminal_event"] == terminal["event_id"]
    if saved["fee_confirmation"]:
        fee = tail.pop(0)
        assert fee["stream_epoch"] == 2 and fee["event_id"] == witness["fee_event"]
        assert fee["payload"]["disposition"] == (
            "PAPER_QUOTE_FEE_REPORTED_V1" if saved.get("first_fee") else "ACCOUNT_SETTLEMENT")
        assert fee["sequence"] == tail[0]["sequence"] - 1
    account, = tail
    assert account["type"] == "RECOVERY_OBSERVED" and account["order_ref"] is None
    assert account["stream_epoch"] == 2 and account["event_id"] == witness["prior_head"]
    assert prior["marks"][-1] == [2, account["sequence"]]
    assert report["verified_epoch_ends"][0] == dict(epoch=2, sequence=account["sequence"],
                                                    event_id=account["event_id"])
    print("PASS settlement linked to PG order, ACK, fill, terminal and prior head", prior["marks"], flush=True)
    return cli["_desk_digest"](witness)


def reject_invalid(lane, db, control, target, saved, status, feed):
    request, _ = resume_requests(lane, saved, status)
    changed = "RESUME_SETTLEMENT_WITNESS_CHANGED"
    cases = (
            ("missing-settlement", dict(omit_settlement=True), changed),
            ("wrong-settlement", dict(settlement_digest="0" * 64), changed),
            ("downgrade-settlement", dict(schema="myrmeon-paper-resume/2", omit_settlement=True),
             "RESUME_SEPARATE_GATEWAY_APPROVAL_REQUIRED"))
    version = "myrmeon-paper-resume/3"
    if saved["buys"] == 3:
        proof = read(lane / "service-status.recovery.json")["paper_settlement_witness"]
        if saved["fee_confirmation"]:
            wrong = dict(proof, fee_event=proof["prior_head"])
            cases += (("wrong-fee-event", dict(settlement_digest=cli["_desk_digest"](wrong)), changed),)
        if saved.get("first_fee"):
            wrong = dict(proof, pending_ledger_digest=proof["settled_ledger_digest"])
            cases += (("wrong-pending-ledger", dict(settlement_digest=cli["_desk_digest"](wrong)), changed),)
        a, b = proof["executions"]
        if saved["interleaved"]:
            sibling = dict(proof["sibling_execution"], fill_event=a["fill_events"][0])
            wrong = dict(proof, sibling_execution=sibling)
            cases += (("wrong-sibling-fill", dict(settlement_digest=cli["_desk_digest"](wrong)), changed),)
        if saved["partial"]:
            a["fill_events"][1], b["fill_events"][0] = b["fill_events"][0], a["fill_events"][1]
        else:
            a["fill_event"], b["fill_event"] = b["fill_event"], a["fill_event"]
        cases += (
            ("downgrade-to-single", dict(schema=version), "RESUME_SEPARATE_GATEWAY_APPROVAL_REQUIRED"),
            ("swapped-fills", dict(settlement_digest=cli["_desk_digest"](proof)), changed),
            ("missing-gateway", dict(gateway=False), "APPROVAL_UNKNOWN"),
            ("mismatched-gateway", dict(mismatch=True), "RESUME_GATEWAY_APPROVAL_MISMATCH"),
        )
        version = "myrmeon-paper-resume/4"
    for command, changes, reason in cases:
        if command == "wrong-sibling-fill":
            # Start the second half with a real paused quote so the final
            # gateway checks cannot be masked by the original quote expiring.
            feed.refresh_paused(control, until, saved["buy_fills"], qty="55")
        args = request(command, **changes)
        req = args[1]
        assert req["schema"] == changes.get("schema", version)
        if changes.get("omit_settlement"):
            assert "settlement_digest" not in req
        elif "settlement_digest" in changes:
            assert req["settlement_digest"] == changes["settlement_digest"]
        denied = target(*args)
        assert denied["status"] == "REJECTED" and denied["reason"] == reason, denied
        assert target(*args) == denied
        row = strategy(target)
        assert row["stage"] == "PAUSED" and row["pause"] == saved["pause"] and row["worker_pid"] is None
        assert not row.get("resume_attempt") and not (saved["path"].parent / "resume-3").exists()
        current = control()
        assert current["auth_generation"] == status["auth_generation"] and current["gateway_sent"] == 0
        assert current["gateway_stopped"] and current["send_control"] == "AWAITING_SEND_GRANT"
        used = read(lane / "service-status.paper-registry.json")["used"]
        for ref in (args[args.index("--approval") + 1], req["gateway_approval_ref"]):
            assert sha256(ref.encode()).hexdigest() not in used
        unchanged(lane, db, saved, 3)
        verify_sibling(control, saved)
        print("PASS", command, reason, flush=True)


def check_originals(saved):
    assert saved["path"].read_bytes() == saved["proof_bytes"]
    assert saved["path"].with_name("private-state.json").read_bytes() == saved["state_bytes"]
    assert all(p.read_bytes() == data for p, data in saved["sibling_files"].items())


def bad_statement(lane, config, statement):
    # A current, independently pinned statement that disagrees by one USDT.
    quote, = [b for b in statement["balances"] if b["asset"] == "USDT"]
    assert quote["free"] == "298"
    quote["free"] = "297"
    path = lane / "inconsistent-first-account.json"
    raw = _canonical(statement) + b"\n"
    with path.open("xb") as stream:
        stream.write(raw)
    config["recovery"].update(account_witness=str(path), account_witness_sha256=sha256(raw).hexdigest())


def reject_terminal_replay(lane, db, saved, prior):
    """Probe two private copies before the clean replacement sees the original tape."""
    program = read(lane / "supervisor.json")["components"]["venue"]["program"]
    config = read(lane / "venue.json")
    assert config["bind"].startswith("127.0.0.1:")
    tape = saved["tape"]
    _, (last, previous) = _chain(tape)
    history = (lane / "venue-tape.jsonl.market-journal").read_bytes()
    for delta in (0, 1):
        folder = lane / f"post-terminal-{delta}"
        folder.mkdir()
        duplicate = dict(last, at_ns=last["at_ns"] + delta)
        row = dict(sequence=3, prev=previous, payload=duplicate)
        raw = tape + _canonical(dict(row, digest=sha256(_canonical(row)).hexdigest())) + b"\n"
        assert [r for r, _ in _chain(raw)][2] == duplicate
        copy = folder / "venue-tape.jsonl"
        copy.write_bytes(raw)
        companion = folder / "venue-tape.jsonl.market-journal"
        companion.write_bytes(history)
        ready = folder / "ready.json"
        path = folder / "venue.json"
        save(path, dict(config, tape_path=str(copy), ready_file=str(ready)))
        result = subprocess.run([program, "--config", path], stdin=subprocess.DEVNULL,
                                capture_output=True, timeout=12,
                                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        assert result.returncode != 0 and not ready.exists(), result.returncode
        assert b"trade after closed simulated order" in result.stderr, result.stderr[-500:]
        assert copy.read_bytes() == raw and companion.read_bytes() == history
        assert (lane / "venue-tape.jsonl").read_bytes() == tape
        assert (lane / "venue-tape.jsonl.market-journal").read_bytes() == history
        check_originals(saved)
        assert inspect_prefix(db, tape, settled_epoch=None, through_epoch=1) == prior
        print("PASS SimVenue refused post-terminal trade before READY, time delta ns", delta, flush=True)


def disputed_replacement(lane, db, control, saved, prior, config, timeline):
    """Keep SimVenue healthy but present its inconsistent copy to Service recovery."""
    disputed = lane / "post-terminal-1" / "venue-tape.jsonl"
    reason = "trade after closed simulated order"
    if timeline:
        # Keep every trade and cross-tape anchor intact. Only the last
        # terminal refers to a different logical clock.
        folder = lane / "wrong-timeline"
        folder.mkdir()
        disputed = folder / "venue-tape.jsonl"
        disputed.write_bytes(saved["tape"])
        history = (lane / "venue-tape.jsonl.market-journal").read_bytes()
        records = [row for row, _ in _chain(history)]
        _, target = [row for row in records if row["kind"] == "TERMINAL"]
        assert target["report"]["client_order_id"] == prior["target"]
        target["report"]["time"]["timeline"] = "other-simulation"
        previous = "0" * 64
        companion = folder / "venue-tape.jsonl.market-journal"
        with companion.open("xb") as output:
            for i, payload in enumerate(records, 1):
                row = dict(sequence=i, prev=previous, payload=payload)
                previous = sha256(_canonical(row)).hexdigest()
                output.write(_canonical(dict(row, digest=previous)) + b"\n")
        assert [r for r, _ in _chain(companion.read_bytes())] == records
        reason = "terminal witness is outside the account scope"
    bad = disputed.read_bytes()
    config["recovery"]["venue_tape"] = str(disputed)
    path = lane / "service-disputed.json"
    save(path, config)
    registry = lane / "service-status.paper-registry.json"
    original = read(registry)
    with peers(lane, PEERS, service_config=path):
        status = control()
        report = read(lane / "service-status.recovery.json")
        assert status["restore_epoch"] == 2 and status["writer_instance_id"] != saved["writer"]
        assert not status["economic_restore_complete"] and status["gateway_stopped"]
        assert status["gateway_sent"] == 0 and report["status"] == "BLOCKED"
        assert any(reason in item for item in report["witness_differences"]), report["witness_differences"]
        assert "paper_settlement_witness" not in report
        assert first_decision(db, prior["stream"], 2) is None
        print("BLOCKED disputed tape", status["fills"], status["open_orders"],
              report["witness_differences"], flush=True)
    stream, marks, rows = _snapshot(db, 2)
    assert stream == prior["stream"] and rows[:len(prior["events"])] == prior["events"]
    suffix = rows[len(prior["events"]):]
    print("DISPUTED suffix", marks, [e["type"] for e in suffix], flush=True)
    assert len(suffix) == 1 and suffix[0]["type"] == "RECOVERY_OBSERVED"
    assert report["terminal_witnesses"] == 0
    account = suffix[0]["payload"]
    assert account["disposition"] == "ACCOUNT_DIFFERENCES" and account["differences"]
    assert status["fills"] == 1 and status["open_orders"] == 1
    assert disputed.read_bytes() == bad and (lane / "venue-tape.jsonl").read_bytes() == saved["tape"]
    assert read(registry)["used"] == original["used"]
    assert not (saved["path"].parent / "resume-2").exists()
    check_originals(saved)
    print("PASS Service retained pending order, no disputed posting, approval use or submission", flush=True)


def lose_rejection(lane, service, active, status, recovery=None):
    """Kill only the fixture Service, with its live Worker writer still holding the refusal."""
    import _winapi

    held = marker(lane, "receipt-held")
    assert active["active"] and active["worker_session"] == held["owner_session"]
    assert status["gateway_sent"] == 1 and status["fills"] == 4 and not status["open_orders"]
    assert not status["responsibilities"]["settlement_pending"] and not status["responsibilities"]["reserved"]
    assert status["writer_instance_id"] == read(lane / "service-status.recovery.json")["writer_instance_id"]
    access = 0x100000 | (0x1000 if recovery else 0)  # SYNCHRONIZE, optionally QUERY_LIMITED_INFORMATION
    worker = _winapi.OpenProcess(access, False, active["worker_pid"])
    try:
        assert service.poll() is None and _winapi.WaitForSingleObject(worker, 0) == _winapi.WAIT_TIMEOUT
        if recovery:
            recovery.capture(lane, active, status, held, worker)
            assert service.poll() is None and _winapi.WaitForSingleObject(worker, 0) == _winapi.WAIT_TIMEOUT
        assert not (lane / "fixture-release-rejection").exists()
        assert not (lane / "writer-retired.json").exists()
        assert 0 <= time.time_ns() - (lane / "receipt-held.json").stat().st_mtime_ns < 12_000_000_000
        service.kill()
        assert service.wait(timeout=5) != 0
        assert _winapi.WaitForSingleObject(worker, 8000) == _winapi.WAIT_OBJECT_0
    finally:
        _winapi.CloseHandle(worker)
    assert not (lane / "writer-retired.json").exists()
    if recovery:
        recovery.seal(lane)
    print("PASS Service killed before stale refusal delivery, Worker exited", service.pid, active["worker_pid"], flush=True)


def retry_stopped_owner(lane, control, saved, initial, report, launched, committed, registry, *,
                        fresh, reason="rejection"):
    """A second approval pair cannot replace the missing clean pause of the last owner."""
    epoch = initial["restore_epoch"]
    generation = initial["auth_generation"]
    command = f"{'fresh' if fresh else 'reuse'}-after-{reason}-{epoch}"
    retry = list(launched)
    req = retry[1] = dict(launched[1], lifecycle_command_id=command, service_epoch=epoch,
                          writer_instance_id=initial["writer_instance_id"], expected_auth_generation=generation,
                          target_auth_generation=generation + 1, account_witness_digest=report["account_witness_digest"])
    retry[retry.index("--command-id") + 1] = command
    retry[retry.index("--expected-generation") + 1] = str(generation)
    approvals = lane / "approvals.json"
    if fresh:
        doc = read(approvals)
        pause = saved["pause"]
        original, = [a for a in doc["approvals"] if cli["_desk_digest"](a) == pause["original_approval_digest"]]
        worker = retry[retry.index("--approval") + 1] = "fixture-" + command
        gateway = req["gateway_approval_ref"] = "gateway-" + command
        assert original["mode"] == "PAPER" and original["action"] == "submit_strategy_plan"
        assert not {worker, gateway}.intersection(a["approval_ref"] for a in doc["approvals"])
        assert all(sha256(k.encode()).hexdigest() not in committed["used"] for k in (worker, gateway))
        expiry = min(pause["original_expires_at_ns"], time.time_ns() + 90_000_000_000)
        add_resume_approvals(doc, original, req, worker, expiry, gateway=True)
        save(approvals, doc)
    prior = approvals.read_bytes()
    denied = control(*retry)
    assert denied["status"] == "REJECTED" and denied["reason"] == "RESUME_PAUSED_OWNER_REQUIRED", denied
    recorded = read(registry)
    assert command not in committed["receipts"] and recorded["receipts"][command]["reply"] == denied
    committed["receipts"][command] = recorded["receipts"][command]
    assert recorded == committed and control(*retry) == denied
    assert read(registry) == committed and approvals.read_bytes() == prior
    if fresh:
        assert time.time_ns() < expiry
        print("PASS fresh unconsumed PAPER pair denied without a new clean pause", epoch, flush=True)


def verify_rejection_restart(lane, db, control, saved, writers, cutoff, reader, original_feed,
                             active, launched, receipt, stream, marks, events, recovery=None):
    """Unlike a clean sale restart, the only final STOP proof belongs to the old pause."""
    from paper_resume_trade import check_closed_history

    registry = lane / "service-status.paper-registry.json"
    committed = read(registry)
    entry = committed["entries"][active["strategy_id"]]
    assert entry["stage"] == "RESUMING_PAUSE" and entry["resume_verified"] == active["resume_verified"]
    assert entry["resume_attempt"]["request"] == launched[1]
    resumed = saved["path"].parent / "resume-3"
    # Candidate preparation copies the old STOP proof. No clean epoch-3
    # proof may replace it when the Service is interrupted.
    copied = read(resumed / saved["path"].name)
    assert copied == read(saved["path"]) and copied["service_epoch"] == 1
    assert entry["final_stop_proof_digest"] == copied["seal"]
    tape = lane / "venue-tape.jsonl"
    original = tape.read_bytes()
    sale_prefix = marks[-1][1]
    # Compare each replacement with the interrupted owner, never with another
    # status response. The last economic watermark is not proof of delivery.
    checkpoint = read(resumed / "private-state.json")["resume"]
    refusal, = [e["payload"] for e in events if e["stream_epoch"] == 3 and e["type"] == "DECISION_REJECTED"]
    assert checkpoint["pending_decisions"] == {refusal["decision_key"]: refusal["payload_digest"]}
    assert checkpoint["owner_session"] == active["worker_session"]
    assert checkpoint["accepted_cursor"] < sale_prefix == events[-1]["sequence"]
    expected_block = dict(
        schema="myrmeon-paper-receipt-recovery/1", status="BLOCKED", reason="READ_ONLY_OWNER_REQUIRED",
        delivery="UNKNOWN", code="TARGET_POSITION_CHANGED", decision_key=refusal["decision_key"],
        payload_digest=refusal["payload_digest"], owner_session=active["worker_session"], service_epoch=3,
        input_cursor=checkpoint["input_cursor"], accepted_cursor=checkpoint["accepted_cursor"],
        last_decision_key=checkpoint["last_decision_key"], economic_cursor=sale_prefix,
        economic_event_id=events[-1]["event_id"], worker_economic_cursor=None, delivered_receipt_cursor=None,
    )
    frames = (lane / "fixture-depth.jsonl").read_bytes().splitlines()[:original_feed.before]
    frames.extend(json.dumps(frame).encode("ascii") for frame in (original_feed.sale, original_feed.followup))

    def files():
        return {p: p.read_bytes() for name in ("worker.json", "private-state.json", "final-stop-proof.json")
                for p in lane.rglob(name)}

    frozen = files()

    def stopped(epoch):
        status = control()
        assert status["restore_epoch"] == epoch and status["economic_restore_complete"]
        assert status["gateway_stopped"] and status["stopped"] and status["gateway_sent"] == 0
        assert status["send_control"] == "AWAITING_SEND_GRANT" and not status["open_orders"]
        assert status["auth_generation"] == status["gateway_auth_generation"] == active["generation"]
        assert status["fills"] == 4 and set(status["stopped_strategies"]) == {"example-paper", "second-paper"}
        book = status["responsibilities"]
        assert not book["reserved"] and not book["settlement_pending"]
        assert book["positions"] == [dict(asset="BTC", quantity="1")]
        row = strategy(scoped(control, active["strategy_id"]))
        assert row["stage"] == "STOPPED" and row["stopped"] and not row["active"]
        assert not row["worker_ready"] and row["worker_pid"] is None and row["worker_session"] is None
        assert row["install_id"] == active["install_id"] and row["resume_verified"] == entry["resume_verified"]
        assert row["scoped_stop_command_id"] == saved["pause"]["stop_command_id"]
        assert row.get("receipt_recovery") == expected_block, (row.get("receipt_recovery"), expected_block)
        assert "receipt_recovery" not in strategy(scoped(control, saved["sibling"]["strategy_id"]))
        verify_sibling(control, saved)
        return status

    for epoch in (4, 5):
        config, statement = prepare_witness(lane, previous_cutoff=cutoff, expected_buys=3, resumed_sale=True)
        cutoff = statement["cutoff_ns"]
        assert statement["balances"] == [dict(asset="BTC", free="1", locked="0"),
                                         dict(asset="USDT", free="398.5", locked="0")]
        path = lane / f"service-{epoch}.json"
        save(path, config)
        save(lane / "reader.json", reader)
        with ExitStack() as stack:
            feed = TradeFeed(lane, stack)
            stack.enter_context(peers(lane, PEERS, service_config=path))
            feed.connect(stack)
            initial = stopped(epoch)
            writer = initial["writer_instance_id"]
            assert writer not in writers
            writers.add(writer)
            observe_paused_owner(lane, statement, initial)
            report = read(lane / "service-status.recovery.json")
            assert report["paper_terminal_coverage"] and report["terminal_witnesses"] == 4
            assert read(registry) == committed
            audit_use(lane, launched, receipt)
            prior = registry.read_bytes()
            assert control(*launched) == receipt and registry.read_bytes() == prior
            if recovery:
                approvals = (lane / "approvals.json").read_bytes()
                journal = _snapshot(db, epoch)

                def gate():
                    status = stopped(epoch)
                    assert status["writer_instance_id"] == writer
                    assert status["live_durable_prefix"] == initial["live_durable_prefix"]
                    # as_of_ns moves even when all obligations are unchanged.
                    for key in ("economic_sequence", "journal_durable", "positions", "reserved", "orders",
                                "pending_installations", "pending_fills", "sending_stopped", "stop_durable"):
                        assert status["responsibilities"][key] == initial["responsibilities"][key], key
                    assert (lane / "approvals.json").read_bytes() == approvals
                    assert registry.read_bytes() == prior and read(registry)["used"] == committed["used"]
                    audit_use(lane, launched, receipt)
                    assert files() == frozen and tape.read_bytes() == original and _snapshot(db, epoch) == journal
                    check_originals(saved)

                gate()
                row = strategy(scoped(control, active["strategy_id"]))
                recovery.verify(lane, epoch, row, launched[1], stream, journal[2], gate)
                gate()
            for fresh in (False, True):
                retry_stopped_owner(lane, control, saved, initial, report, launched, committed, registry, fresh=fresh)
            assert market_images(lane)[-1]["seq"] == len(frames)
            feed.send(b"\n".join(frames) + b"\n")
            feed.last_update = json.loads(frames[-1])["u"]
            extra = feed.update(1, str(48 + epoch))
            frames.append(json.dumps(extra).encode("ascii"))
            until(lambda: control()["last_cut_sequence"] == len(frames), "new input after Service interruption")
            until(lambda: market_images(lane)[-1]["seq"] == len(frames), "new execution market after restart")
            latest = market_images(lane)[-1]
            assert latest["trade_prefix"] == 4 and latest["bids"][0] == dict(price="100.5", qty=extra["b"][0][1])
            assert stopped(epoch)["writer_instance_id"] == writer and read(registry) == committed
            audit_use(lane, launched, receipt)
            check_closed_history(lane, active, sale_prefix, "0", "299.5")
            sibling = saved["sibling"]
            assets = cli["native"]("myrmeon-control", "history", lane.resolve(), sibling["install_id"], "assets", "0", "10")
            assert assets["source"] == "journal" and assets["status"] == "HISTORICAL" and assets["mode"] == "PAPER"
            assert all(assets[k] == sibling[k] for k in ("strategy_id", "strategy_version", "install_id"))
            assert assets["durable_prefix"] >= sale_prefix and assets["next_offset"] is None
            assert assets["data"]["balances"] == [
                dict(asset="BTC", free="1", reserved="0"), dict(asset="USDT", free="99", reserved="0")]
        current, heads, rows = _snapshot(db, epoch)
        assert current == stream and heads[:-1] == marks and rows[:len(events)] == events
        assert [e["type"] for e in rows[len(events):]] == ["RECOVERY_OBSERVED"]
        assert tape.read_bytes() == original and files() == frozen and set(lane.rglob("resume-*")) == {resumed}
        check_originals(saved)
        print("PASS blocked receipt for original owner only", epoch, "input", checkpoint["input_cursor"],
              "accepted", checkpoint["accepted_cursor"], "economic", sale_prefix, "delivery unknown", flush=True)
        print("PASS ordinary restart after lost refusal", epoch, heads, "stopped, no resend, separate ledgers", flush=True)
        marks, events = heads, rows


def check(root, db, owner, loss, prior_mismatch=False, receipt_restart=False, replay_terminal=False,
          disputed_service=False, disputed_timeline=False, batch=False, split=False, first_cut=None,
          after_no_order=None, recovery=None, overlap=False, overlap_cut=None, observe=False, fill_policy=None,
          reference=None):
    builtin = bool(fill_policy and fill_policy.get("builtin_snapshot"))
    assert not fill_policy or (batch and overlap and (observe != builtin))
    assert not builtin or (fill_policy["interleaved"] and not observe)
    cuts = PARTIAL_CUTS if fill_policy and fill_policy.get("partial") else CALLBACK_CUTS
    assert not observe or overlap
    pending_observer = overlap_cut in ("observer", "callback")
    assert not pending_observer or (batch and overlap and observe)
    assert overlap_cut != "callback" or (fill_policy and fill_policy["threshold"] == 2)
    confirm = bool(fill_policy and fill_policy.get("fee_confirmation"))
    lane, control, source = prepare(root, True, callback_fixture=bool(fill_policy), fee_confirmation=confirm)
    if confirm:
        assert fill_policy["partial"]
        assert read(lane / "service.json")["fee_bps"] == read(lane / "venue.json")["fee_bps"] == 10
        charge = "first t3 charge" if fill_policy.get("first_fee") else "t3 confirmation"
        print("MODE quote fees at 10 bps with", charge, flush=True)
    assert source["strategy_id"] == "example-paper"
    target = scoped(control, source["strategy_id"])
    bid = dict(kind="BEST_BID")
    source["program"]["rules"] = [
        cli["rule"]("open", cli["compare"](bid, "EQ", "100"), "1"),
        cli["rule"]("close", cli["compare"](bid, "EQ", "100.5"), "0"),
    ]
    if batch:
        # The first rule raises the projected position to 0.4. The second
        # completes the target in the same decision. Once reserved, free
        # cash cannot trigger the starter again, including after the sale.
        opening = dict(kind="AND", items=[cli["compare"](bid, "EQ", "100"),
                                         cli["compare"](dict(kind="CASH_FREE"), "GT", "250")])
        source["program"]["rules"].insert(0, cli["rule"]("starter", opening, "0.4"))
    print("MODE", "loss" if loss else "delivery", "pair" if batch else "single", flush=True)
    saved, prior = initial_owner(root, db, lane, control, source, owner, loss, batch, split, overlap, observe,
                                 fill_policy)
    if saved.get("first_fee"):
        from paper_first_fee import save_hold
        saved["first_fee_owner"] = owner
        save_hold(lane, prior["events"])
        if fill_policy.get("first_fee_cut"):
            from paper_first_fee import check_cut
            check_cut(lane, db, control, saved, prior, fill_policy["first_fee_cut"])
            check_originals(saved)
            return
    reader = read(lane / "reader.json")
    hold_ack = overlap_cut in ("handoff", "image")
    crash = receipt_restart and first_cut == "first-two-inputs-approved"
    if (receipt_restart or first_cut or pending_observer) and not loss:
        # Epoch 1 and its held report producer have exited. Epoch 3 has
        # a separate writer barrier, initially closed.
        (lane / "fixture-release").unlink()
    writers, cutoff = {saved["writer"]}, 0
    for epoch in (2, 3):
        check_originals(saved)
        saved["epoch"] = epoch
        config, statement = prepare_witness(lane, previous_cutoff=cutoff, expected_buys=saved["buys"])
        fault = fill_policy.get("fee_dispute") if confirm else None
        if fault and epoch == (2 if fault == "conflict" else 3):
            from paper_fee_confirmation import disputed_confirmation
            disputed_confirmation(lane, db, control, saved, prior, writers, config, statement, owner, fault)
            check_originals(saved)
            return
        if disputed_timeline and epoch == 2:
            return disputed_replacement(lane, db, control, saved, prior, config, True)
        if (replay_terminal or disputed_service) and epoch == 2:
            reject_terminal_replay(lane, db, saved, prior)
            if disputed_service:
                return disputed_replacement(lane, db, control, saved, prior, config, False)
        cutoff = statement["cutoff_ns"]
        if prior_mismatch and epoch == 2:
            bad_statement(lane, config, statement)
        path = lane / f"service-{epoch}.json"
        save(path, config)
        with ExitStack() as stack:
            if epoch == 2:
                (lane / "fixture-cut").write_text("shared-restored-2", encoding="ascii")
                stack.enter_context(peers(lane, PEERS, owner, service_config=path))
            else:
                if receipt_restart or first_cut:
                    if first_cut in ("first-two-inputs", "first-two-inputs-approved"):
                        (lane / "fixture-two-inputs").touch()
                    if crash:
                        (lane / "fixture-hold-rejection").touch()
                    barrier = "resume-first" if first_cut else "resume-trade-receipt"
                    (lane / "fixture-cut").write_text(barrier, encoding="ascii")
                elif overlap:
                    if hold_ack:
                        (lane / "fixture-overlap-cut").touch(exist_ok=False)
                    if pending_observer:
                        assert not (lane / "fixture-release").exists()
                        (lane / "fixture-observer-pending").touch(exist_ok=False)
                    barrier = "shared-restored-3-overlap-" + saved["overlap_digest"]
                    if confirm:
                        from paper_fee_confirmation import confirmation_barrier
                        barrier = confirmation_barrier(saved)
                    elif observe:
                        barrier += "-fills" if fill_policy else "-observe"
                        if saved["partial"]:
                            barrier += "-partial"
                    (lane / "fixture-cut").write_text(barrier, encoding="ascii")
                else:
                    (lane / "fixture-cut").unlink()
                if confirm:
                    from paper_fee_sale_restart import FeeTradeFeed
                    feed = FeeTradeFeed(lane, stack)
                else:
                    feed = TradeFeed(lane, stack)
                if epoch == 3 and fill_policy and fill_policy.get("first_capacity"):
                    saved["first_capacity"] = fill_policy["first_capacity"]
                    with (lane / "fixture-first-capacity").open("x", encoding="ascii") as out:
                        out.write("watch" if saved["first_capacity"].startswith("watch-") else saved["first_capacity"])
                if builtin and fill_policy.get("first_zero"):
                    saved["first_zero"] = fill_policy["first_zero"]
                    (lane / "fixture-zero-write").touch(exist_ok=False)
                    if saved["first_zero"] in ("waiting", "withdrawn", "interrupted"):
                        (lane / "fixture-zero-ack").touch(exist_ok=False)
                test_owner = owner if receipt_restart or first_cut or overlap else None
                running = stack.enter_context(peers(lane, PEERS, test_owner, service_config=path))
                if epoch == 3 and saved.get("first_capacity") == "reader":
                    saved["first_reader"] = running["reader"]
                if epoch == 3 and saved.get("first_capacity") == "watch-worker":
                    saved["watch_children"] = running["service"], running["reader"]
                feed.connect(stack)
            if prior_mismatch and epoch == 2:
                report = read(lane / "service-status.recovery.json")
                status = control()
                assert status["restore_epoch"] == 2 and status["writer_instance_id"] not in writers
                writers.add(status["writer_instance_id"])
                assert report["account_witness_digest"] == cli["_desk_digest"](statement)
                assert report["witness_differences"] and not status["economic_restore_complete"]
                assert status["gateway_stopped"] and status["gateway_sent"] == 0
                assert first_decision(db, prior["stream"], 2) is None
                print("PASS first replacement refused", report["witness_differences"], flush=True)
                prior = inspect_prefix(db, saved["tape"], settled_epoch=1, through_epoch=2, batch=batch)
                assert prior["events"][-1]["payload"]["differences"] == report["witness_differences"]
                continue
            status = verify_paused(lane, db, target, saved, epoch)
            assert status["writer_instance_id"] not in writers
            writers.add(status["writer_instance_id"])
            observe_paused_owner(lane, statement, status)
            report = read(lane / "service-status.recovery.json")
            assert report["terminal_witnesses"] == saved["buys"]
            # This diagnostic is measured before the statement settles the hold.
            assert report["paper_terminal_coverage"] is (not ((loss or saved.get("first_fee", False)) and epoch == 2))
            if epoch == 3:
                if not prior_mismatch:
                    digest = check_settlement(report, prior, saved)
                feed.prime()
            until(lambda: control()["last_cut_sequence"] > status["last_cut_sequence"], "fresh paused input")
            current = verify_paused(lane, db, target, saved, epoch)
            assert current["gateway_stopped"] and current["send_control"] == "AWAITING_SEND_GRANT"
            assert first_decision(db, prior["stream"], epoch) is None
            verify_sibling(control, saved)
            check_originals(saved)
            if epoch == 2:
                check_books(current, held=False, batch=batch, partial=saved["partial"],
                            fee_confirmation=saved["fee_confirmation"])
                assert "paper_settlement_witness" not in report
            elif prior_mismatch:
                request, _ = resume_requests(lane, saved, status, prior_mismatch=True)
                args = request("prior-mismatch")
                denied = target(*args)
                assert denied["status"] == "REJECTED" and denied["reason"] == "RESUME_SETTLEMENT_WITNESS_MISSING", denied
                assert target(*args) == denied
                assert not strategy(target).get("resume_attempt") and not (saved["path"].parent / "resume-3").exists()
                assert control()["gateway_stopped"] and control()["gateway_sent"] == 0
                unchanged(lane, db, saved, 3)
                verify_sibling(control, saved)
                print("PASS clean second statement cannot clear prior mismatch", denied["reason"], flush=True)
                break
            else:
                if overlap:
                    from paper_pause_overlap import reject_corrupt
                    check_books(current, held=False, batch=True, partial=saved["partial"],
                                fee_confirmation=saved["fee_confirmation"])
                    reject_corrupt(lane, db, control, target, saved, status, feed)
                    if saved["interleaved"]:
                        # The additional vetoes can exhaust the first book's freshness.
                        # Publish an actual paused update before testing the next set.
                        feed.refresh_paused(control, until, saved["buy_fills"], qty="53")
                reject_invalid(lane, db, control, target, saved, status, feed)
            prefix = inspect_prefix(db, saved["tape"], settled_epoch=saved["settled_epoch"], through_epoch=epoch,
                                    batch=batch, split=split, partial=saved["partial"],
                                    fee_confirmation=saved["fee_confirmation"], interleaved=saved["interleaved"])
            assert prefix["marks"][:-1] == prior["marks"]
            assert prefix["events"][:len(prior["events"])] == prior["events"]
            if confirm:
                verify_confirmation(saved, statement, prefix["events"], epoch)
            print("PASS PAUSED after restart and input", epoch, prefix["marks"], flush=True)
            if epoch == 3 and builtin:
                saved["snapshot_head"] = prefix["events"][-1]
            elif epoch == 3 and fill_policy:
                saved["callback_head"] = prefix["events"][-1]
            if epoch == 3 and overlap_cut in cuts:
                from paper_pause_overlap import interrupt_callback, verify_handoff_restarts
                interrupted = interrupt_callback(lane, db, target, saved, status, prefix, digest,
                                                 feed, running["service"], cuts[overlap_cut])
                break
            if epoch == 3 and hold_ack:
                from paper_pause_overlap import interrupt_handoff, verify_handoff_restarts
                interrupted = interrupt_handoff(lane, db, target, saved, status, prefix, digest,
                                                feed, running["service"], image=overlap_cut == "image")
                if overlap_cut == "image":
                    verify_sibling(control, saved)
                    check_books(control(), held=False, batch=True, partial=saved["partial"],
                                fee_confirmation=saved["fee_confirmation"])
                break
            if epoch == 3:
                cut = "first-candidate-" + overlap_cut if pending_observer else first_cut
                args, reply = resume(lane, db, target, saved, status, until, feed=feed,
                                     cut=cut or ("receipt" if receipt_restart else None),
                                     hold_rejection=crash, after_no_order=after_no_order,
                                     overlap_admission=overlap_cut == "admission")
                assert args[1]["schema"] == ("myrmeon-paper-resume/4" if batch else "myrmeon-paper-resume/3") and args[1]["settlement_digest"] == digest
                audit_use(lane, args, reply)
                verify_sibling(control, saved)
                final = strategy(target)
                if overlap:
                    from paper_pause_overlap import check_verified
                    check_verified(lane, saved, final)
                    if pending_observer or overlap_cut == "admission" or (fill_policy and fill_policy.get("threshold") == 3 and not saved["partial"]):
                        check_books(control(), held=False, batch=True, partial=saved["partial"],
                                    fee_confirmation=saved["fee_confirmation"])
                if saved.get("first_zero") == "interrupted":
                    from paper_zero_restart import interrupt_owner
                    interrupt_owner(lane, db, running["service"], final, control(), saved)
                if crash:
                    lose_rejection(lane, running["service"], final, control(), recovery)
        check_originals(saved)
        if epoch == 2:
            assert (lane / "venue-tape.jsonl").read_bytes() == saved["tape"]
            prior = inspect_prefix(db, saved["tape"], settled_epoch=saved["settled_epoch"], through_epoch=2,
                                   batch=batch, split=split, partial=saved["partial"],
                                   fee_confirmation=saved["fee_confirmation"], interleaved=saved["interleaved"])
            assert prior["events"] == prefix["events"]

    if pending_observer or overlap_cut in ("admission", "image"):
        check_originals(saved)
        unchanged(lane, db, saved, 3)
        assert _snapshot(db, 3) == (prefix["stream"], prefix["marks"], prefix["events"])
        print("PASS overlap", overlap_cut, "intact pause, no Journal change, unchanged books", flush=True)
        return
    if overlap_cut == "handoff" or overlap_cut in cuts:
        check_originals(saved)
        return verify_handoff_restarts(lane, db, control, saved, writers, cutoff, reader, prefix,
                                       interrupted, retry_stopped_owner)
    if prior_mismatch:
        closed = inspect_prefix(db, saved["tape"], settled_epoch=1, through_epoch=3, batch=batch)
        assert closed["events"][:len(prior["events"])] == prior["events"]
        added, = closed["events"][len(prior["events"]):]
        assert added["type"] == "RECOVERY_OBSERVED" and added["payload"]["differences"] == []
        check_originals(saved)
        print("PASS historical account mismatch, no candidate or send", closed["marks"], flush=True)
        return
    stream, marks, events = _snapshot(db, 3)
    assert stream == prefix["stream"] and events[:len(prefix["events"])] == prefix["events"]
    suffix = events[len(prefix["events"]):]
    if saved.get("first_capacity", "").startswith("watch-"):
        from paper_spot_watch import retained
        retained(db, saved)
    if saved.get("first_capacity") in ("short", "conflict", "gateway", "lease", "reader", "watch-worker", "watch-short", "watch-mismatch", "watch-gap"):
        assert suffix == saved["restricted_suffix"]
        if not builtin:
            from paper_paused_fills import check_closed
            assert saved["first_capacity"] == "watch-short"
            check_closed(saved, events, sold=False, released=True)
        assert final["stage"] == "STOPPED" and not final["active"] and final["worker_pid"] is None
        if saved["first_capacity"] not in ("gateway", "reader", "watch-worker"):
            assert final["clean_completion"]
        else:
            assert not final["cross_service_restore_allowed"]
            print("First authority STOP", saved["first_capacity"], "clean completion", final["clean_completion"], flush=True)
        assert (lane / "venue-tape.jsonl").read_bytes() == saved["tape"]
        print("PASS stopped after restricted sale", saved["first_capacity"], marks, flush=True)
        if saved["first_capacity"] in ("watch-gap", "reader", "watch-worker", "watch-short"):
            from paper_spot_watch import verify_stopped_restarts
            verify_stopped_restarts(lane, db, control, saved, writers, cutoff, reader, feed, final,
                                    args, reply, stream, marks, events, check_books)
        return
    if saved.get("first_zero") == "interrupted":
        from paper_zero_restart import verify_replacement
        assert suffix == saved["zero_events"]
        return verify_replacement(lane, db, control, saved, writers, cutoff, reader, feed, final,
                                  args, reply, stream, marks, events, retry_stopped_owner, check_books)
    if saved.get("first_zero"):
        from paper_first_zero import verify_boundary
        verify_boundary(lane, saved, suffix, final)
        return  # No ordinary replacement or reauthorization after this probe.
    approved_pair = first_cut == "first-two-inputs-approved"
    if first_cut and not approved_pair:
        unchanged(lane, db, saved, 3)
        assert final["resume_verified"]["settlement_digest"] == digest
        assert not [e for e in suffix if e["type"].startswith(("DECISION_", "ORDER_", "TRANSPORT_", "FILL_"))]
        print("PASS /4", first_cut, "closed owner, no decision, order, transport or fill", marks, flush=True)
        return
    decisions = [e for e in suffix if e["type"].startswith("DECISION_")]
    if fill_policy and fill_policy.get("threshold") == 3 and not saved["partial"]:
        from paper_paused_fills import check_closed
        idle, = decisions
        assert idle == suffix[0] and idle["type"] == "DECISION_ACCEPTED"
        assert idle["payload"]["original_proposal"]["actions"] == [dict(kind="NO_ORDER")]
        assert all(e["order_ref"] is None and not e["type"].startswith(("ORDER_", "TRANSPORT_", "FILL_"))
                   for e in suffix)
        assert final["stage"] == "STOPPED" and final["clean_completion"] and final["worker_pid"] is None
        assert (lane / "venue-tape.jsonl").read_bytes() == saved["tape"]
        check_closed(saved, events, sold=False)
        return
    if after_no_order:
        idle, *later = decisions
        assert idle == suffix[0] and idle["type"] == "DECISION_ACCEPTED"
        assert idle["strategy_instance"] == source["strategy_id"] and idle["stream_epoch"] == 3
        assert idle["payload"]["original_proposal"]["actions"] == [dict(kind="NO_ORDER")]
        assert not idle["payload"]["receipt"]["order_refs"]
        if after_no_order not in ("approved", "rapid"):
            assert not later and final["stage"] == "STOPPED" and not final["active"]
            assert all(e["order_ref"] is None and not e["type"].startswith(("ORDER_", "TRANSPORT_", "FILL_"))
                       for e in suffix)
            assert (lane / "venue-tape.jsonl").read_bytes() == saved["tape"]
            action = "blocked" if after_no_order.startswith("idle-") else "withdrawn"
            print("PASS /4", after_no_order, action, "after durable NO_ORDER, no new order, write or fill",
                  marks, flush=True)
            return
        first, follow_up = later
    elif approved_pair:
        if crash:
            first, stale = decisions
            follow_up = None
        else:
            first, stale, follow_up = decisions
        assert stale["type"] == "DECISION_REJECTED" and stale["strategy_instance"] == "example-paper"
        assert stale["payload"]["code"] == "TARGET_POSITION_CHANGED" and stale["order_ref"] is None
        assert stale["payload"]["receipt"]["order_refs"] == []
        assert stale["payload"]["original_proposal"] == read(lane / "second-queued.json")["proposal"]
        assert first["payload"]["original_proposal"] == read(lane / "first-ingress.json")["proposal"]
    else:
        first, follow_up = decisions
    assert first["type"] == "DECISION_ACCEPTED" and first["strategy_instance"] == "example-paper"
    ref, = first["payload"]["receipt"]["order_refs"]
    assert ref["side"] == "SELL"
    if follow_up is not None:
        assert follow_up["type"] == "DECISION_ACCEPTED" and follow_up["strategy_instance"] == "example-paper"
        assert not follow_up["payload"]["receipt"]["order_refs"]
    writes = [e for e in suffix if e["order_ref"] is not None]
    assert [e["type"] for e in writes] == [
        "ORDER_INSTALLED", "TRANSPORT_INSTALLED", "TRANSPORT_INSTALLED", "ORDER_ACKNOWLEDGED",
        "FILL_APPLIED", "ORDER_TERMINAL",
    ]
    assert all(e["strategy_instance"] == "example-paper" and e["stream_epoch"] == 3
               and e["order_ref"] == ref["logical_order_id"] for e in writes)
    sale = writes[-2]
    assert sale["payload"]["price"] == "100.5" and sale["payload"]["qty"] == "1"
    tape = (lane / "venue-tape.jsonl").read_bytes()
    assert tape.startswith(saved["tape"])
    *prior_trades, trade = [trade for trade, _ in _chain(tape)]
    assert len(prior_trades) == saved["buy_fills"]
    assert trade["side"] == "SELL" and trade["native_trade_id"] == sale["payload"]["native_trade_id"]
    assert trade["client_order_id"] == ref["client_order_id"] == sale["payload"]["client_order_id"]
    if fill_policy:
        if builtin:
            from paper_snapshot import check_flat
            check_flat(saved)
        else:
            from paper_paused_fills import check_closed
            assert fill_policy["threshold"] == saved["buy_fills"] - 1
            check_closed(saved, events, sold=True)
        if reference is not None:
            from paper_interleaved_reference import verify_reference
            closed = read(saved["path"].parent / "resume-3" / "private-state.json")
            verify_reference(lane, events, closed, expected=reference, first_fee=saved.get("first_fee", False),
                             rust_process=bool(fill_policy.get("rust_process")), builtin=builtin,
                             idle_first=after_no_order in ("approved", "rapid"))
    print("PASS sealed pause retained, original sibling unchanged, one resumed SELL", marks, flush=True)
    if confirm:
        from paper_fee_sale_restart import verify_fee_sale_restarts
        return verify_fee_sale_restarts(lane, db, control, saved, writers, cutoff, reader, feed,
                                        final, args, reply, stream, marks, events)
    if crash:
        verify_rejection_restart(lane, db, control, saved, writers, cutoff, reader, feed,
                                 final, args, reply, stream, marks, events, recovery)
    elif receipt_restart:
        from paper_sale_restart import verify_after_sale
        verify_after_sale(lane, db, control, saved, writers, cutoff, reader, feed,
                          final, args, reply, verify_sibling, audit_use)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--pg-bin", type=Path, required=True)
    parser.add_argument("--test-owner", type=Path, required=True)
    faults = parser.add_mutually_exclusive_group()
    faults.add_argument("--loss", action="store_true", help="Terminate the paused Service before delivery")
    faults.add_argument("--prior-mismatch", action="store_true", help="Disagree on cash at the first restart")
    parser.add_argument("--receipt-restart", action="store_true",
                        help="Lose the SELL receipt or, with --first-cut two-inputs-approved, crash the Service "
                             "before rejection delivery. Verify two additional ordinary owners")
    parser.add_argument("--resolve-held-rejection", action="store_true",
                        help="Verify a read-only refusal receipt in an isolated Worker after the approved pair cut")
    parser.add_argument("--replay-terminal", action="store_true",
                        help="With --loss, reject duplicate post-terminal trades on private tape copies")
    parser.add_argument("--disputed-service", action="store_true",
                        help="With --loss, supply a disputed tape to a stopped replacement Service")
    parser.add_argument("--disputed-timeline", action="store_true",
                        help="With --loss, isolate one terminal on a different timeline")
    parser.add_argument("--batch", action="store_true", help="Pause two acknowledged BUY IOCs from one decision")
    parser.add_argument("--split", action="store_true", help="Lose the Service after the first of two settlements")
    parser.add_argument("--overlap", action="store_true",
                        help="With --batch alone, hold a read-only Journal cursor across the second settlement")
    parser.add_argument("--observe", action="store_true",
                        help="With --batch --overlap, verify the paused Worker's read-only economic observations")
    from paper_paused_fills import interleaved_callback, rust_fills_path, stage
    parser.add_argument("--builtin-snapshot", action="store_true",
                        help="With --interleaved, refresh an EMA strategy once without a callback")
    parser.add_argument("--rust-fills", type=rust_fills_path, metavar="PATH",
                        help="Use the reviewed Rust callback with --interleaved")
    comparison = parser.add_mutually_exclusive_group()
    comparison.add_argument("--reference", type=Path,
                            help="Compare the direct interleaved sale with a saved uninterrupted run")
    comparison.add_argument("--idle-reference", type=Path,
                            help="Compare --after-no-order approved with an uninterrupted --idle-first run")
    parser.add_argument("--first-fee-cut", choices=("debit-cut", "short-terminal", "wallet-only", "wrong-debit", "wrong-wallet"),
                        help="Interrupt the wallet append or withhold t4's terminal from recovery")
    first_write = parser.add_mutually_exclusive_group()
    first_write.add_argument("--first-book-gap", action="store_const", const="watch-gap", dest="first_capacity",
                             help="Skip one real Reader depth update at the queued first SELL with full funding")
    first_write.add_argument("--first-authority", choices=("lease", "gateway", "reader", "watch-worker"), dest="first_capacity",
                             help="Expire the lease, withdraw gateway review or disconnect the Reader or Worker at first SELL write")
    first_write.add_argument("--first-capacity", choices=("exact", "short", "conflict",
                                                          "watch-exact", "watch-short", "watch-mismatch"),
                        help="Install a synthetic BTC obligation at the first SELL write. Callbacks support watch-exact and watch-short")
    parser.add_argument("--first-zero", choices=("approved", "changed", "waiting", "withdrawn", "interrupted"),
                        help="With --builtin-snapshot --first-fee, return zero bytes on the first SELL "
                             "and check continuation, a changed checkpoint, delayed ACK, withdrawal or Service loss")
    parser.add_argument("--first-fee", action="store_true",
                        help="Delay the first t3 charge until the controlled interleaved statement")
    parser.add_argument("--interleaved", action="store_true",
                        help="With repeated reports and fees, first post the stopped sibling between t2 and t3")
    parser.add_argument("--fee-confirmation", action="store_true",
                        help="With --partial, charge 10 bps and confirm one fee twice on every account statement")
    parser.add_argument("--fee-dispute", choices=("conflict", "missing", "other-trade"),
                        help="With --fee-confirmation, challenge a replacement with a freshly pinned bad statement")
    parser.add_argument("--repeat-reports", action="store_true",
                        help="With --partial, redeliver the first partial and the stopped sibling's native report")
    parser.add_argument("--partial", action="store_true",
                        help="With --fill-policy three or --builtin-snapshot, match the first target BUY against two native lots")
    parser.add_argument("--fill-policy", choices=("two", "three"),
                        help="With --batch --overlap --observe, require two or three observed fills for the SELL")
    parser.add_argument("--overlap-cut", choices=("handoff", "image", "admission", "observer", "callback", *PARTIAL_CUTS),
                        help="With --batch --overlap, lose the Service or replace the verified file before ACK, "
                             "change the closure before admission, change a pending observation with --observe, "
                             "omit one terminal or interrupt a volatile callback prefix with --fill-policy two or --partial")
    parser.add_argument("--first-cut", choices=("gateway", "worker", "sibling", "expiry", "callback-state",
                                                  "published-gateway", "two-inputs", "two-inputs-approved", "candidate-pending",
                                                  "candidate-extra", "candidate-receipt"),
                        help="With --batch, probe first admission. two-inputs-approved keeps both grants intact")
    parser.add_argument("--after-no-order", choices=("approved", "rapid", "worker", "gateway", "idle-expiry", "idle-receipt",
                                                     "idle-pending", "idle-rollback"),
                        help="Keep, expire or withdraw reviews after NO_ORDER, or replace a pending first-fee checkpoint")
    args = parser.parse_args()
    if not __debug__:
        parser.error("This test requires Python assertions")
    if args.builtin_snapshot:
        if (not args.batch or not args.overlap or not args.interleaved or args.observe or args.fill_policy
                or args.rust_fills is not None or args.overlap_cut not in (None, "handoff", "admission", "image")):
            parser.error("--builtin-snapshot requires --batch --overlap --interleaved without a callback or observer")
    if args.first_fee_cut and (not args.first_fee or args.fee_dispute or args.after_no_order or args.reference
                               or args.idle_reference or args.overlap_cut):
        parser.error("--first-fee-cut requires --first-fee without another cut or reference")
    callback_watch = (args.first_capacity in ("watch-exact", "watch-short") and args.interleaved
                      and args.observe and args.fill_policy == "three" and args.partial)
    if args.first_capacity and (not (args.builtin_snapshot or callback_watch) or not args.first_fee
                                or args.after_no_order != "approved"
                                or args.first_zero or args.first_fee_cut or args.fee_dispute or args.overlap_cut
                                or args.first_cut or (args.first_capacity not in ("exact", "watch-exact") and args.idle_reference)):
        parser.error("first write probes need --first-fee --after-no-order approved and a built-in snapshot "
                     "or an interleaved three-fill callback for watch-exact or watch-short")
    if args.first_zero and (not args.builtin_snapshot or not args.first_fee or args.first_fee_cut
                            or args.fee_dispute or args.after_no_order or args.reference or args.idle_reference
                            or args.overlap_cut):
        parser.error("--first-zero requires --builtin-snapshot --first-fee without another cut or reference")
    if args.first_fee and not args.interleaved:
        parser.error("--first-fee requires --interleaved")
    if args.rust_fills is not None and not args.interleaved:
        parser.error("--rust-fills requires --interleaved")
    reference = None
    comparison_path = args.reference or args.idle_reference
    if comparison_path is not None:
        from paper_interleaved_reference import reference_schema
        idle_first = args.idle_reference is not None
        allowed = args.interleaved and not args.fee_dispute and not args.overlap_cut
        if idle_first and (not allowed or args.after_no_order not in ("approved", "rapid")):
            parser.error("--idle-reference requires --interleaved, an approved or rapid hold, and no cuts")
        if not idle_first and (not allowed or args.after_no_order):
            parser.error("--reference requires --interleaved with the direct sale and no cuts")
        try:
            with comparison_path.open("rb") as source:
                raw = source.read(65537)
            if len(raw) > 65536:
                parser.error("oversized reference")
            reference = json.loads(raw)
        except (OSError, ValueError) as error:
            parser.error(f"cannot read reference file: {error}")
        schema = reference_schema(args.builtin_snapshot, idle_first, args.first_fee)
        if (not isinstance(reference, dict) or reference.get("schema") != schema
                or _canonical(reference) + b"\n" != raw):
            parser.error(f"expected a canonical {schema} file")
        if args.builtin_snapshot:
            if reference.get("callback", True) is not None or reference.get("visible") != [] or not reference.get("snapshot"):
                parser.error("expected a built-in EMA control without a callback")
        elif reference.get("callback") != interleaved_callback(args.rust_fills is not None):
            parser.error("--reference callback policy or digest does not match the selected callback")
        print("Uninterrupted reference SHA256", sha256(raw).hexdigest(), flush=True)
    if args.interleaved and not (args.fee_confirmation and args.repeat_reports):
        parser.error("--interleaved requires --fee-confirmation and --repeat-reports")
    if args.fee_confirmation and not args.partial:
        parser.error("--fee-confirmation requires --partial")
    if args.fee_dispute and (not args.fee_confirmation or args.overlap_cut or args.after_no_order):
        parser.error("--fee-dispute requires --fee-confirmation without a cut or --after-no-order")
    if args.repeat_reports and not args.partial:
        parser.error("--repeat-reports requires --partial")
    if args.partial and not args.builtin_snapshot and args.fill_policy != "three":
        parser.error("--partial requires --batch --overlap --observe --fill-policy three")
    if args.fill_policy and not (args.batch and args.overlap and args.observe):
        parser.error("--fill-policy requires --batch --overlap --observe")
    if args.partial and not args.builtin_snapshot and args.overlap_cut not in (None, "handoff", *PARTIAL_CUTS):
        parser.error("--partial supports handoff and volatile callback cuts")
    if not args.partial and args.overlap_cut == "first-partial":
        parser.error("--overlap-cut first-partial requires --partial")
    if args.fill_policy == "three" and not args.partial and (args.overlap_cut or args.after_no_order):
        parser.error("--fill-policy three without --partial requires a direct signal without a cut")
    if args.overlap_cut == "callback" and args.fill_policy != "two":
        parser.error("--overlap-cut callback requires --batch --overlap --observe --fill-policy two")
    if args.overlap_cut in CALLBACK_CUTS and args.fill_policy != "two" and not args.partial:
        parser.error("a volatile callback cut requires --batch --overlap --observe --fill-policy two")
    if args.fill_policy == "two" and args.overlap_cut not in (None, "handoff", "observer", "callback", *CALLBACK_CUTS):
        parser.error("--fill-policy two supports handoff, observer and callback cuts only")
    if args.overlap_cut == "observer" and not args.observe:
        parser.error("--overlap-cut observer requires --batch --overlap --observe")
    if args.observe and not args.overlap:
        parser.error("--observe requires --batch --overlap")
    if args.overlap_cut and not args.overlap:
        parser.error("--overlap-cut requires --batch --overlap")
    observed_idle = args.batch and args.overlap and (args.observe or args.builtin_snapshot) and not args.overlap_cut
    if args.overlap and (not args.batch or args.loss or args.prior_mismatch or args.split or args.first_cut
                         or args.receipt_restart or args.resolve_held_rejection or (args.after_no_order and not observed_idle)
                         or args.replay_terminal or args.disputed_service or args.disputed_timeline):
        parser.error("--overlap requires --batch alone")
    if args.resolve_held_rejection and not (args.batch and args.loss and args.split and args.receipt_restart
                                            and args.first_cut == "two-inputs-approved"):
        parser.error("--resolve-held-rejection requires --batch --loss --split --first-cut two-inputs-approved "
                     "--receipt-restart")
    if args.after_no_order == "rapid" and not (observed_idle and args.first_fee):
        parser.error("rapid handoff requires the observed or built-in --first-fee path")
    if args.after_no_order and args.after_no_order.startswith("idle-") and not (observed_idle and args.first_fee):
        parser.error("idle checkpoint substitutions require the observed or built-in --first-fee path")
    if args.after_no_order and not observed_idle and (not args.split or args.receipt_restart or args.first_cut):
        parser.error("--after-no-order requires a split batch or an observed or built-in overlap batch without a cut")
    if args.first_cut and (not args.batch or args.prior_mismatch):
        parser.error("--first-cut requires --batch without --prior-mismatch")
    if args.receipt_restart and args.first_cut not in (None, "two-inputs-approved"):
        parser.error("--receipt-restart supports only the approved pair or the ordinary sale")
    if args.split and not (args.batch and args.loss):
        parser.error("--split requires --batch --loss")
    if args.batch and (args.disputed_service or args.disputed_timeline or args.replay_terminal):
        parser.error("--batch supports delivery, --loss, --prior-mismatch and --receipt-restart")
    if args.disputed_timeline and (not args.loss or args.receipt_restart or args.replay_terminal or args.disputed_service):
        parser.error("--disputed-timeline requires --loss alone")
    if args.disputed_service and (not args.loss or args.receipt_restart or args.replay_terminal):
        parser.error("--disputed-service requires --loss and ends at the blocked replacement")
    if args.replay_terminal and not args.loss:
        parser.error("--replay-terminal requires --loss")
    if args.prior_mismatch and args.receipt_restart:
        parser.error("A blocked history cannot reach receipt delivery")
    with fixture(args) as (root, db), ExitStack() as resources:
        owner = root / ("fixture-service" + EXE)
        shutil.copyfile(args.test_owner, owner)
        worker = args.bin_dir.resolve() / ("myrmeon-strategy-worker" + EXE)
        shutil.copyfile(worker, root / worker.name)
        fill_policy = None
        if args.builtin_snapshot:
            fill_policy = dict(builtin_snapshot=True, partial=True, interleaved=True, repeat_reports=True,
                               fee_confirmation=True, fee_dispute=args.fee_dispute)
        elif args.fill_policy:
            fill_policy = stage(root, resources, args.fill_policy, partial=args.partial,
                                interleaved=args.interleaved, rust_fills=args.rust_fills)
            if args.repeat_reports:
                fill_policy["repeat_reports"] = True
            if args.fee_confirmation:
                fill_policy["fee_confirmation"] = True
                fill_policy["fee_dispute"] = args.fee_dispute
        if args.first_fee:
            fill_policy["first_fee"] = True
            fill_policy["first_fee_cut"] = args.first_fee_cut
            if args.first_capacity:
                fill_policy["first_capacity"] = args.first_capacity
            if args.first_zero:
                fill_policy["first_zero"] = args.first_zero
        recovery = None
        if args.resolve_held_rejection:
            from paper_held_rejection import HeldRejection
            recovery = HeldRejection(root, resources)
        check(root, db, owner, args.loss, args.prior_mismatch, args.receipt_restart, args.replay_terminal,
              args.disputed_service, args.disputed_timeline, args.batch, args.split,
              {"gateway": "first", "worker": "first-worker", "sibling": "first-sibling",
               "expiry": "first-expiry", "callback-state": "first-callback-state",
               "published-gateway": "first-published-gateway", "two-inputs": "first-two-inputs",
               "two-inputs-approved": "first-two-inputs-approved",
               "candidate-pending": "first-candidate-pending", "candidate-extra": "first-candidate-extra",
               "candidate-receipt": "first-candidate-receipt"}.get(args.first_cut), args.after_no_order, recovery,
              overlap=args.overlap, overlap_cut=args.overlap_cut, observe=args.observe, fill_policy=fill_policy,
              reference=reference)
