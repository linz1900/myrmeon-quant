"""Verify the first posting of a stopped allocation between two target executions."""
from check_prepared_paper_once import marker, until
from check_shared_paper_inflight import stop_worker
from check_shared_paper_resume import verify_sibling
from check_strategy_paper import cli, read
from paper_first_fee import HOLD, enabled
from paper_inflight_journal import _snapshot
from paper_pause_witness import _chain


def stop_before_posting(lane, db, control, other):
    from check_paper_sibling_pending import check_books, check_purchase

    report = marker(lane, "sibling-held")
    (trade, _), = _chain((lane / "venue-tape.jsonl").read_bytes())

    def durable():
        if not control()["live_durable_prefix"]:
            return None
        _, _, rows = _snapshot(db, 1)
        return rows if any(e["type"] == "ORDER_ACKNOWLEDGED" for e in rows) else None

    prefix = until(durable, "durable sibling ACK before target installation")
    check_purchase(prefix, report, trade, None)
    files = stop_worker(lane, control, other, fee_confirmation=True, pending_sibling=True)
    check_books(control(), False)
    _, _, stopped = _snapshot(db, 1)
    assert stopped[:len(prefix)] == prefix
    check_purchase(stopped, report, trade, None)
    assert not (lane / "sibling-waiting.json").exists()
    print("PASS durable sibling ACK before STOP, no posting before target installation", len(prefix), len(stopped),
          flush=True)
    return files, stopped


def release_between(lane, db, control, anchor, saved):
    """Keep t3 held until the real t1 report and its terminal are both durable."""
    first, second, _ = read(lane / "fill-pair.json")
    assert enabled(lane) == saved.get("first_fee", False)
    sibling = marker(lane, "sibling-waiting")
    assert sibling == read(lane / "sibling-held.json")
    assert not (lane / "partial-held.json").exists()
    assert (lane / "fixture-repeat-reports").is_file()
    if saved.get("builtin_snapshot"):
        assert "fill_policy" not in saved and (lane / "fixture-builtin-snapshot").is_file()
    else:
        assert saved["fill_policy"]["repeat_reports"]
    prefix = saved["pause"]["durable_prefix"]
    received = marker(lane, "reports-received")
    assert len(received) == 2 and received[0] == received[1]
    seq = prefix + 1
    until(lambda: control()["live_durable_prefix"] >= seq, "t2 before t1")
    stream, heads, rows = _snapshot(db, 1)
    assert stream == anchor["stream"] and heads == [[1, seq]] and rows[:-1] == anchor["events"]
    fill = rows[-1]
    ledger = received[0]["ledger"]
    assert len(bytes.fromhex(ledger)) == 32 and ledger != saved["pause"]["ledger_digest"]
    assert received[0] == dict(report=cli["_desk_digest"](first), sequence=seq, ledger=ledger,
                               event_id=fill["event_id"], revision=fill["financial_revision"])
    assert fill["type"] == "FILL_APPLIED" and fill["order_ref"] == anchor["orders"][0]
    assert fill["payload"]["report"] == first and fill["payload"]["settlement"]["cost_basis"] == "20.2"

    def check(committed):
        def balance(free, reserved="0"):
            return dict(free=free, reserved=reserved, due="0")

        status = control()
        assert status["live_durable_prefix"] == seq + 2 * committed
        assert status["gateway_sent"] == 3 and status["fills"] == 1 + committed
        assert status["open_orders"] == 3 - committed
        assert status["fixture_books"] == {
            "example-paper": dict(BTC=balance("0.2"), USDT=balance("198.899", "80.8808")),
            "second-paper": dict(BTC=balance("1" if committed else "0"),
                                 USDT=balance("98.899", "0" if committed else "101.101")),
        }, status["fixture_books"]
        book = status["responsibilities"]
        assert not book["settlement_pending"]
        assert book["reserved"] == [dict(asset="USDT", amount="80.8808" if committed else "181.9818")]
        assert book["positions"] == [dict(asset="BTC", quantity="1.2" if committed else "0.2")]
        assert (lane / "venue-tape.jsonl").read_bytes() == saved["tape"]
        assert not (lane / "overlap-selected.json").exists()
        verify_sibling(control, saved)
        return status["fixture_books"]

    books = check(False)
    print("PASS t2 and its exact retry at one head before t1", seq, books, flush=True)
    (lane / "fixture-release-sibling").touch(exist_ok=False)
    assert marker(lane, "partial-held") == second
    until(lambda: control()["live_durable_prefix"] >= seq + 2, "t1 and terminal before t3")
    name, heads, after = _snapshot(db, 1)
    assert name == stream and heads == [[1, seq + 2]] and after[:-2] == rows
    assert [e["type"] for e in after[-2:]] == ["FILL_APPLIED", "ORDER_TERMINAL"]
    assert all(e["order_ref"] == anchor["sibling_order"] and e["strategy_instance"] == "second-paper"
               and e["payload"]["report"] == sibling for e in after[-2:])
    assert after[-2]["fill_ref"] != fill["fill_ref"]
    print("PASS sibling first posted between partial fills", seq + 2, check(True), flush=True)
    (lane / "fixture-release-rest").touch(exist_ok=False)
    return after


def first_terminal(db, anchor, after, end):
    stream, heads, rows = _snapshot(db, 1)
    assert stream == anchor["stream"] and heads == [[1, end]] and rows[:-2] == after
    assert [row["type"] for row in rows[-2:]] == ["FILL_APPLIED", "ORDER_TERMINAL"]
    assert all(e["order_ref"] == anchor["orders"][0] for e in rows[-2:])
    assert rows[-2]["payload"]["report"]["native_trade_id"] == "binance-spott3"
    if HOLD in rows[-2]["payload"]:
        assert rows[-2]["payload"]["report"]["fee"] == "0"
        assert rows[-1]["payload"]["report"] == rows[-2]["payload"]["report"]
    return dict(stream=stream, marks=heads, events=rows)
