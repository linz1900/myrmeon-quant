"""Independent expectations for the shared two-IOC paused PAPER experiment."""
from dataclasses import dataclass
from decimal import Decimal


@dataclass(frozen=True)
class Purchases:
    target: str
    sibling: str
    reserved: str
    after_first: str
    after_terminal: str
    combined: str


def purchases(fee_confirmation=False, *, first_fee=False):
    # The three buys have the same limit and execution price. At these
    # quantities every principal and charge fits the native precision.
    rate = Decimal("0.001") if fee_confirmation else Decimal(0)
    cost = Decimal(101) * (1 + rate)
    assert not first_fee or fee_confirmation
    pending = Decimal("20.2") * rate if first_fee else Decimal(0)

    def cash(value):
        return format(value.normalize(), "f")

    return Purchases(cash(300 - cost), cash(200 - cost), cash(cost), cash(cost * Decimal("0.8")),
                     cash(cost * Decimal("0.6") + pending), cash(500 - 2 * cost))


def verify_confirmation(saved, statement, events, epoch):
    """Verify a first debit or a late confirmation of the original debit."""
    assert saved["fee_confirmation"] and epoch >= 2
    assert statement["balances"] == [dict(asset="BTC", free="2", locked="0"),
                                     dict(asset="USDT", free="297.798", locked="0")]
    if saved.get("first_fee"):
        from paper_first_fee import fact_from_trade, hold_from_events, verify_history
        from paper_pause_witness import _chain

        assert saved["interleaved"] and saved["observed_events"][1] == events[saved["pause"]["durable_prefix"] + 3]
        t3 = list(_chain(saved["tape"]))[2][0]
        fact = fact_from_trade(hold_from_events(events, t3), t3)
        verify_history(events, fact, statement, epoch)
        assert events[-1]["payload"]["witness"] == statement
        print("PASS one first fee debit across statements through epoch", epoch, "t3", fact["fee"],
              "USDT, account head", events[-1]["sequence"], flush=True)
        return
    charge, repeated = statement["settlements"]
    assert charge == repeated and charge["amount"] == "-0.0202" and charge["id"] == "late-fee-t3"
    original = saved["observed_events"][1]
    assert original["type"] == "FILL_APPLIED" and original["payload"]["report"]["kind"] == "FILLED"
    report = original["payload"]["report"]
    assert report["native_trade_id"] == charge["native_trade_id"] == "binance-spott3"
    assert charge["asset"] == report["fee_asset"] == "USDT" and report["fee"] == "0.0202"
    assert charge["at_ns"] == report["time"]["ticks_ns"] < statement["cutoff_ns"]
    assert charge["strategy"] == original["strategy_instance"] == "example-paper"
    assert all(report[k] == charge[k] for k in ("instrument", "venue_order_id", "client_order_id"))
    assert [e["stream_epoch"] for e in events if e["type"] == "RECOVERY_OBSERVED"] == [2, *range(2, epoch+1)]
    fee, = [e for e in events if e["type"] == "RECOVERY_OBSERVED"
            and e["payload"].get("disposition") == "ACCOUNT_SETTLEMENT"]
    assert fee["payload"]["settlement"] == charge and fee["stream_epoch"] == 2
    assert fee["sequence"] == saved["observed_events"][-1]["sequence"] + 1
    accounts = [e for e in events if e["type"] == "RECOVERY_OBSERVED"
                and e["payload"].get("disposition") == "ACCOUNT_DIFFERENCES"]
    assert [e["stream_epoch"] for e in accounts] == list(range(2, epoch+1))
    assert all(e["payload"]["witness"]["settlements"] == [charge, charge]
               and not e["payload"]["differences"] for e in accounts)
    assert accounts[-1]["payload"]["witness"] == statement and accounts[-1] == events[-1]
    assert accounts[-1]["sequence"] == fee["sequence"] + epoch - 1
    assert all(a["payload"]["witness"]["cutoff_ns"] < b["payload"]["witness"]["cutoff_ns"]
               for a, b in zip(accounts, accounts[1:]))
    print("PASS one fee confirmation across all statements", epoch, "fee event", fee["sequence"],
          "account head", accounts[-1]["sequence"], "t3", charge["amount"], "USDT", flush=True)


def confirmation_barrier(saved):
    """Bind both valid and disputed epoch-three witnesses to the same owner profile."""
    prefix = "shared-restored-3-overlap-" + saved["overlap_digest"]
    suffix = "-first-fee" if saved.get("first_fee") else ""
    assert not suffix or saved["interleaved"]
    if saved.get("builtin_snapshot"):
        assert saved["interleaved"]
        return prefix + "-snapshot-partial-fee-sibling" + suffix
    return prefix + "-fills-partial-fee" + ("-sibling" if saved.get("interleaved") else "") + suffix


