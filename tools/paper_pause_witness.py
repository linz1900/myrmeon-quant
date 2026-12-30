"""Independent customer statement for the disposable paper-spot pause fixture.

Read a quiescent tape between owners or at the uninterrupted delivery barrier.
This fixture starts with 500
USDT and zero BTC and expects one fully filled, zero-fee BUY by default.
The shared fixture requests two or three distinct purchases and optionally one resumed sale.
The marked partial-fill fixture charges 10 bps in quote currency and confirms
the already paid fee on the first target order's final trade twice. With the
first-fee marker the same native tape instead supplies a first charge against
the explicitly held execution. The separate
solo STOP probe covers only t1, with the original fee and no confirmation.
The concurrent refusal case requires an existing empty tape and a matching
market journal with real market data and no terminal. It cannot infer an
empty history from an absent file.
Only the harness can establish which Worker submitted each order. There are no
deposits, withdrawals or other settlement sources. SimVenue liquidity belongs
to the counterparty. Neither Core nor Journal output supplies customer balances.
The two local digest chains check integrity within this controlled experiment.
They cannot authenticate a remote account or prove freshness after restart.
"""
from decimal import Decimal
from hashlib import sha256
import json
from pathlib import Path
import time


_ZERO = "0" * 64
_MODEL = "myrmeon-sim-continuous-depth/1"
_OPENING = {"BTC": "0", "USDT": "500"}


def _canonical(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False,
                      allow_nan=False).encode("utf-8")


def _require(condition, message):
    if not condition:
        raise ValueError(message)


def _chain(data):
    """Check the complete DurableLog chain, including the genesis link."""
    previous = _ZERO
    for sequence, line in enumerate(data.splitlines(), 1):
        row = json.loads(line)
        body = dict(sequence=sequence, prev=previous, payload=row["payload"])
        previous = sha256(_canonical(body)).hexdigest()
        _require(line == _canonical(dict(body, digest=previous)),
                 f"Invalid SimVenue chain at record {sequence}")
        yield row["payload"], previous


def _order_fills(fills, order_count, partial):
    """Partition chained trades by expected order ordinal, never by an observed ID."""
    _require(len(fills) == order_count + int(partial), "Unexpected simulated trade count")
    groups = [[fill] for fill in fills]
    if partial:
        groups[1:3] = [fills[1:3]]
    for key in ("client_order_id", "venue_order_id", "native_trade_id"):
        ids = [trade[key] for trade, _ in fills]
        distinct = len(fills) if key == "native_trade_id" else order_count
        _require(all(isinstance(value, str) and value.strip() for value in ids)
                 and len(set(ids)) == distinct, f"Missing or reused {key}")
        if partial and key != "native_trade_id":
            _require(ids[1] == ids[2], f"Partial fills disagree on {key}")
    return groups


def _quote_fee(gross, fee_confirmation):
    return str(Decimal(gross) / 1000) if fee_confirmation else "0"


def _buy_hold(gross, fee_confirmation):
    return str(Decimal(gross) + Decimal(_quote_fee(gross, fee_confirmation)))


def _fee_confirmation(trade):
    _require(trade["native_trade_id"] == "binance-spott3" and trade["fee_asset"] == "USDT"
             and trade["fee"] == "0.0202" and trade["instrument"] == "BTCUSDT"
             and trade["side"] == "BUY" and trade["qty"] == "0.2" and trade["gross_quote"] == "20.2",
             "Expected the final native half of the first target order")
    return dict(kind="TRADE_FEE", id="late-fee-t3", asset="USDT", amount="-0.0202",
                strategy="example-paper", **{key: trade[key] for key in (
                    "at_ns", "instrument", "client_order_id", "venue_order_id", "native_trade_id")})


