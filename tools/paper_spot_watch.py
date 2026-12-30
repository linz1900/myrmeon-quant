"""Independent BTC holds for the first resumed PAPER sale. Only fixture-local SQL is written."""
from contextlib import closing, contextmanager
from decimal import Decimal
from hashlib import sha256

from check_strategy_paper import read
from paper_pause_witness import _canonical, _settled_trades


def digest(value):
    return sha256(_canonical(value)).hexdigest()


def prepare(db, lane, saved):
    venue = read(lane / "venue.json")
    assert venue["bind"].startswith("127.0.0.1:") and db.autocommit
    scope = dict(venue="binance-spot", product="SPOT", instrument="BTCUSDT", account=venue["account"])
    assert all(venue[k] == v for k, v in scope.items())
    tape = (lane / "venue-tape.jsonl").read_bytes()
    assert tape == saved["tape"]
    history = (lane / "venue-tape.jsonl.market-journal").read_bytes()
    fills = _settled_trades(tape, history, scope, venue["timeline"], 3, False, partial=True, fee_confirmation=True)
    # Zero starting inventory. Quote-funded charges do not reduce base.
    total = sum(Decimal(t["qty"]) for t in fills)
    assert total == 2
    with closing(db.cursor()) as cur:
        cur.execute("SELECT current_database(), host(inet_server_addr())")
        assert tuple(cur.fetchone()) == ("interval_test", "127.0.0.1")
        cur.execute("""CREATE TEMP TABLE paper_spot_watch (
            account text PRIMARY KEY, total numeric(30,8) NOT NULL,
            locked numeric(30,8) NOT NULL CHECK (locked BETWEEN 0 AND total),
            sequence bigint NOT NULL)""")
        cur.execute("INSERT INTO pg_temp.paper_spot_watch VALUES (%s, %s, 0, 1)", (scope["account"], str(total)))
    saved["watch_account"] = scope["account"]


def balances(db, account):
    with closing(db.cursor()) as cur:
        cur.execute("""SELECT total, locked, total-locked, sequence
                       FROM pg_temp.paper_spot_watch WHERE account=%s""", (account,))
        (total, locked, free, sequence), = cur.fetchall()
    return dict(total=format(Decimal(total).normalize(), "f"), locked=format(Decimal(locked).normalize(), "f"),
                free=format(Decimal(free).normalize(), "f"), sequence=sequence)


@contextmanager
def owned_worker_loss(lane, saved, active, control):
    """Return an interrupt bound to one live disposable Service child on Windows."""
    import os
    import subprocess
    from pathlib import Path
    import _winapi
    from check_prepared_paper_once import terminate_owned_worker
    from clean_paper_restore import strategy

    service, reader = saved["watch_children"]
    pid = active["worker_pid"]
    if (not __debug__ or not isinstance(pid, int) or pid <= 0 or service.poll() is not None
            or reader.poll() is not None or active["strategy_id"] != "example-paper"):
        raise RuntimeError("Expected the active isolated PAPER Worker")
    # Pin the process object before checking its parent. The existing interruption
    # helper checks the exact image and current session using its own live handle.
    handle = _winapi.OpenProcess(_winapi.SYNCHRONIZE, False, pid)
    try:
        shell = Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
        parent = subprocess.check_output([
            str(shell), "-NoProfile", "-NonInteractive", "-Command",
            f'(Get-CimInstance Win32_Process -Filter "ProcessId={pid}" -Property ParentProcessId).ParentProcessId'
        ], cwd=Path(__file__).resolve().parents[2], timeout=8, creationflags=subprocess.CREATE_NO_WINDOW)
        if int(parent) != service.pid or service.poll() is not None:
            raise RuntimeError("PAPER Worker is not a child of this Service")
        binary = lane.parent / "myrmeon-strategy-worker.exe"
        if binary.resolve(strict=True).parent != lane.parent.resolve() or binary.is_symlink():
            raise RuntimeError("Expected a private Worker binary")

        def current():
            row = strategy(control)
            if (service.poll() is not None or reader.poll() is not None or not row["worker_ready"]
                    or row["generation"] != active["generation"] or row["strategy_id"] != active["strategy_id"]
                    or _winapi.WaitForSingleObject(handle, 0) != _winapi.WAIT_TIMEOUT):
                raise RuntimeError("Pinned PAPER process or generation changed")
            return row

        def interrupt():
            terminate_owned_worker(lane, binary, current, active, saved["review_hold"], None)
            assert _winapi.WaitForSingleObject(handle, 0) == _winapi.WAIT_OBJECT_0
            assert reader.poll() is None and service.poll() is None
            print("PASS terminated verified Worker at first write", pid, "Service parent", service.pid,
                  "session", active["worker_session"], "Reader alive", reader.pid, flush=True)

        yield interrupt
    finally:
        _winapi.CloseHandle(handle)