def disputed_confirmation(lane, db, control, saved, prior, writers, config, statement, owner, fault):
    """Present a freshly pinned, economically balanced but invalid fee disclosure."""
    from contextlib import closing, ExitStack
    from hashlib import sha256

    from check_managed_paper_pause import PEERS
    from check_prepared_paper_once import peers
    from check_shared_paper_resume import scoped, verify_sibling
    from check_strategy_paper import read, save
    from clean_paper_restore import strategy
    from paper_pause_witness import _canonical
    from paper_resume_trade import TradeFeed

    epoch = saved["epoch"]
    first_fee = saved.get("first_fee", False)
    field = "paper_first_fees" if first_fee else "settlements"
    a, b = statement[field]
    identity = a["hold"] if first_fee else a
    assert a == b and identity["native_trade_id"] == "binance-spott3"
    if first_fee:
        assert statement["settlements"] == [] and a["fee"] == "0.0202"
    else:
        assert a["amount"] == "-0.0202"
    if fault == "conflict":
        assert epoch == 2
        rows = [a, dict(b, fee="0.0201") if first_fee else dict(b, amount="-0.0201")]
    elif fault == "missing":
        assert epoch == 3
        rows = []
    else:
        assert fault == "other-trade" and epoch == 3
        first, second = (e["payload"]["report"] for e in saved["observed_events"][:2])
        assert all(first[k] == second[k] for k in ("client_order_id", "venue_order_id", "qty", "price",
                                                   "fee_asset", "time"))
        assert first["native_trade_id"] == "binance-spott2" and second["native_trade_id"] == identity["native_trade_id"]
        if first_fee:
            assert first["fee"] == "0.0202" and second["fee"] == "0"
            rows = [dict(r, hold=dict(identity, native_trade_id=first["native_trade_id"])) for r in (a, b)]
        else:
            assert first["fee"] == second["fee"]
            rows = [dict(r, native_trade_id=first["native_trade_id"]) for r in (a, b)]
    failed = lane / f"fee-{fault}.json"
    raw = _canonical(dict(statement, **{field: rows})) + b"\n"
    with failed.open("xb") as out:
        out.write(raw)
    config["recovery"].update(account_witness=str(failed), account_witness_sha256=sha256(raw).hexdigest())
    path = lane / f"service-{epoch}.json"
    save(path, config)
    name = "shared-restored-2" if epoch == 2 else confirmation_barrier(saved)
    (lane / "fixture-cut").write_text(name, encoding="ascii")
    registry = lane / "service-status.paper-registry.json"
    original = read(registry)

    def journal():
        # A new writer may allocate an empty stream. Compare all rows, including
        # any beyond its head, and every nonempty stream's prefix and digest.
        with closing(db.cursor()) as cur:
            cur.execute("""
                SELECT stream_id, epoch, s.durable_prefix, s.durable_digest, e.sequence,
                       e.event_id, e.event_type, e.logical_run, e.auth_generation,
                       e.financial_revision, e.payload
                  FROM myrmeon_journal.journal_streams s
                  FULL JOIN myrmeon_journal.journal_events e USING (stream_id, epoch)
                 WHERE e.sequence IS NOT NULL OR s.durable_prefix > 0
                 ORDER BY stream_id, epoch, e.sequence
            """)
            return cur.fetchall()

    before = journal()
    assert [r[-1] for r in before] == prior["events"] and before
    with ExitStack() as stack:
        if epoch == 3:
            feed = TradeFeed(lane, stack)
        stack.enter_context(peers(lane, PEERS, owner, service_config=path))
        if epoch == 3:
            feed.connect(stack)
            feed.prime()
        report = read(lane / "service-status.recovery.json")
        assert report["status"] == "BLOCKED" and report["reason"] == "RESTORE_FAILED", report.get("reason")
        assert report["current_epoch"] == epoch and report["replay_through_epoch"] == epoch - 1
        assert report["error"].endswith("controlled PAPER fee confirmation history mismatch"), report["error"]
        assert "paper_settlement_witness" not in report
        status = control()
        assert status["restore_epoch"] == epoch and status["writer_instance_id"] not in writers
        assert not status["economic_restore_complete"] and status["gateway_stopped"] and status["gateway_sent"] == 0
        target = strategy(scoped(control, "example-paper"))
        assert not target["active"] and not target["worker_ready"] and target["worker_pid"] is None
        assert not target.get("resume_attempt") and not target.get("resume_verified")
        verify_sibling(control, saved)
        assert journal() == before
    assert journal() == before and failed.read_bytes() == raw
    assert (lane / "venue-tape.jsonl").read_bytes() == saved["tape"]
    assert not (saved["path"].parent / f"resume-{epoch}").exists()
    final = read(registry)
    assert all(final[k] == original[k] for k in ("used", "receipts"))
    print("PASS disputed fee", fault, "blocked epoch", epoch, report["error"], "prior heads", prior["marks"],
          "no Journal, tape, approval or receipt change, no Worker or send", flush=True)