def _settled_trades(trades, history, scope, timeline, expected_buys, resumed_sale, *, partial=False,
                    fee_confirmation=False, stopped_sibling=False, half_buy=False):
    if expected_buys == 0:
        _require(not (partial or fee_confirmation or stopped_sibling or resumed_sale) and trades == b"",
                 "Expected a complete empty trade tape after two refusals")
    else:
        _require(trades.endswith(b"\n"), "Incomplete SimVenue log record")
    _require(history.endswith(b"\n"), "Incomplete SimVenue log record")
    fills = list(_chain(trades))
    if stopped_sibling:
        _require(fee_confirmation and not partial and expected_buys == 1 and not resumed_sale,
                 "The standalone STOP witness only covers the first fee-bearing purchase")
    if fee_confirmation:
        _require((partial or stopped_sibling) and [t["native_trade_id"] for t, _ in fills] == [
            f"binance-spott{i}" for i in range(1, len(fills) + 1)], "Unexpected fee fixture trade IDs")
    quantities = ("1", "0.4", "0.6") if expected_buys == 3 else ("1",) * expected_buys
    if half_buy:
        _require(expected_buys == 2 and not (partial or fee_confirmation or resumed_sale or stopped_sibling),
                 "Expected a full first purchase and a separate half-unit purchase")
        quantities = ("1", "0.5")
    if partial:
        _require(expected_buys == 3, "Partial fills require the two-target batch")
        quantities = ("1", "0.2", "0.2", "0.6")
    expected = [("BUY", qty, "101") for qty in quantities]
    if resumed_sale:
        expected.append(("SELL", "1", "100.5"))
    _require(len(fills) == len(expected), f"Expected exactly {len(expected)} simulated trades")
    for (trade, _), (side, qty, price) in zip(fills, expected, strict=True):
        gross = str(Decimal(qty) * Decimal(price))
        fee = _quote_fee(gross, fee_confirmation)
        _require(trade["liquidity_model"] == _MODEL and trade["instrument"] == scope["instrument"]
                 and type(trade["at_ns"]) is int and "claim_position_v1" not in trade
                 and trade["side"] == side and trade["qty"] == qty and trade["price"] == price
                 and trade["gross_quote"] == gross and trade["fee"] == fee and trade["fee_asset"] == "USDT",
                 f"Expected {side} of {qty} BTC at {price} with {fee} USDT fee")
    groups = _order_fills(fills, expected_buys + int(resumed_sale), partial)

    records = _chain(history)
    header, _ = next(records, (None, None))
    _require(header is not None and type(header["trade_prefix"]) is int
             and header == dict(scope, kind="BASELINE", model=_MODEL, trade_prefix=0, trade_digest=_ZERO),
             "Missing or mismatched market baseline")
    filled = closed = 0
    market_seen = False
    for row, _ in records:
        # SimVenue appends the terminal before reading another market frame.
        terminal = row["kind"] == "TERMINAL"
        prefix = filled
        if terminal:
            _require(closed < len(groups), "Unexpected extra simulated terminal")
            group = groups[closed]
            prefix += len(group)
        _require(type(row["trade_prefix"]) is int and row["trade_prefix"] == prefix <= len(expected)
                 and row["trade_digest"] == (fills[prefix - 1][1] if prefix else _ZERO),
                 "Market journal does not anchor the trade tape")
        if row["kind"] == "MARKET":
            _require(row["instrument"] == scope["instrument"], "Unexpected market instrument")
            market_seen = True
            continue
        _require(terminal and market_seen, "Expected a simulated terminal after market data")
        trade, _ = group[-1]
        cumulative = sum(Decimal(item["qty"]) for item, _ in group)
        _require(row["product"] == scope["product"]
                 and row["cumulative_qty"] == str(cumulative), "Unexpected simulated order history")
        report = row["report"]
        _require(report["schema"] == "myrmeon-venue-report/1" and report["kind"] == "FILLED"
                 and report["venue"] == scope["venue"] and report["account"] == scope["account"]
                 and report.get("side", trade["side"]) == trade["side"]
                 and report.get("provenance", "sim-venue") == "sim-venue"
                 and type(report["time"]["ticks_ns"]) is int
                 and report["time"] == dict(timeline=timeline, ticks_ns=trade["at_ns"])
                 and "claim_position_v1" not in report
                 and all(report[k] == trade[k] for k in (
                     "instrument", "client_order_id", "venue_order_id", "native_trade_id",
                     "qty", "price", "gross_quote", "fee", "fee_asset")),
                 "Terminal report conflicts with the venue trade")
        filled = prefix
        closed += 1
    _require(market_seen, "Missing simulated market observation")
    _require(filled == len(expected), "Missing simulated FILLED terminal")
    return [trade for trade, _ in fills]