def reserve(db, lane, saved, generation, until, *, interrupt=None):
    path = lane / "watch-request.json"
    request = until(lambda: read(path) if path.is_file() else None, "writer reached the first SELL callback")
    account = saved["watch_account"]
    binding = request["binding"]
    order = binding["order"]
    assert binding == dict(schema="paper-spot-watch/1", account=account, order=order,
                           tape_sha256=sha256(saved["tape"]).hexdigest())
    assert order["auth_generation"] == generation and order["strategy_instance"] == "example-paper"
    assert (order["mode"], order["instrument"], order["side"], order["reserved_qty"]) == (
        "PAPER", "BTCUSDT", "SELL", "1")
    assert (lane / "venue-tape.jsonl").read_bytes() == saved["tape"]
    assert balances(db, account) == dict(total="2", locked="0", free="2", sequence=1)
    # Commit the outside hold only after seeing the queued writer. The test
    # owner receives quantities and a request digest, never a case or verdict.
    amount = "1.00000001" if saved["first_capacity"] == "watch-short" else "1"
    with closing(db.cursor()) as cur:
        cur.execute("""UPDATE pg_temp.paper_spot_watch SET locked=locked+%s::numeric, sequence=sequence+1
                       WHERE account=%s AND sequence=1 AND total-locked >= %s::numeric RETURNING sequence""",
                    (amount, account, amount))
        assert [r[0] for r in cur.fetchall()] == [2]
    current = balances(db, account)
    assert current["locked"] == amount and current["sequence"] == 2
    proof = digest(request)
    if saved["first_capacity"] == "watch-mismatch":
        proof = digest(dict(request, binding=dict(binding, account=account+"-other")))
    response = dict(current, request=proof)
    saved["watch"] = order, response, current
    staged = lane / "watch-response.tmp"
    with staged.open("xb") as out:
        out.write(_canonical(response))
    if interrupt is not None:
        assert saved["first_capacity"] in ("watch-worker", "watch-gap") and amount == "1"
        assert not (lane / "watch-response.json").exists()
        interrupt()
    staged.rename(lane / "watch-response.json")


def interrupt_book(feed, control, active, until):
    """Omit one depth update while the real writer waits for an adequate balance."""
    before = control()
    source, = before["market"]["readers"]
    assert source["gaps"] == before["market"]["gap_events"] == 0
    assert before["gateway_attempted"] == 1 and before["gateway_sent"] == 0
    assert source["last_cut_sequence"] == before["last_cut_sequence"] == len(feed.frames)
    skipped = feed.update(4, "55")
    assert skipped["U"] == feed.sale["u"] + 2

    def observed():
        status = control()
        if status["market"]["gap_events"]:
            return status

    after = until(observed, "direct book gap at original Reader")
    current, = after["market"]["readers"]
    gap = current["last_gap"]
    assert current["session"] == source["session"] and current["gaps"] == after["market"]["gap_events"] == 1
    assert gap["channel"] == "BOOK_DELTA" and gap["status"] == "GAP" and gap["reason"], gap
    assert after["last_cut_sequence"] == current["last_cut_sequence"] == before["last_cut_sequence"]
    assert after["gateway_sent"] == 0 and after["gateway_attempted"] == 1
    worker, = [r for r in control("strategy-status")["strategies"] if r["strategy_id"] == active["strategy_id"]]
    assert worker["active"] and worker["worker_session"] == active["worker_session"]
    print("PASS original Reader and Worker alive during book gap", current["session"], worker["worker_session"],
          "cut", current["last_cut_sequence"], "updates", feed.sale["u"], skipped["U"], gap, flush=True)


