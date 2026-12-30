"""Join a controlled zero-fee t3 delivery to its first actual native quote charge.

Only the order and hold identity come from the Journal. The independent venue
tape supplies the amount and occurrence time. No balance is derived from Core.
"""
from hashlib import sha256
import json

from paper_pause_witness import _canonical, _chain, _fee_confirmation, _require


HOLD = "pending_quote_fee_v1"
POSTED = "PAPER_QUOTE_FEE_REPORTED_V1"


def _digest(value):
    return sha256(_canonical(value)).hexdigest()


def enabled(lane):
    marker = lane / "fixture-first-fee"
    _require(not marker.is_symlink(), "First-fee marker cannot be a link")
    if not marker.exists():
        _require(not (lane / "first-fee-hold.json").exists(), "Missing first-fee fixture marker")
        return False
    _require(marker.is_file() and marker.read_bytes() == b"" and (lane / "fixture-partial").is_file()
             and (lane / "fixture-fee-confirmation").is_file()
             and (lane / "fixture-sibling-pending").is_file()
             and (lane / "fixture-sibling-pending").read_bytes() == b"between",
             "First fee requires the marked interleaved partial fixture")
    return True


def fact_from_trade(hold, trade):
    _fee_confirmation(trade)  # Exact native execution, side, principal, fee asset and amount.
    _require(hold["schema"] == "myrmeon-paper-quote-hold/1" and hold["strategy"] == "example-paper"
             and hold["venue"] == "binance-spot" and hold["reserved"] == trade["fee"]
             and hold["asset"] == trade["fee_asset"] and all(hold[k] == trade[k] for k in (
                 "native_trade_id", "client_order_id", "venue_order_id", "instrument")),
             "First quote fee is not for the held execution")
    return dict(schema="myrmeon-paper-first-quote-fee/1", hold=hold, fact_id="first-fee-t3",
                fee=trade["fee"], at_ns=trade["at_ns"])


def hold_from_events(events, trade):
    """Reconstruct the single t3 hold from its SQL envelope and native tape row."""
    fill, = [row for row in events if HOLD in row["payload"]]
    payload, sequence = fill["payload"], fill["sequence"]
    report = payload["report"]
    assert events[sequence - 1] == fill and fill["type"] == "FILL_APPLIED" and fill["stream_epoch"] == 1
    assert fill["strategy_instance"] == "example-paper" and payload["fee"] == report["fee"] == "0"
    attempt = _digest(dict(schema="myrmeon-send-attempt/1", order=fill["order_ref"],
                           auth_generation=fill["auth_generation"], writer_attempt=0))
    assert fill["attempt_ref"] == attempt
    assert report["kind"] == "FILLED" and report["provenance"] == "sim-venue"
    assert report["time"] == dict(timeline=fill["logical_time"]["timeline"], ticks_ns=trade["at_ns"])
    assert all(report[key] == trade[key] for key in ("qty", "price", "gross_quote", "fee_asset"))
    assert payload["settlement"] == dict(cost_basis=trade["gross_quote"], realized_pnl="0",
                                        realized_entry_fee="0", fee="0", released_reservation="0",
                                        fee_status="PENDING_QUOTE_V1")
    scope = {k: report[k] for k in ("venue", "account", "instrument", "native_trade_id")}
    key = _digest(dict(scope, schema="myrmeon-native-fill/1"))
    assert key == fill["fill_ref"] == payload["fill_ref"]
    hold = dict(scope, schema="myrmeon-paper-quote-hold/1", fill_ref=key, fill_sequence=sequence,
                report_digest=_digest(report), logical_order_id=fill["order_ref"],
                client_order_id=report["client_order_id"], venue_order_id=report["venue_order_id"],
                strategy=fill["strategy_instance"], asset="USDT", reserved="0.0202")
    assert _canonical(payload[HOLD]) == _canonical(hold)
    terminal = events[sequence]
    assert terminal["type"] == "ORDER_TERMINAL" and terminal["sequence"] == sequence + 1
    assert all(terminal[k] == fill[k] for k in ("order_ref", "attempt_ref", "strategy_instance", "stream_epoch"))
    assert terminal["payload"] == dict(report=report, released="0", state="FILLED", product="SPOT", filled_qty="0.4")
    fact_from_trade(hold, trade)
    return hold