def prepare_witness(lane, *, previous_cutoff=0, expected_buys=1, resumed_sale=False,
                    stopped_sibling=False, half_buy=False) -> tuple[dict, dict]:
    """Return a replacement Service config and statement. Only the new witness is written."""
    from paper_first_fee import enabled, read_fact

    _require(type(expected_buys) is int and expected_buys in (0, 1, 2, 3), "Unexpected purchase count")
    if expected_buys == 0:
        _require((Path(lane) / "fixture-pair-watch").is_file(), "Zero buys require the paired writer fixture")
    _require(type(resumed_sale) is bool and (not resumed_sale or expected_buys in (2, 3)),
             "A resumed sale requires a shared PAPER witness and a boolean flag")
    lane = Path(lane).resolve(strict=True)
    service = json.loads((lane / "service.json").read_bytes())
    control = json.loads((lane / "control.json").read_bytes())
    venue = json.loads((lane / "venue.json").read_bytes())
    recovery = service["recovery"]
    domain = service["domain"]
    fee_confirmation = (lane / "fixture-fee-confirmation").is_file()
    partial = (lane / "fixture-partial").is_file()
    first_fee = enabled(lane)
    if first_fee:
        _require(expected_buys == 3 and not stopped_sibling, "Expected the complete interleaved purchase batch")
    if stopped_sibling:
        _require(stopped_sibling is True and fee_confirmation and partial and expected_buys == 1
                 and not resumed_sale and (lane / "fixture-sibling-pending").is_file()
                 and (lane / "fixture-sibling-pending").read_bytes() == b"solo",
                 "Expected the standalone pending sibling fixture")
    if fee_confirmation:
        _require(all(cfg.get("spot_fees", {"basis": "QUOTE"}) == {"basis": "QUOTE"}
                     for cfg in (service, domain, venue)), "Expected quote-funded Spot fees")
    tape = lane / "venue-tape.jsonl"
    companion = tape.with_name(tape.name + ".market-journal")
    scope = dict(venue="binance-spot", product="SPOT", instrument="BTCUSDT", account=venue["account"])
    _require(service["mode"] == control["mode"] == "PAPER" and recovery["ordinary_paper_restart"] is True
             and control["timeline"] == service["timeline"] == venue["timeline"]
             and control["control_addr"] == service["bind"] and "adapter" not in service["venue"]
             and service["venue"]["addr"] == venue["bind"] and venue["bind"].startswith("127.0.0.1:")
             and all(domain[k] == venue[k] == v for k, v in scope.items())
             and service["base"] == venue["base"] == "BTC" and service["quote"] == venue["quote"] == "USDT"
             and not service.get("inventory") and not domain.get("spot_instruments")
             and Path(recovery["venue_tape"]) == Path(venue["tape_path"]) == tape
             and service["balances"] == _OPENING and service["fee_bps"] == venue["fee_bps"] == (10 if fee_confirmation else 0),
             "Expected the prepared loopback PAPER Spot fixture")
    _require(not any(k.startswith("account_witness") for k in recovery),
             "Cannot replace an existing witness configuration")

    history, trades = companion.read_bytes(), tape.read_bytes()
    fills = _settled_trades(trades, history, scope, venue["timeline"], expected_buys, resumed_sale,
                            partial=partial and not stopped_sibling, fee_confirmation=fee_confirmation,
                            stopped_sibling=stopped_sibling, half_buy=half_buy)
    cutoff = time.time_ns()
    _require(all(0 < trade["at_ns"] <= cutoff for trade in fills)
             and 0 <= previous_cutoff < cutoff,
             "Venue observation time does not cover the trade or advance the prior cut")
    _require(trades == tape.read_bytes() and history == companion.read_bytes(),
             "SimVenue evidence changed during observation")
    btc, usdt = Decimal(_OPENING["BTC"]), Decimal(_OPENING["USDT"])
    for trade in fills:
        direction = 1 if trade["side"] == "BUY" else -1
        btc += direction * Decimal(trade["qty"])
        usdt -= direction * Decimal(trade["gross_quote"]) + Decimal(trade["fee"])
    # The native fee has already reduced cash. Both rows attest to one charge.
    settlements = []
    if fee_confirmation and not stopped_sibling and not first_fee:
        fee = _fee_confirmation(fills[2])
        settlements = [fee, fee.copy()]
    statement = dict(schema="myrmeon-account-witness/1", risk_domain=domain["risk_domain"],
                     venue=scope["venue"], account=scope["account"], product=scope["product"],
                     cutoff_ns=cutoff, coverage=dict(from_ns=0, through_ns=cutoff, complete=True),
                     balances=[dict(asset="BTC", free=str(btc.normalize()), locked="0"),
                               dict(asset="USDT", free=format(usdt.normalize(), "f"), locked="0")],
                     positions=[], settlements=settlements)
    if first_fee:
        fact = read_fact(lane, fills[2])
        _require(fact["hold"]["account"] == scope["account"], "Unexpected first-fee account")
        statement["paper_first_fees"] = [fact, fact.copy()]
    path = lane / f"pause-account-{cutoff}.json"
    raw = _canonical(statement) + b"\n"
    with path.open("xb") as stream:
        stream.write(raw)
    # The raw pin covers the newline. Recovery approvals use the canonical statement digest.
    recovery.update(account_witness=str(path), account_witness_digest_format="RAW_BYTES_V1",
                    account_witness_sha256=sha256(raw).hexdigest())
    return service, statement