def wait_gap_checkpoint(saved, payload, until):
    """The gap is a quality input while the sale still holds inventory, never a fifth price."""
    from paper_paused_fills import _engine
    path = saved["path"].parent / "resume-3" / "private-state.json"

    def observed():
        state = read(path)
        resume = state["resume"]
        if state["accepted_cursor"] != payload["receipt"]["accepted_cursor"] or resume["pending_decisions"]:
            return None
        if resume["input_cursor"] < saved["pause"]["input_cursor"] + 5:
            return None
        body = _engine(state)
        print("Gap checkpoint", resume["input_cursor"], state["accepted_cursor"], state["account"],
              body["updates"], body["invalidated_sources"], flush=True)
        assert resume["input_cursor"] == saved["pause"]["input_cursor"] + 5
        assert body["updates"] == state["warmup_samples"] == 4
        assert body["invalidated_sources"] == ["spot-book"]
        assert state["account"] == dict(cash_free="198.899", base_free="0", position="1", projected_position="0",
                                        economic_revision=payload["receipt"]["economic_revision"])
        return state

    return until(observed, "sale receipt and gap input without another market sample")


def verify(saved, ref, row):
    order, response, current = saved["watch"]
    assert order == ref
    logical = ref["logical_order_id"]
    if saved["first_capacity"] == "watch-mismatch":
        assert row == dict(refused=logical)
        return
    assert row["order"] == logical and row["response"] == digest(response)
    view = row["resources"]
    assert view["start_sequence"] == view["end_sequence"] == current["sequence"]
    assert view["generation"] == ref["auth_generation"] and view["epoch"] == 3
    assert view["assets"] == dict(BTC=dict(total=current["total"], available=current["free"], locked=current["locked"]))
    assert view["owner_free"] == {"example-paper": {"BTC": "0"}, "second-paper": {"BTC": "1"}}
    assert view["unreflected"] == [dict(order_id=logical, owner="example-paper", asset="BTC", worst="1",
                                        reflected=False)]
    assert view["conflict"] is None and not view["shortages"] and not view["stale_assets"]


def retained(db, saved):
    order, response, current = saved["watch"]
    assert balances(db, saved["watch_account"]) == current
    print("PASS outside BTC hold unchanged at STOP", saved["first_capacity"], order["logical_order_id"],
          current, digest(response), flush=True)