def save_hold(lane, events):
    """Pin the verified identity once before the first independent observation."""
    assert enabled(lane)
    trades = [trade for trade, _ in _chain((lane / "venue-tape.jsonl").read_bytes())]
    assert len(trades) == 4 and events[-1]["type"] == "ORDER_TERMINAL"
    hold = hold_from_events(events, trades[2])
    assert hold["fill_sequence"] + 3 == events[-1]["sequence"]
    assert events[-4]["payload"]["report"] == dict(json.loads((lane / "partial-held.json").read_bytes()), fee="0")
    with (lane / "first-fee-hold.json").open("xb") as target:
        target.write(_canonical(hold))
    return hold


def read_fact(lane, trade):
    raw = (lane / "first-fee-hold.json").read_bytes()
    hold = json.loads(raw)
    _require(raw == _canonical(hold), "Changed first-fee hold encoding")
    return fact_from_trade(hold, trade)


def verify_history(events, fact, statement, epoch):
    """One debit after t4, one wallet per start, no duplicate or corrective posting."""
    first = 1 if epoch == 1 else 2
    charge, *accounts = [e for e in events if e["type"] == "RECOVERY_OBSERVED"]
    hold = fact["hold"]
    original = events[hold["fill_sequence"] - 1]
    assert original["payload"][HOLD] == hold
    assert charge["payload"] == dict(disposition=POSTED, fact=fact, consumed=fact["fee"], released="0")
    assert charge["stream_epoch"] == first and charge["sequence"] == hold["fill_sequence"] + 4
    assert all(charge[k] == original[k] for k in ("order_ref", "attempt_ref", "fill_ref", "strategy_instance"))
    assert charge["logical_time"]["ticks_ns"] >= fact["at_ns"]
    t4 = events[charge["sequence"] - 2]
    assert t4["type"] == "ORDER_TERMINAL" and t4["payload"]["report"]["native_trade_id"] == "binance-spott4"
    assert charge["financial_revision"] == t4["financial_revision"] + 1
    assert [a["stream_epoch"] for a in accounts] == list(range(first, epoch + 1))
    previous = max(e["payload"]["report"]["time"]["ticks_ns"] for e in events[:t4["sequence"]]
                   if e["type"] == "FILL_APPLIED")
    for account in accounts:
        if account["stream_epoch"] <= 3:
            assert account["sequence"] == charge["sequence"] + account["stream_epoch"] - first + 1
        assert all(account[k] is None for k in ("order_ref", "attempt_ref", "fill_ref"))
        assert account["financial_revision"] == events[account["sequence"] - 2]["financial_revision"] + 1
        witness = account["payload"]["witness"]
        cutoff = witness["cutoff_ns"]
        assert type(cutoff) is int and previous < cutoff
        assert account["payload"] == dict(disposition="ACCOUNT_DIFFERENCES", differences=[], witness=witness)
        sold = any(e["type"] == "FILL_APPLIED" and e["payload"]["native_trade_id"] == "binance-spott5"
                   for e in events[:account["sequence"] - 1])
        expected = dict(schema="myrmeon-account-witness/1", risk_domain=original["domain_id"],
                        venue=hold["venue"], account=hold["account"], product="SPOT", cutoff_ns=cutoff,
                        coverage=dict(from_ns=0, through_ns=cutoff, complete=True), positions=[], settlements=[],
                        paper_first_fees=[fact, fact],
                        balances=[dict(asset="BTC", free="1" if sold else "2", locked="0"),
                                  dict(asset="USDT", free="398.1975" if sold else "297.798", locked="0")])
        assert _canonical(witness) == _canonical(expected)
        previous = cutoff
    assert accounts[-1]["payload"]["witness"] == statement


