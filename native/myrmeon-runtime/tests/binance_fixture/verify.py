"""Run native binaries against a private, loopback-only HTTPS peer and isolated test PostgreSQL."""
import argparse
import collections
import hashlib
import json
import os
import secrets
import socket
import subprocess
import time
import uuid
from contextlib import ExitStack
from decimal import Decimal
from pathlib import Path
import pg8000.dbapi

from peer import NativePeer
from protective import ClosePositionPeer, MarketOpeningPeer, PriceMatchPeer, ProtectivePeer

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[3]


def read(path):
    return json.loads(path.read_text("utf-8-sig"))


def write(path, value):
    path.write_text(json.dumps(value, indent=2) + "\n", encoding="utf-8")
    return path


def address():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return "127.0.0.1:" + str(sock.getsockname()[1])


def until(predicate, description, seconds=20):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        try:
            result = predicate()
            if result:
                return result
        except (FileNotFoundError, json.JSONDecodeError):
            pass
        time.sleep(0.05)
    raise RuntimeError(description)


def stop(process):
    if process.poll() is None:
        process.terminate()
        process.wait(8)


def durable_rows(pg, domain):
    # The journal now persists to PostgreSQL. Read the isolated stream
    # directly instead of assuming a legacy JSONL mirror exists.
    with pg8000.dbapi.connect(**pg) as db:
        cursor = db.cursor()
        cursor.execute("SELECT payload FROM myrmeon_journal.journal_events WHERE stream_id=%s ORDER BY epoch,sequence",
                       ("domain:" + domain,))
        return [row[0] for row in cursor.fetchall()]