def verify_stopped_restarts(lane, db, control, saved, writers, cutoff, reader, feed, final,
                       launched, receipt, stream, marks, events, check_books):
    """Verify that a replacement keeps STOP and never retries the refused sale."""
    import json
    from contextlib import ExitStack
    from check_managed_paper_pause import PEERS, observe_paused_owner
    from check_prepared_paper_once import peers, until
    from check_shared_paper_resume import verify_sibling
    from check_strategy_paper import cli, save
    from paper_fee_confirmation import verify_confirmation
    from paper_fee_sale_restart import _account_only, _frozen
    from paper_first_fee import restart_owner
    from paper_pause_overlap import _check_gate
    from paper_pause_witness import prepare_witness
    from paper_resume_probe import market_images
    from paper_resume_trade import TradeFeed, check_fee_sibling_history

    frozen = _frozen(lane, saved, launched, receipt)
    case = saved["first_capacity"]
    entry = read(lane / "service-status.paper-registry.json")["entries"][final["strategy_id"]]
    interrupted = case in ("reader", "watch-worker")
    assert interrupted or case in ("watch-gap", "watch-short")
    if case == "watch-short":
        assert final["clean_completion"] and final["scoped_stop_command_id"] == "resume-current-stop"
        assert saved["watch"][2]["free"] == "0.99999999"
    if interrupted:
        assert not final["clean_completion"] and not final["cross_service_restore_allowed"]
        assert entry["stage"] == "RESUMING_PAUSE" and entry["resume_attempt"]["request"] == launched[1]
        assert entry["resume_verified"] == final["resume_verified"]
        proof = saved["path"]
        prior = read(proof.parent / "resume-3" / proof.name)
        assert prior == read(proof) and prior["service_epoch"] == 1
        assert entry["final_stop_proof_digest"] == prior["seal"] == saved["pause"]["proof_digest"]
        assert final["order_timeline"] == dict(entry["order_timeline"], resume_epoch=3,
                                               resume_writer=launched[1]["writer_instance_id"])
    frames = feed.frames.copy()
    if case == "watch-gap":
        assert json.loads(frames.pop())["U"] == feed.sale["u"] + 2
        assert json.loads(frames[-1]) == feed.sale
    elif case in ("reader", "watch-short"):
        assert json.loads(frames[-1]) == feed.sale
    else:
        assert case == "watch-worker"
        assert json.loads(frames[-1]) == feed.followup and feed.followup["U"] == feed.sale["u"] + 1
    assert market_images(lane)[-1]["seq"] == len(frames)
    assert events[-1]["type"] == "RESERVATION_RELEASED" and events[-1]["payload"]["reason"] == "PROVEN_NOT_SENT"
    logical = events[-1]["order_ref"]
    if case == "watch-short":
        assert logical == saved["watch"][0]["logical_order_id"]

    def stopped(epoch):
        status = control()
        assert status["restore_epoch"] == epoch and status["economic_restore_complete"]
        _check_gate(status, launched[1]["target_auth_generation"], saved)
        check_books(status, held=False, batch=True, partial=True, fee_confirmation=True)
        verify_sibling(control, saved)
        target, = [r for r in control("strategy-status")["strategies"] if r["strategy_id"] == final["strategy_id"]]
        assert target["stage"] == "STOPPED" and target["stopped"] and not target["active"]
        assert target["worker_pid"] is None and target["worker_session"] is None and not target["worker_ready"]
        assert target["clean_completion"] == final["clean_completion"]
        if interrupted:
            assert not target["cross_service_restore_allowed"]
            assert target["final_stop_proof_digest"] is None and target["final_stop_states"] is None
            assert target["pause"] == saved["pause"] and target["resume_verified"] == final["resume_verified"]
            assert target["scoped_stop_command_id"] == saved["pause"]["stop_command_id"]
            assert target["order_timeline"] == entry["order_timeline"]
        else:
            for key in ("scoped_stop_command_id", "final_stop_proof_digest", "order_timeline"):
                assert target[key] == final[key], key
        assert target["install_id"] == final["install_id"]
        return status

    for epoch in ((4,) if case == "watch-gap" else (4, 5)):
        config, statement = prepare_witness(lane, previous_cutoff=cutoff, expected_buys=3)
        cutoff = statement["cutoff_ns"]
        path = lane / f"service-{epoch}.json"
        save(path, config)
        save(lane / "reader.json", reader)

        with ExitStack() as stack:
            replacement = TradeFeed(lane, stack)
            stack.enter_context(peers(lane, PEERS, restart_owner(lane, saved, epoch), service_config=path))
            replacement.connect(stack)
            report = read(lane / "service-status.recovery.json")
            print("Stopped recovery", case, epoch, {k: report.get(k) for k in (
                "status", "reason", "error", "terminal_witnesses", "paper_zero_prefix_order",
                "paper_terminal_coverage", "witness_differences")}, flush=True)
            initial = stopped(epoch)
            assert initial["writer_instance_id"] not in writers
            writers.add(initial["writer_instance_id"])
            observe_paused_owner(lane, statement, initial)
            assert report["terminal_witnesses"] == 3 and report["paper_terminal_coverage"] is False
            assert report["paper_zero_prefix_order"] == logical
            assert report["verified_epoch_ends"] == [
                dict(epoch=e, sequence=n, event_id=events[n - 1]["event_id"]) for e, n in reversed(marks[-2:])]
            until(lambda: control()["live_durable_prefix"] == len(events) + 1, "new account observation")
            expected = _account_only(db, stream, epoch, marks, events, statement)
            verify_confirmation(saved, statement, expected[1], epoch)
            replacement.send(b"\n".join(frames) + b"\n")
            replacement.last_update = json.loads(frames[-1])["u"]
            quote = replacement.update(1, str(53 + epoch))
            until(lambda: control()["last_cut_sequence"] == len(frames) + 1, "new stopped book")
            until(lambda: market_images(lane)[-1]["seq"] == len(frames) + 1, "new SimVenue book")
            book = market_images(lane)[-1]
            assert book["trade_prefix"] == 4 and book["bids"][0] == dict(price="100.5", qty=quote["b"][0][1])
            current = stopped(epoch)
            assert current["writer_instance_id"] == initial["writer_instance_id"] and current["market"]["gap_events"] == 0
            assets = cli["native"]("myrmeon-control", "history", lane.resolve(), final["install_id"], "assets", "0", "10")
            assert assets["source"] == "journal" and assets["status"] == "HISTORICAL" and assets["mode"] == "PAPER"
            assert assets["durable_prefix"] == len(events) + 1
            assert assets["data"]["balances"] == [
                dict(asset="BTC", free="1", reserved="0"), dict(asset="USDT", free="198.899", reserved="0")]
            check_fee_sibling_history(lane, saved, len(events) + 1)
        assert _frozen(lane, saved, launched, receipt) == frozen
        assert _account_only(db, stream, epoch, marks, events, statement) == expected
        if case.startswith("watch-"):
            retained(db, saved)
        marks, events = expected
        frames.append(json.dumps(quote).encode("ascii"))
        print("PASS stopped replacement", case, marks, logical,
              "one statement, two intact books, zero decisions, sends or extra releases", flush=True)