def check_cut(lane, db, control, saved, prior, case):
    """Interrupt real Journal transport or omit a companion terminal on a private copy."""
    from contextlib import closing
    from check_managed_paper_pause import PEERS
    from check_prepared_paper_once import peers, until
    from check_shared_paper_resume import scoped, verify_sibling
    from check_strategy_paper import read, save
    from clean_paper_restore import strategy
    from paper_pause_witness import prepare_witness
    from paper_inflight_journal import _snapshot

    assert enabled(lane) and case in ("debit-cut", "short-terminal", "wallet-only", "wrong-debit", "wrong-wallet")
    interrupted = case != "short-terminal"
    retry = case == "wallet-only"
    registry = lane / "service-status.paper-registry.json"
    original = read(registry)
    owner = saved["first_fee_owner"]
    writers = {saved["writer"]}
    cutoff = 0
    history = (lane / "venue-tape.jsonl.market-journal").read_bytes()

    def committed():
        with closing(db.cursor()) as cursor:
            cursor.execute("""
                SELECT stream_id, epoch, s.durable_prefix, s.durable_digest, e.sequence,
                       e.event_id, e.event_type, e.logical_run, e.auth_generation, e.financial_revision, e.payload
                  FROM myrmeon_journal.journal_streams s
                  FULL JOIN myrmeon_journal.journal_events e USING (stream_id, epoch)
                 WHERE e.sequence IS NOT NULL OR s.durable_prefix > 0
                 ORDER BY stream_id, epoch, e.sequence
            """)
            return cursor.fetchall()

    before = committed()
    assert [r[-1] for r in before] == prior["events"]
    for epoch in ((2, 3, 4) if interrupted else (2,)):
        config, statement = prepare_witness(lane, previous_cutoff=cutoff, expected_buys=3)
        cutoff = statement["cutoff_ns"]
        (lane / "fixture-cut").write_text(f"shared-restored-{epoch}", encoding="ascii")
        if case == "short-terminal":
            folder = lane / "short-terminal"
            folder.mkdir()
            source = folder / "venue-tape.jsonl"
            source.write_bytes(saved["tape"])
            records = [r for r, _ in _chain(history)]
            stop = max(i for i, row in enumerate(records) if row["kind"] == "TERMINAL")
            assert records[stop]["report"]["native_trade_id"] == "binance-spott4"
            reduced = b"".join(history.splitlines(keepends=True)[:stop])
            assert [r for r, _ in _chain(reduced)] == records[:stop]
            assert sum(r["kind"] == "TERMINAL" for r in records[:stop]) == 2
            (folder / "venue-tape.jsonl.market-journal").write_bytes(reduced)
            config["recovery"]["venue_tape"] = str(source)
        elif epoch == 2:
            (lane / "fixture-cut-after-fee").touch(exist_ok=False)
        path = lane / f"service-{epoch}.json"
        save(path, config)
        with peers(lane, PEERS, owner, service_config=path) as processes:
            if interrupted and epoch == 2:
                end = len(prior["events"]) + 1
                until(lambda: control()["live_durable_prefix"] >= end, "first debit on disk before wallet ACK")
            if retry and epoch >= 3:
                until(lambda: control()["economic_restore_complete"], "wallet-only recovery")
            status = control()
            assert status["restore_epoch"] == epoch and status["writer_instance_id"] not in writers
            writers.add(status["writer_instance_id"])
            assert status["economic_restore_complete"] is (retry and epoch >= 3)
            assert status["gateway_stopped"] and not status["gateway_sent"]
            target = strategy(scoped(control, "example-paper"))
            assert not target["active"] and not target["worker_ready"] and target["worker_pid"] is None
            assert not target.get("resume_verified") and not target.get("resume_attempt")
            verify_sibling(control, saved)
            report = read(lane / "service-status.recovery.json")
            assert "paper_settlement_witness" not in report
            if interrupted and epoch == 2:
                stream, heads, rows = _snapshot(db, 2)
                assert stream == prior["stream"] and rows[:-1] == prior["events"]
                assert heads == [*prior["marks"], [2, end]] and status["live_durable_prefix"] == end
                a, b = statement["paper_first_fees"]
                assert a == b and rows[-1]["type"] == "RECOVERY_OBSERVED"
                assert rows[-1]["payload"] == dict(disposition=POSTED, fact=a, consumed="0.0202", released="0")
                assert rows[-1]["fill_ref"] == a["hold"]["fill_ref"]
                processes["service"].kill()
                processes["service"].wait(timeout=8)
                before = committed()
                assert [r[-1] for r in before] == rows
                print("PASS killed owner with committed first debit and withheld wallet", heads, flush=True)
                if case in ("wallet-only", "wrong-debit", "wrong-wallet"):
                    pin = dict(schema="myrmeon-paper-wallet-only/1", original_statement=statement,
                               raw_sha256=config["recovery"]["account_witness_sha256"],
                               debit_event=rows[-2 if case == "wrong-debit" else -1]["event_id"])
                    if case == "wrong-wallet":
                        # Change only the cutoff. Preserve the fee, charge ID and internal digest consistency.
                        earlier = cutoff - 1
                        assert earlier > max(t["at_ns"] for t, _ in _chain(saved["tape"]))
                        old = dict(statement, cutoff_ns=earlier, coverage=dict(statement["coverage"], through_ns=earlier))
                        pin.update(original_statement=old, raw_sha256=sha256(_canonical(old) + b"\n").hexdigest())
                        assert pin["raw_sha256"] != config["recovery"]["account_witness_sha256"]
                    save(lane / "fixture-wallet-only.json", pin)
            elif retry:
                from check_shared_paper_settled import check_books
                check_books(status, held=False, batch=True, partial=True, fee_confirmation=True)
                assert status["send_control"] == "AWAITING_SEND_GRANT"
                assert target["stage"] == "PAUSED" and target["stopped"] and target["pause"] == saved["pause"]
                stream, heads, rows = _snapshot(db, epoch)
                assert stream == prior["stream"] and rows[:-1] == [r[-1] for r in before]
                assert len(rows) == end + epoch - 2 and status["live_durable_prefix"] == len(rows)
                assert rows[-1]["type"] == "RECOVERY_OBSERVED" and rows[-1]["stream_epoch"] == epoch
                assert rows[-1]["payload"] == dict(disposition="ACCOUNT_DIFFERENCES", differences=[], witness=statement)
                assert all(rows[-1][k] is None for k in ("strategy_instance", "order_ref", "attempt_ref", "fill_ref"))
                assert sum(row["payload"].get("disposition") == POSTED for row in rows) == 1
                assert rows[end - 1]["event_id"] == pin["debit_event"]
                assert statement["paper_first_fees"] == pin["original_statement"]["paper_first_fees"]
                assert statement["balances"] == pin["original_statement"]["balances"]
                before = committed()
                assert [r[-1] for r in before] == rows
                if epoch == 3:
                    from paper_resume_probe import resume_requests
                    request, approvals = resume_requests(lane, saved, status, prior_mismatch=True)
                    args = request("wallet-only-refusal", settlement_digest=pin["debit_event"])
                    worker = args[args.index("--approval") + 1]
                    gateway = args[1]["gateway_approval_ref"]
                    assert [a["approval_ref"] for a in approvals["approvals"][-2:]] == [worker, gateway]
                    scoped_target = scoped(control, "example-paper")
                    denied = scoped_target(*args)
                    assert denied["status"] == "REJECTED" and denied["reason"] == "RESUME_SETTLEMENT_WITNESS_CHANGED", denied
                    assert scoped_target(*args) == denied
                    assert read(lane / "approvals.json") == approvals
                    updated = read(registry)
                    assert updated["used"] == original["used"]
                    assert all(sha256(ref.encode()).hexdigest() not in updated["used"] for ref in (worker, gateway))
                    assert updated["entries"] == original["entries"]
                    assert not strategy(scoped_target)["active"] and not control()["gateway_sent"]
                    original = updated
                    print("PASS wallet-only pair rejected twice, both unused", denied["reason"], flush=True)
                print("PASS wallet only", epoch, heads, "one debit total, fresh wallet, no grant, Worker or send", flush=True)
            else:
                assert report["status"] == "BLOCKED" and report["reason"] == "RESTORE_FAILED", report
                assert report["error"].endswith("controlled PAPER fee confirmation history mismatch"), report["error"]
                assert committed() == before
                print("PASS", case, "blocked epoch", epoch, "durable rows", len(before),
                      "no additional fee, wallet, approval, Worker or send", flush=True)
        assert committed() == before
        assert (lane / "venue-tape.jsonl").read_bytes() == saved["tape"]
        assert read(registry) == original
        assert not (saved["path"].parent / f"resume-{epoch}").exists()


def restart_owner(lane, saved, epoch):
    if not saved.get("first_fee"):
        return None
    assert epoch in (4, 5) and enabled(lane)
    (lane / "fixture-cut").write_text(f"shared-restored-{epoch}", encoding="ascii")
    return saved["first_fee_owner"]