def run(args, product, cancel=False, protective=None):
    usd_m_close = protective == "USD_M_CLOSE"
    usd_m_price_match = protective == "USD_M_PRICE_MATCH"
    usd_m_market = protective in ("USD_M_MARKET", "USD_M_CLOSE", "USD_M_PRICE_MATCH")
    sandbox = args.output / (product.lower() + ("-cancel" if cancel else "") + ("-" + protective.lower() if protective else ""))
    sandbox.mkdir()
    run_id = uuid.uuid4().hex[:12]
    domain = "p02-" + product.lower() + "-" + run_id
    names = dict(boot_file=str(sandbox / "boot"), logical_run="p02-" + run_id, timeline="fixture-clock")
    strategy = "p02-fixture"
    credentials = dict(api_key="fixture-" + secrets.token_hex(8), hmac_secret="fixture-" + secrets.token_hex(24))
    account = "fixture-account-" + product.lower()
    root = sandbox / "local-profile"
    root.mkdir()
    env = dict(os.environ, LOCALAPPDATA=str(root), XDG_DATA_HOME=str(root))
    control = args.bin / ("myrmeon-control" + (".exe" if os.name == "nt" else ""))

    def operator(action, request=None, success=True):
        result = subprocess.run([control, "credentials", action], env=env,
                                input=json.dumps(request).encode() if request else b"", capture_output=True)
        for secret in credentials.values():
            assert secret.encode() not in result.stdout + result.stderr
        assert (result.returncode == 0) == success
        return json.loads(result.stdout) if success else result.stderr.decode()

    put = dict(action="put", expected_revision=0, command_id=uuid.uuid4().hex, account_id=account,
               venue="binance", product=product, environment="LIVE_CONTROLLED", signature_type="HMAC_SHA256",
               account_scope="7819" if product == "SPOT" else "CtrlMargin", credentials=credentials)
    vaulted = dict(credential_ref=account, credential_revision=1)
    assert operator("status")["accounts"] == []
    reply = operator("apply", put)
    assert operator("apply", put) == reply
    assert reply["account"]["revision"] == 1 and reply["account"]["verification"] == "NOT_TESTED"
    pg = read(args.pg_config)
    pg = pg.get("pg", pg)
    assert pg["host"] in ("127.0.0.1", "::1"), "fixture requires a numeric loopback PostgreSQL host"
    assert pg["database"] != "postgres"
    if usd_m_market:
        peer_type = ClosePositionPeer if usd_m_close else PriceMatchPeer if usd_m_price_match else MarketOpeningPeer
        peer = peer_type(credentials, sandbox)
    else:
        peer = ProtectivePeer(credentials, sandbox, protective) if protective else NativePeer(product, credentials, sandbox, hold_for_cancel=cancel)
    with ExitStack() as resources:
        resources.callback(peer.close)

        def start(executable, document, example=False):
            filename = str(write(sandbox / (executable + ".json"), document))
            binary = (args.bin / "examples" if example else args.bin) / (executable + (".exe" if os.name == "nt" else ""))
            with (sandbox / (executable + ".log")).open("wb") as out:
                proc = subprocess.Popen([str(binary), "--config", filename], stdout=out, stderr=out, env=env)
            resources.callback(stop, proc)
            return proc

        journal = dict(bind=address(), token="p02-jr", boot_file=names["boot_file"], pg=pg,
                       state_dir=str(sandbox / "journal"), ready_file=str(sandbox / "journal-ready.json"))
        journal_process = start("myrmeon-journal", journal)
        until(lambda: read(sandbox / "journal-ready.json"), "local Journal startup")
        svc = dict(names, mode="LIVE_CONTROLLED", bind=address(), token="p02-ipc", control_token="p02-management",
                   domain=dict(domain_id=domain, risk_domain=domain, account=account,
                               venue="binance", instrument="BTCUSDT", product=product),
                   base="BTC", quote="USDT", fee_bps=10, limits=dict(max_order_notional="2000", min_order_notional="1",
                   max_in_flight_notional="6000", max_open_orders=16, price_band_bps=500),
                   capital=dict(policy="FIXED_CAPITAL", cap="5000"),
                   client_namespace="p02." + run_id, order_deadline_ns=5_000_000_000, risk_contract_version="risk/1",
                   balances={"USDT": "10000"}, allocations=[dict(strategy=strategy, asset="USDT", amount="5000")], inventory=[],
                   venue=dict(adapter="BINANCE_NATIVE_LOOPBACK", addr=peer.address, **vaulted,
                              ca_der=str(HERE / "ca.der")), journal=dict(addr=journal["bind"], token=journal["token"]),
                   ready_file=str(sandbox / "service-ready.json"), status_file=str(sandbox / "status.json"),
                   stop_file=str(sandbox / "stopped.json"), rate_capacity=100, rate_refill_per_second=100,
                   market_sources=[dict(venue="binance", product=product, instrument="BTCUSDT", authorized_scope="data:controlled:read",
                                        channels=["BOOK_SNAPSHOT", "OBSERVATION"])])
        if args.fault_log:
            missing = account + "-missing"
            denied = dict(svc, bind=address(), domain=dict(svc["domain"], account=missing,
                risk_domain=domain+"-missing", domain_id=domain+"-missing"),
                venue=dict(svc["venue"], credential_ref=missing),
                status_file=str(sandbox / "missing-status.json"), stop_file=str(sandbox / "missing-stop.json"),
                ready_file=str(sandbox / "missing-ready.json"))
            denied_file = write(sandbox / "missing-service.json", denied)
            executable = args.bin / ("myrmeon-trading-service" + (".exe" if os.name == "nt" else ""))
            denied_result = subprocess.run([executable, "--config", denied_file], env=env, capture_output=True, timeout=15)
            assert denied_result.returncode and not peer.tape and not (sandbox/"missing-ready.json").exists()
            denied_events = [json.loads(line) for line in (sandbox/"missing-status.faults.jsonl").read_text().splitlines() if line]
            assert denied_events[-1]["reason"] == "CREDENTIAL_LOAD_OR_BINDING_REFUSED"
            assert denied_events[-1]["order_disposition"] is None
        worker = read(HERE / "strategy.json")
        for source in worker["source_bindings"]:
            source.update(venue="binance", product=product)
        if protective:
            svc["recovery"] = dict(pg=pg)
            if usd_m_market:
                svc["domain"]["perp_execution_policies"] = [dict(
                    strategy=strategy, instrument="BTCUSDT", authority_ref="fixture-estimated-opening",
                    opening_risk="VISIBLE_BOOK_ESTIMATE",
                    close_position_sides=["LONG"] if usd_m_close else [],
                )]
                svc["limits"]["max_order_notional"] = "2.1"
            else:
                svc["balances"]["BTC"] = "2"
                svc["inventory"] = [dict(strategy=strategy, asset="BTC", qty="2", cost="1.85")]
            worker["component_plan"]["instances"] = []
            const = lambda value: {"kind": "CONST", "value": value}
            terms = dict(order_type="MARKET") if usd_m_market else dict(order_type=protective, trigger_price="0.98")
            if usd_m_price_match:
                terms = dict(order_type="LIMIT", time_in_force="GTC", price_match="OPPONENT_5")
            order = dict(kind="PLACE_NATIVE", side="BUY" if usd_m_market else "SELL", quantity=const("2"), native_order=terms)
            if protective == "STOP_LOSS_LIMIT":
                terms["time_in_force"] = "GTC"
                order["price"] = const("0.97")
            condition = (
                dict(kind="COMPARE", left=dict(kind="POSITION"), op="EQ", right=const("0"))
                if usd_m_market
                else dict(kind="COMPARE", left=dict(kind="BASE_FREE"), op="GE", right=const("2"))
            )
            worker["program"]["rules"] = [dict(id="native-order", when=condition, action=order)]
            if usd_m_close:
                worker["program"]["rules"].append(dict(
                    id="close-account-long", when=dict(kind="COMPARE", left=dict(kind="POSITION"), op="GT", right=const("0")),
                    action=dict(kind="PLACE_NATIVE", side="SELL",
                                native_order=dict(order_type="STOP_MARKET", trigger_price="0.98", close_position=True)),
                ))
            exe = args.bin / ("myrmeon-replay" + (".exe" if os.name == "nt" else ""))
            composed = subprocess.run([exe, "--research"], input=json.dumps(dict(
                action="compose", strategy_id=strategy, strategy_version="protect-v1",
                execution_scope=dict(venue="binance", instrument="BTCUSDT", product=product),
                source_bindings=worker["source_bindings"], decision_triggers=worker["decision_triggers"],
                component_plan=worker["component_plan"], program=worker["program"],
                order_deadline_ns=svc["order_deadline_ns"],
            )), capture_output=True, text=True, check=True)
            request = json.loads(composed.stdout)
            assert request["ok"], request["validation"]
            worker["manifest"] = manifest = request["request"]["manifest"]
            worker["component_plan"] = manifest["calculation_plan"]
            worker["authorized_capabilities"] = manifest["authorized_capabilities"]
            digest = hashlib.sha256(json.dumps(manifest, sort_keys=True, separators=(",", ":")).encode()).hexdigest()
            svc["execution_authorizations"] = [dict(schema="myrmeon-strategy-execution-authorization/1",
                authorization_ref="fixture-protective-order", strategy_id=strategy,
                strategy_version=manifest["strategy_version"], manifest_digest=digest,
                max_order_deadline_ns=svc["order_deadline_ns"], auth_generation=1)]
        else:
            worker["authorized_capabilities"] = ["READ_MARKET", "PERP_IOC" if product == "PERP" else "SPOT_IOC"]
        service = start("myrmeon-trading-service", svc)
        until(lambda: read(sandbox / "service-ready.json"), "controlled Service startup")
        verified = operator("status")["accounts"]
        assert verified == operator("status")["accounts"]
        assert verified[0]["verification"] == "CONTROLLED_ACCOUNT_VERIFIED"
        assert verified[0]["revision"] == 1 and not verified[0]["live_enabled"]
        revoke = dict(action="revoke", account_id=account, command_id=uuid.uuid4().hex, expected_revision=1)
        assert "ACCOUNT_IN_USE" in operator("apply", revoke, success=False)
        worker.update(service_addr=svc["bind"], token=svc["token"], boot_file=names["boot_file"], logical_run=names["logical_run"],
                      strategy_id=strategy, venue="binance", instrument="BTCUSDT", mode=svc["mode"], product=product,
                      state_path=str(sandbox / "worker.bin"), log_path=str(sandbox / "worker.jsonl"),
                      ready_file=str(sandbox / "worker-ready.json"), report_path=str(sandbox / "worker-report.json"))
        if cancel:
            cancel_worker = start("p02_cancel_worker", worker, example=True)
        else:
            worker_process = start("myrmeon-strategy-worker", worker)
        until(lambda: read(sandbox / "worker-ready.json"), "Worker startup")
        reader = dict(names, service_addr=svc["bind"], token=svc["token"], dataset=str(ROOT / "datasets" / "synthetic-spot-600.jsonl"),
                      ready_file=str(sandbox / "reader-ready.json"), raw_dir=str(sandbox / "raw"), venue="binance", instrument="BTCUSDT",
                      interval_ms=350 if usd_m_close else 90, loop=False,
                      limit=2 if usd_m_close else 1 if usd_m_market else 11, feed_mode="legacy", publish_depth=5,
                      raw_queue=1024, authorized_scope="data:controlled:read", product=product)
        assert start("myrmeon-reader", reader).wait(20) == 0

        if usd_m_close:
            def pending_close():
                status = read(sandbox / "status.json")
                return peer.algo and status["fills"] == 1 and status["open_orders"] == 1 and status["seq"] == status["journal_durable"]

            until(pending_close, "the venue did not accept a whole-side close position order")
            stop(worker_process)
            stop(service)
            service = start("myrmeon-trading-service", svc)
            until(lambda: read(sandbox / "service-ready.json")["pid"] == service.pid,
                  "replacement Service did not recover the close position order")
            until(pending_close, "replacement Service did not restore the whole-side obligation")
            peer.trigger()

            def settled_close():
                status = read(sandbox / "status.json")
                return status if status["fills"] == 2 and not status["open_orders"] and status["seq"] == status["journal_durable"] else None

            status = until(settled_close, "whole-side trigger fill did not settle through the recovered Service")
            events = durable_rows(pg, domain)
            close = next(event["payload"] for event in events if event["type"] == "ORDER_INSTALLED"
                         and event["payload"].get("close_authority_ref"))
            assert close["qty"] == "2" and close["native_order"]["close_position"]
            fills = [event["payload"]["report"] for event in events if event["type"] == "FILL_APPLIED"]
            assert [fill["native_trade_id"] for fill in fills] == ["12346", "12347"]
            assert len([event for event in peer.tape if event["method"] == "POST"]) == 2
            return finish(service, operator, revoke, sandbox, dict(
                product=product, native_type="STOP_MARKET", close_position=True, service_restarted=True,
                worker_stopped_before_trigger=True, journal_durable=status["journal_durable"], native_reports=fills,
            ), credentials, pg, domain)

        if usd_m_price_match:
            def confirmed_price():
                status = read(sandbox / "status.json")
                if status["fills"] != 1 or status["open_orders"] != 1 or status["seq"] != status["journal_durable"]:
                    return None
                events = durable_rows(pg, domain)
                for event in events:
                    if event["type"] == "ORDER_ACKNOWLEDGED" and event["payload"]["report"]["price"] == "1.03":
                        return events

            partial = until(confirmed_price, "partial price-match fill and venue-selected price did not become durable")
            receipt = next(event["payload"] for event in partial if event["type"] == "ORDER_INSTALLED")
            assert receipt["perp_estimate"]["price"] == "1.00016"
            assert any(event["type"] == "FILL_APPLIED" and event["payload"]["report"]["qty"] == "0.5" for event in partial)
            revaluation = next(event["payload"] for event in partial if event["type"] == "ORDER_ACKNOWLEDGED"
                               and event["payload"]["report"]["price"] == "1.03")
            assert revaluation["perp_remaining_estimated_qty"] == "1.5"
            assert revaluation["perp_estimated_reserve_shortfall"] == "0"
            stop(worker_process)
            peer.fill_remainder()

            def settled_price_match():
                status = read(sandbox / "status.json")
                return status if status["fills"] == 2 and not status["open_orders"] and status["seq"] == status["journal_durable"] else None

            status = until(settled_price_match, "late price-match remainder was not settled")
            events = durable_rows(pg, domain)
            fills = [event["payload"]["report"] for event in events if event["type"] == "FILL_APPLIED"]
            assert [report["qty"] for report in fills] == ["0.5", "1.5"]
            assert len([event for event in peer.tape if event["method"] == "POST"]) == 1
            return finish(service, operator, revoke, sandbox, dict(
                product=product, native_type="LIMIT", price_match="OPPONENT_5",
                estimated_at=receipt["perp_estimate"]["price"], signed_working_price="1.03",
                remaining_at_reprice=revaluation["perp_remaining_estimated_qty"],
                quote_reserved_after_reprice=revaluation["perp_estimated_reserve_after"],
                journal_durable=status["journal_durable"], native_reports=fills,
            ), credentials, pg, domain)

        if usd_m_market:
            def settled():
                status = read(sandbox / "status.json")
                return status if status["fills"] == 1 and not status["open_orders"] and status["seq"] == status["journal_durable"] else None

            status = until(settled, "estimated USD-M market opening did not settle")
            events = durable_rows(pg, domain)
            order = next(event["payload"] for event in events if event["type"] == "ORDER_INSTALLED")
            fills = [event["payload"]["report"] for event in events if event["type"] == "FILL_APPLIED"]
            assert len(fills) == 1 and fills[0]["native_trade_id"] == "12346"
            assert Decimal(fills[0]["qty"]) * Decimal(fills[0]["price"]) > Decimal("2.1")
            assert Decimal(order["perp_estimate"]["price"]) < Decimal("1.05")
            assert order["perp_estimate"]["authority_ref"] == "fixture-estimated-opening"
            assert len([event for event in peer.tape if event["method"] == "POST"]) == 1
            return finish(service, operator, revoke, sandbox, dict(
                product=product, native_type="MARKET", estimated_at=order["perp_estimate"]["price"],
                settled_at=fills[0]["price"], journal_durable=status["journal_durable"], native_reports=fills,
            ), credentials, pg, domain)

        if protective:
            def open_order():
                status = read(sandbox / "status.json")
                assert status["fills"] == 0 and status["gateway_sent"] <= 1
                return status["open_orders"] == 1 and status["seq"] == status["journal_durable"] and bool(peer.orders)

            until(open_order, "the native protective order was not accepted")
            stop(worker_process)
            if protective == "STOP_LOSS_LIMIT":
                stop(service)
                service = start("myrmeon-trading-service", svc)
                until(lambda: read(sandbox / "service-ready.json")["pid"] == service.pid,
                      "replacement Service did not recover the controlled lane")
                until(open_order, "replacement Service did not restore the resting native order")
            peer.trade_at(Decimal("0.96"))
            if protective == "STOP_LOSS_LIMIT":
                assert peer.triggered and open_order()
                peer.trade_at(Decimal("0.97"))

            def settled():
                status = read(sandbox / "status.json")
                return status if status["fills"] == 1 and not status["open_orders"] and status["seq"] == status["journal_durable"] else None

            status = until(settled, "exchange-side protective fill did not settle with the Worker stopped")
            events = durable_rows(pg, domain)
            installs = [event["payload"] for event in events if event["type"] == "ORDER_INSTALLED"]
            assert len(installs) == 1 and installs[0]["native_order"] == terms
            fills = [event["payload"]["report"] for event in events if event["type"] == "FILL_APPLIED"]
            assert len(fills) == 1 and fills[0]["native_trade_id"] == "12345"
            assert Decimal(fills[0]["price"]) == Decimal("0.96" if protective == "STOP_LOSS" else "0.97")
            assert len([event for event in peer.tape if event["method"] == "POST"]) == 1
            result = dict(product=product, native_type=protective, journal_durable=status["journal_durable"],
                          worker_stopped_before_trigger=True, service_restarted=protective == "STOP_LOSS_LIMIT",
                          native_reports=fills)
            return finish(service, operator, revoke, sandbox, result, credentials, pg, domain)

        if cancel:
            assert cancel_worker.wait(10) == 0
            control_config = write(sandbox / "control.json", dict(control_addr=svc["bind"],
                token=svc["token"], control_token=svc["control_token"], boot_file=svc["boot_file"],
                mode=svc["mode"], scope="binance-BTCUSDT"))
            def stop_lane():
                receipt = json.loads(subprocess.check_output([control, "--config", control_config,
                    "--action", "stop", "--command-id", "p02-native-stop"], env=env))
                assert receipt["durable_ack"] and receipt["gateway_stopped"], receipt
            def lose_journal():
                stop(journal_process)
            def reopen_journal():
                fault_path = sandbox / "status.faults.jsonl"
                def interrupted():
                    if fault_path.exists():
                        rows = [json.loads(line) for line in fault_path.read_text("utf-8").splitlines() if line]
                        return next((row for row in rows if row["kind"] == "JOURNAL_PROGRESS" and row["phase"] == "INTERRUPTED"), None)
                interruption = until(interrupted, "fault log persists the unavailable Journal")
                journal_restarted = start("myrmeon-journal", journal)
                until(lambda: read(sandbox / "journal-ready.json")["pid"] == journal_restarted.pid,
                      "replacement Journal READY")
                return interruption
            result = verify_cancel(sandbox, peer, product, stop_lane, pg, domain,
                                   (lose_journal, reopen_journal) if args.fault_log else None)
            return finish(service, operator, revoke, sandbox, result, credentials, pg, domain)

        last_observed = None
        stable_since = None
        def completed():
            nonlocal last_observed, stable_since
            status = read(sandbox / "status.json")
            observed = (status["gateway_sent"],status["open_orders"],status["fills"],status["seq"],status["journal_durable"])
            if observed != last_observed:
                last_observed, stable_since = observed, time.monotonic()
            if observed[0] >= 6 and not observed[1] and observed[2] >= 4 and observed[3] == observed[4]:
                if time.monotonic() - stable_since > 0.6:
                    return status

        status = until(completed, "native reports, Gateway and durable Journal did not converge: " + str(sandbox))
        assert status["venue_market"]["writer"] == "external-native-market"
        events = durable_rows(pg, domain)
        assert len(events) == status["journal_durable"]
        facts = [event["payload"]["report"] for event in events if event["type"] == "FILL_APPLIED"]
        seen = {(f["client_order_id"], int(f["venue_order_id"]), int(f["native_trade_id"]),f["time"]["ticks_ns"],
                 Decimal(f["price"]), Decimal(f["qty"]), f["fee_asset"], Decimal(f["fee"])) for f in facts}
        expected = {(r["clientOrderId"], r["orderId"], t["id"],t["time"]*1_000_000,Decimal(t["price"]), Decimal(t["qty"]), t["commissionAsset"],
                     Decimal(t["commission"])) for r, trades in peer.orders.values() for t in trades}
        assert expected == seen and len(seen) == status["fills"] == len(facts), (seen, expected)
        assert all(t["authenticated"] for t in peer.tape)
        posts = [t for t in peer.tape if t["method"] == "POST"]
        assert all(v == 1 for v in collections.Counter(p["params"]["newClientOrderId"] for p in posts).values())
        assert len(posts) == len(peer.orders) + 2 == status["gateway_sent"]
        rejections = [e["payload"]["report"] for e in events if e["type"] == "ORDER_TERMINAL"
                      and (e["payload"].get("report") or {}).get("kind") == "REJECTED"]
        assert len(rejections) == 2 and len({r["client_order_id"] for r in rejections}) == 2
        assert all(r["venue_order_id"] == "" and r["native_trade_id"] is None for r in rejections)
        assert any(p["response_status"] == 503 for p in posts)
        assert any(t["method"] == "GET" and "/order?" in t["raw_request_line"] for t in peer.tape)
        assert any(t["method"] == "GET" and "Trades?" in t["raw_request_line"] for t in peer.tape)
        assert any(row["status"] == "EXPIRED" for row, _ in peer.orders.values())
        assert any((e.get("payload", {}).get("report") or {}).get("kind") == "UNKNOWN" for e in events)
        assert all(r["account"] == svc["domain"]["account"] and r["venue"] == "binance" and r["instrument"] == "BTCUSDT" for r in facts)
        result = dict(product=product, synthetic_account=svc["domain"]["account"], process_mode=svc["mode"],
                      submission_count=len(posts), individually_matched_fills=len(seen), independent_pre_acceptance_rejections=len(rejections), partial_expiry=True,
                      lost_response_resolved_without_resubmit=True, peer_verified_every_hmac=True,
                      journal_durable=status["journal_durable"], native_reports=facts)
        return finish(service, operator, revoke, sandbox, result, credentials, pg, domain)


