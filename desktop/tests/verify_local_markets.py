"""Exercise the private bridge and shared SDK with a simulated Replay process."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
from unittest.mock import patch

SOURCE = Path(__file__).resolve().parents[2]
sys.path[:0] = [str(SOURCE / "mcp"), str(SOURCE / "desktop/bridge")]


def digest(data):
    return hashlib.sha256(data).hexdigest()


def check(bridge, program, data):
    def call(**params):
        return bridge.handle(json.dumps({"id": 1, "method": "research.local_markets", "params": params}))

    def rejected(code, **params):
        assert call(**params) == {"id": 1, "ok": False, "error": {"code": code, "detail": ""}}

    with patch.object(bridge, "researcher", side_effect=AssertionError("unexpected account client")), \
            patch("subprocess.run") as replay:
        rejected("LOCAL_MARKETS_NOT_CONFIGURED")
        os.environ["MYRMEON_DATA_ROOT"] = str(data)
        rejected("LOCAL_MARKETS_UNAVAILABLE")
        sdk = program / "tools/research/myrmeon_markets.py"
        sdk.parent.mkdir(parents=True)
        sdk.write_bytes((SOURCE / "tools/research/myrmeon_markets.py").read_bytes())
        rejected("LOCAL_MARKETS_NOT_CONFIGURED")
        for field in ("paper", "scope", "program_root", "data_root", "operation", "market_id"):
            rejected("PARAMS_INVALID", **{field: "override"})
        for pin in (None, 1, "a" * 63, "A" * 64, "0" * 64 + "\n"):
            rejected("PARAMS_INVALID", expected_sha256=pin)
        replay.assert_not_called()

        exe = program / "bin" / ("myrmeon-replay.exe" if os.name == "nt" else "myrmeon-replay")
        exe.parent.mkdir()
        exe.touch()
        catalog = data / "markets/local-catalog.json"
        catalog.parent.mkdir(parents=True)
        funding = dict(quote="USD", funds=[dict(asset="USD", amount="100")])
        raw = json.dumps(dict(schema="local-market-catalog/1", markets=[
            dict(id="local", simulation=dict(account=funding))])).encode()
        catalog.write_bytes(raw)
        available = dict(supported=True, configured=True, authorized=True, ready=True, reason="READY")
        live = dict(supported=False, configured=False, authorized=False, ready=False, reason="LOCAL_ONLY")
        entry = dict(id="local", venue="demo", listing="one", native=None, base="BTC", quote="USD",
                     model="SPOT", revision="1", status="FRESH", as_of_ns="1700000000123456789",
                     terms_sha256="b" * 64,
                     operations=dict(OBSERVE=available, BACKTEST=available, PAPER=available, LIVE=live))
        reply = dict(schema="local-market-capabilities/1", scope="PAPER", catalog_sha256=digest(raw),
                     markets=[entry])
        pin = digest(json.dumps(reply, sort_keys=True, separators=(",", ":")).encode())
        reply["capabilities_sha256"] = pin
        replay.return_value = subprocess.CompletedProcess([], 0, json.dumps(reply).encode(), b"")
        for expected in (None, pin):
            assert (call(expected_sha256=expected) if expected else call()) == {"id": 1, "ok": True, "result": reply}
            assert replay.call_args.args[0] == [exe, "--local-market-capabilities", digest(raw), "PAPER"] + (
                [expected] if expected else [])
            assert replay.call_args.kwargs["input"] == raw
        rejected("LOCAL_MARKETS_STALE", expected_sha256="0" * 64)
        replay.return_value = subprocess.CompletedProcess([], 1, b"", b"LOCAL_MARKETS_INVALID")
        rejected("LOCAL_MARKETS_INVALID")
        check_studies(bridge, replay, exe, raw, entry, catalog)
        catalog.write_bytes(raw)
        assert list(catalog.parent.iterdir()) == [catalog] and catalog.read_bytes() == raw


def check_studies(bridge, replay, exe, raw, entry, catalog):
    def call(params):
        return bridge.handle(json.dumps(dict(id=2, method="research.local_study", params=params)))

    def failed(code):
        return dict(id=2, ok=False, error=dict(code=code, detail=""))

    def response(body):
        return subprocess.CompletedProcess([], 0, json.dumps(body).encode(), b"")

    def capabilities(market):
        version = 2 if "data_source" in market else 1
        body = dict(schema=f"local-market-capabilities/{version}", scope="PAPER", catalog_sha256=digest(raw),
                    markets=[market])
        pin = digest(json.dumps(body, sort_keys=True, separators=(",", ":")).encode())
        return pin, response(dict(body, capabilities_sha256=pin))

    cash = dict(entry, model="cash-spot/1", native="BTC-USD")
    restricted = dict(entry["operations"]["OBSERVE"], ready=False, reason="STALE")
    dated = dict(entry, base="RED", model="cash-fx/1", name="Demo", data_source="local-feed",
                 provider="synthetic")
    def sha(value):
        return digest(json.dumps(value, sort_keys=True, separators=(",", ":")).encode())

    at = int(entry["as_of_ns"])
    terms = dict(venue="demo", listing="one", native="BTC-USD", model="cash-spot/1", base="BTC",
                 quote="USD", from_ns=0, until_ns=at + 1, available_ns=0)
    session_terms = dict(venue="demo", listing="one", model="cash-fx/1", base="RED", quote="USD")
    cash["terms_sha256"], dated["terms_sha256"] = sha(terms), sha(session_terms)
    depth_ref = dict(schema="local-depth-inspection/1", listings=[terms], as_of_ns=at,
                     binding=dict(venue="demo", instrument="one"), rows=[dict(native="BTC-USD")])
    session_ref = dict(schema="local-session-inspection/1", terms=session_terms, as_of_ns=at,
                       rows=[dict(visible_ns=at)])
    profile = dict(json.loads(raw)["markets"][0]["simulation"], source={}, model="levels-ioc/1", bindings=[])
    cash_pin = sha(dict(profile, schema="local-cash-run/3", mode="BACKTEST", listings=[terms],
                        rows=depth_ref["rows"], as_of_ns=at))
    dated_pin = sha(dict(profile, schema="local-covered-program/2", account=dict(profile["account"], mode="BACKTEST"),
                         events=[dict(type="BOOK", visible_ns=at)]))
    params = dict(market_id="local", operation="OBSERVE", expected_sha256=capabilities(cash)[0])
    replay.reset_mock()
    for key in params:
        assert call({k: v for k, v in params.items() if k != key}) == failed("PARAMS_INVALID")
    for field in ("path", "paper", "scope", "program_root", "data_root", "order", "strategy", "params"):
        assert call(dict(params, **{field: "override"})) == failed("PARAMS_INVALID")
    for key, values in (("operation", ("PAPER", "LIVE", "LIVE_CONTROLLED", "SELL", "", None, [])),
                        ("expected_sha256", (None, 1, "A" * 64, "0" * 65, "abc")),
                        ("market_id", (None, "../x", "a/../x", "C:/x", "bin\\x", "x" * 129, "--x"))):
        for value in values:
            assert call(dict(params, **{key: value})) == failed("PARAMS_INVALID")
    replay.assert_not_called()

    def run(market, op, result, expected):
        nonlocal raw
        ref = depth_ref if market is cash else session_ref
        raw = json.dumps(dict(schema="local-market-catalog/1", markets=[
            dict(id="local", reference=ref, simulation=profile)])).encode()
        catalog.write_bytes(raw)
        pin, discovery = capabilities(market)
        replay.reset_mock()
        replay.side_effect = [discovery, result]
        request = dict(params, expected_sha256=pin, operation=op)
        actual = call(request)
        assert actual == expected, (op, market["id"], actual.get("error"))
        assert [c.args[0] for c in replay.call_args_list] == [
            [exe, "--local-market-capabilities", digest(raw), "PAPER", pin],
            [exe, "--run-local-market", digest(raw), "PAPER", pin, "local", op]]
        assert all(c.kwargs["input"] == raw for c in replay.call_args_list)

    # A stale selection and a self-inconsistent native projection are
    # separate failures. Both must stop before the second native invocation.
    ops = cash["operations"]
    stale_market = dict(cash, status="STALE", operations=dict(
        ops, OBSERVE=restricted, BACKTEST=restricted, PAPER=restricted))
    for market, error in [
        (dict(cash, id="other"), "LOCAL_MARKETS_INVALID"),
        (stale_market, "LOCAL_MARKETS_INVALID"),
        (dict(cash, status="STALE"), "LOCAL_MARKETS_UNAVAILABLE"),
        (dict(cash, operations=dict(ops, OBSERVE=restricted)), "LOCAL_MARKETS_UNAVAILABLE"),
        (dict(cash, operations=dict(ops, PAPER=restricted)), "LOCAL_MARKETS_UNAVAILABLE"),
        (dict(cash, operations=dict(ops, LIVE=dict(ops["LIVE"], reason="READY"))), "LOCAL_MARKETS_UNAVAILABLE"),
        (dict(cash, terms_sha256="missing"), "LOCAL_MARKETS_UNAVAILABLE"),
    ]:
        pin, discovery = capabilities(market)
        replay.reset_mock()
        replay.side_effect = [discovery]
        assert call(dict(params, expected_sha256=pin)) == failed(error)
        assert replay.call_count == 1
    replay.reset_mock()
    replay.side_effect = [capabilities(cash)[1]]
    assert call(dict(params, expected_sha256="0" * 64)) == failed("LOCAL_MARKETS_STALE")
    assert replay.call_count == 1
    stale = subprocess.CompletedProcess([], 1, b"", b"LOCAL_MARKETS_STALE")
    run(cash, "OBSERVE", stale, failed("LOCAL_MARKETS_STALE"))

    common = dict(market_id="local", quote="USD", status="FRESH", operation="OBSERVE", samples=1,
                  spread=None, ema_fast=None, ema_slow=None, trades=None, fees=None, equity=None,
                  pnl=None, pending=None)

    def success(**values):
        return dict(id=2, ok=True, result={**common, **values})

    obs = dict(schema="local-depth-observation/1", rules_digest=cash["terms_sha256"], as_of_ns=at,
               input_sha256=sha(depth_ref), effective_operations=["OBSERVE"], binding=dict(venue="demo", instrument="one"),
               terms=terms,
               observations=[dict(available_at_ns=at, spread="1.1")], private="hidden")
    run(cash, "OBSERVE", response(obs), success(spread="1.1"))
    session = dict(schema="local-session-observation/1", terms_sha256=dated["terms_sha256"], status="FRESH",
                   input_sha256=sha(session_ref), as_of_ns=at, effective_operations=["OBSERVE"],
                   observations=[dict(visible_ns=at, samples=1, ema_fast="3.03", ema_slow="2.5")])
    run(dated, "OBSERVE", response(session), success(ema_fast="3.03", ema_slow="2.5"))
    descriptor = dict(venue="demo", instrument="one", mode="BACKTEST", account="hidden")
    spot = dict(schema="local-cash-result/3", mode="BACKTEST", trades=3, model="local-spot-quote-ioc/1",
                input_sha256=cash_pin, terms_sha256=cash["terms_sha256"], status="COMPLETE", journal=[],
                checkpoint=dict(state=dict(config=dict(descriptor=descriptor))),
                portfolio=dict(base_asset="BTC", quote_asset="USD", fees="0.11", equity="98.2", pnl="-1.8"))
    run(cash, "BACKTEST", response(spot), success(operation="BACKTEST", samples=None, status="COMPLETE",
                                                trades=3, fees="0.11", equity="98.2", pnl="-1.8"))
    covered = dict(schema="local-covered-program-result/2", status="PENDING", as_of_ns=at, input=dated_pin,
                   orders=[], workers=[dict(listing="one", strategy="hidden")], portfolio=dict(
                       currency="USD", omitted=0, total="102", lines=[dict(asset="RED", value="102")]),
                   pending=[dict(pay="USD", receive="RED")],
                   fills=[dict(venue="demo", listing="one", traded_ns=at, fee=f)
                          for f in ("100000000000000000000.00000001", "0.2", "-100000000000000000000")])
    run(dated, "BACKTEST", response(covered), success(operation="BACKTEST", samples=None, status="PENDING",
                                                    trades=3, pending=1, fees="0.20000001", equity="102", pnl="2"))
    queued = dict(id="q1", listing="one", submitted_ns=at, arrival_ns=at + 1, status="QUEUED")
    delayed = dict(covered, pending=[], orders=[queued])
    run(dated, "BACKTEST", response(delayed), success(operation="BACKTEST", samples=None, status="PENDING",
        trades=3, pending=0, queued=1, fees="0.20000001", equity="102", pnl="2"))
    incomplete = dict(covered, portfolio=dict(currency="USD", omitted=1, total=None,
                                               lines=[dict(asset="RED", value=None)]))
    run(dated, "BACKTEST", response(incomplete), success(operation="BACKTEST", samples=None, status="PENDING",
        trades=3, pending=1, omitted=1, fees="0.20000001"))
    assert bridge._local_study_summary(dated, "BACKTEST", covered)["pnl"] is None
    bad = failed("LOCAL_MARKETS_UNAVAILABLE")
    for wrong in (dict(obs, input_sha256="a" * 64), dict(obs, as_of_ns=at + 1), dict(obs, rules_digest="e" * 64),
                  dict(obs, terms=dict(obs["terms"], venue="other")), session,
                  dict(obs, observations=[dict(available_at_ns=at, spread={"private": "hidden"})])):
        run(cash, "OBSERVE", response(wrong), bad)
    for wrong in (dict(spot, input_sha256="d" * 64), dict(spot, mode="PAPER"), dict(spot, trades=True),
                  dict(spot, portfolio=dict(spot["portfolio"], quote_asset="BLUE"))):
        run(cash, "BACKTEST", response(wrong), bad)
    for wrong in (dict(covered, input="e" * 64), dict(covered, status="COMPLETE"), dict(covered, as_of_ns=at - 1),
                  dict(delayed, orders=[]), dict(delayed, orders=[queued, queued]),
                  dict(delayed, orders=[dict(queued, arrival_ns=at - 1)]),
                  dict(covered, portfolio=dict(covered["portfolio"], total="103")),
                  dict(incomplete, portfolio=dict(incomplete["portfolio"], total="0")),
                  dict(covered, workers=[dict(listing="other")]),
                  dict(covered, fills=[dict(covered["fills"][0], fee="NaN")]),
                  dict(covered, portfolio=dict(covered["portfolio"], currency="BLUE"))):
        run(dated, "BACKTEST", response(wrong), bad)


if __name__ == "__main__":
    with TemporaryDirectory(prefix="myrmeon-market-bridge-") as base:
        root = Path(base).resolve()
        with patch.dict(os.environ, {
            "MYRMEON_DESKTOP_ROOT": str(root / "program"),
            "MYRMEON_MCP_STATE_DIR": str(root / "config/runtime/mcp"),
            "MYRMEON_DESKTOP_LOG_DIR": str(root / "logs"),
            "MYRMEON_DESKTOP_STATE": str(root / "state"),
            "USERPROFILE": str(root), "LOCALAPPDATA": str(root),
        }, clear=True), patch.object(sys, "stderr", sys.stderr):
            import workbench_bridge
            try:
                check(workbench_bridge, root / "program", root / "data")
            finally:
                sys.stderr._stream.close()
    print("PASS desktop local discovery and pinned OBSERVE/BACKTEST summaries, stale and malformed refusals")