def finish(service, operator, revoke, sandbox, result, credentials, pg, domain):
    stop(service)
    receipt = operator("apply", revoke)["account"]
    assert receipt["state"] == "REVOKED" and receipt["reconciliation_retained"]
    assert not receipt["live_enabled"]
    hits = [path.name for path in sandbox.rglob("*") if path.is_file()
            and (os.name == "nt" or path.name != "catalogue.sec")
            and any(secret.encode() in path.read_bytes() for secret in credentials.values())]
    assert not hits, hits
    with pg8000.dbapi.connect(**pg) as db:
        cursor = db.cursor()
        cursor.execute("SELECT payload FROM myrmeon_journal.journal_events WHERE stream_id=%s ORDER BY epoch,sequence",
                       ("domain:" + domain,))
        durable = [row[0] for row in cursor.fetchall()]
    assert len(durable) == result["journal_durable"]
    assert [event["payload"]["report"] for event in durable if event["type"] == "FILL_APPLIED"] == result["native_reports"]
    result.update(credential_verified=True, credential_revoked=True, plain_canary_hits=hits,
                  native_startup_signed_read=True, pg_independent_readback=True, live_private="NOT_AUTHORIZED")
    write(sandbox / "result.json", result)
    return result


def verify_cancel(sandbox, peer, product, stop_lane, pg, domain, outage=None):
    def journal():
        return durable_rows(pg, domain)

    assert peer.cancelled.wait(10)
    phase = "CANCEL_HANDED_OFF" if product == "SPOT" else "CANCEL_POSSIBLY_SENT"
    def has_cancel_phase():
        return any(e["type"] == "TRANSPORT_INSTALLED" and e["payload"]["kind"] == phase for e in journal())

    until(has_cancel_phase,"Gateway cancellation facts")
    before = read(sandbox / "status.json")
    assert before["open_orders"] == 1 and before["fills"] == 0
    assert not any(e["type"] == "ORDER_TERMINAL" for e in journal())
    stop_lane()
    if outage:
        outage[0]()
    peer.release_status.set()
    assert peer.held_trade_read.wait(12)
    interrupted = outage[1]() if outage else None
    terminal = until(lambda: next((e["payload"] for e in journal() if e["type"] == "ORDER_ACKNOWLEDGED"
                                   and e["payload"].get("state") == "CANCELED"),None),
                     "native cumulative cancellation from signed GET /order")
    assert terminal["report"]["kind"] == "CANCELED" and Decimal(terminal["report"]["qty"]) > 0
    assert not any(e["type"] in ("ORDER_TERMINAL","FILL_APPLIED") for e in journal())
    peer.release_trades.set()
    def complete():
        s = read(sandbox / "status.json")
        return s if s["fills"] == 1 and s["open_orders"] == 0 and s["seq"] == s["journal_durable"] else None

    final = until(complete,"individual post-cancel fill and liability release")
    events = journal()
    record, = [r for e in events if e["type"] == "DECISION_ACCEPTED" for r in e["payload"].get("cancellations",[])]
    transport = [e["payload"] for e in events if e["type"] == "TRANSPORT_INSTALLED"]
    assert [f["kind"] for f in transport] == ["WRITER_STARTED","HANDED_OFF","CANCEL_WRITER_STARTED",phase], transport
    assert {f["logical_order_id"] for f in transport} == {record["target"]}
    assert transport[0]["attempt_id"] != record["attempt"] == transport[2]["attempt_id"] == transport[3]["attempt_id"]
    assert len([r for r in peer.tape if r["method"] == "POST"]) == len([r for r in peer.tape if r["method"] == "DELETE"]) == 1
    assert all(r["authenticated"] for r in peer.tape)
    client, (order, trades) = next(iter(peer.orders.items()))
    trade, = trades
    applied, = [e["payload"] for e in events if e["type"] == "FILL_APPLIED"]
    report = applied["report"]
    assert int(report["native_trade_id"]) == trade["id"] and int(report["venue_order_id"]) == order["orderId"]
    assert report["client_order_id"] == client and Decimal(report["qty"]) == Decimal(trade["qty"])
    assert report["time"]["ticks_ns"] == trade["time"]*1_000_000
    assert (report["fee_asset"],Decimal(report["fee"]),Decimal(report["price"])) == (trade["commissionAsset"],Decimal(trade["commission"]),Decimal(trade["price"]))
    assert Decimal(applied["terminal_release"]) > 0
    result = dict(product=product,scenario="active cancellation", peer_verified_every_hmac=True,
                  submission_count=1, delete_count=1, original_order_id=record["target"], cancel_attempt=record["attempt"],
                  cancel_transport=phase, accepted_cancel_receipts=1, duplicate_cancel_receipts=1,
                  open_after_delete_reply=before["open_orders"], fills_before_trade_query=0,
                  release_before_trade="0", release_on_trade=applied["terminal_release"],
                  individually_matched_fills=1, journal_durable=final["journal_durable"],
                  settlement_after_durable_stop=True, native_reports=[report])
    if interrupted:
        def recovered():
            rows = [json.loads(line) for line in (sandbox / "status.faults.jsonl").read_text("utf-8").splitlines() if line]
            return rows if any(row["phase"] == "PROGRESS_CONFIRMED" for row in rows) else None
        rows = until(recovered, "confirmed post-restart durable progress")
        linked = [row for row in rows if (row.get("evidence") or {}).get("incident_id") == interrupted["event_id"]]
        assert any(row["phase"] == "RECONNECTED" for row in linked)
        restored = next(row for row in linked if row["phase"] == "PROGRESS_CONFIRMED")
        assert restored["last_progress"]["durable_prefix"] > interrupted["last_progress"]["durable_prefix"]
        assert any(row["order_disposition"] == "NATIVE_VENUE_FILL" for row in rows)
        result.update(fault_log_progress_confirmed=True, fault_evidence=[interrupted, *linked])
    write(sandbox / "result.json",result)
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True, help="directory with compiled Myrmeon executables")
    parser.add_argument("--pg-config", type=Path, required=True, help="test Journal JSON or loopback PgConfig JSON")
    parser.add_argument("--output", type=Path, required=True, help="a new run directory")
    parser.add_argument("--scenario",choices=("all","place","cancel","protective","usdm-opening","usdm-close","usdm-price-match"),default="all")
    parser.add_argument("--fault-log",action="store_true",help="interrupt and replace the isolated Journal during cancellation")
    args = parser.parse_args()
    args.bin, args.output = args.bin.resolve(), args.output.resolve()
    args.output.mkdir(parents=True, exist_ok=False)
    result = [run(args, product, cancel) for cancel in (False,True)
              if args.scenario in ("all","cancel" if cancel else "place") for product in ("SPOT", "PERP")]
    if args.scenario in ("all", "protective"):
        result += [run(args, "SPOT", protective=scheme) for scheme in ("STOP_LOSS", "STOP_LOSS_LIMIT")]
    if args.scenario in ("all", "usdm-opening"):
        result.append(run(args, "PERP", protective="USD_M_MARKET"))
    if args.scenario in ("all", "usdm-close"):
        result.append(run(args, "PERP", protective="USD_M_CLOSE"))
    if args.scenario in ("all", "usdm-price-match"):
        result.append(run(args, "PERP", protective="USD_M_PRICE_MATCH"))
    print(json.dumps([{k: v for k, v in r.items() if k != "native_reports"} for r in result], indent=2))
