"""Normal controlled Spot owner, three Workers, native Journal and private loopback peer."""
import argparse
from contextlib import closing, ExitStack
import hashlib
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import tempfile
import time

from check_supervised_execution import address, cli, database, read, save
from controlled_spot_operator import ControlledSpotOperator
from controlled_spot_peer import SpotPeer, NativeSpotPeer, TLS, UID
from independent_spot_cases import DISPUTE_CASES, NATIVE_SCHEMA, CONTROLLED_SCHEMA, DisputeCase
from native_client_inventory import bind_inventory
from controlled_restart import RESTART_CASES, RestartPeer, verify_restart
from verify_paper_perp_maintenance import endpoint, frame, wire

G = dict(grant_id="independent", grant_generation=1)
FLAGS = getattr(subprocess, "CREATE_NO_WINDOW", 0)
BTC, ETH = "BTCUSDT", "ETHUSDT"


def require(value, context):
    if not value:
        raise AssertionError(context)


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def strategy(op, name, symbol, *, extended=False, ioc=False, base_fee=False, desk=False, dispute=None):
    scope = dict(venue="binance", instrument=symbol, product="SPOT")
    source = cli["binding"](scope, "spot-book", "BOOK_SNAPSHOT", "synthetic-spot-book/1",
                            ["bids", "asks", "best_bid", "best_ask"], "data:controlled:read")

    def rule(side, pos):
        when = dict(kind="ALWAYS")
        if name == "C":
            when = cli["compare"](dict(kind="BASE_FREE"), "EQ", pos)
        if desk and name == "E":
            when = cli["compare"](dict(kind="CASH_FREE"), "EQ", "30")
        split_exit = extended and side == "SELL"
        tif = "IOC" if ioc and name == "C" and side == "BUY" else "GTC"
        return dict(id=side.lower(), when=when,
                    action=dict(kind="PLACE_NATIVE", side=side, price=dict(kind="CONST", value="105" if split_exit else "100"),
                                quantity=dict(kind="CONST", value="0.04" if split_exit else "0.1"), reduce_only=False,
                                native_order=dict(order_type="LIMIT", time_in_force=tif)))
    rules = [rule("BUY", "0")]
    if name == "C":
        rules.append(rule("SELL", "0.0999" if base_fee else "0.1"))
    if desk and name == "C":
        rules = [rule("SELL", "0.06")]
    if dispute:
        rules = dispute.rules(name, cli["compare"])
    spec = dict(cli["compose"](name, scope, source, rules), action="compose", order_deadline_ns=5_000_000_000)
    result = subprocess.run([op.exe.with_name("myrmeon-replay.exe"), "--research"],
                            input=json.dumps(spec).encode(), capture_output=True, env=op.env, timeout=15)
    require(result.returncode == 0, result.stderr)
    composed = json.loads(result.stdout)
    require(composed["ok"], composed.get("validation"))
    row = composed["request"]
    definition = dict(instrument=symbol, manifest=row["manifest"], program=row["program"])
    if desk:
        definition["desk_limits_v2"] = dict(max_order="15")
    digests = {item["name"]: item["sha256"] for item in composed["validation"]["digests"]["values"]}
    return dict(strategy_id=name, allocation_id=name, contract_id="continuous-" + name,
                generation=1, kind="CONTINUOUS", execution_id=None, definition=definition,
                manifest_digest=digests["manifest"], program_digest=digests["program"],
                config_digest=digest(definition))


def interrupt_book(stack, svc, boot, status, wait, waiting, prefix):
    """Publish one real reader gap after the sale reservation, before the Journal can ACK."""
    sock = stack.enter_context(socket.create_connection(endpoint(svc["bind"]), timeout=2))
    sock.sendall(wire(dict(type="HELLO", role="READER", token=svc["token"], pid=os.getpid(),
                           logical_session="controlled-gap-reader", boot_namespace=boot)))
    require(frame(sock)[1]["type"] == "WELCOME", "Reader handshake")
    source = cli["binding"](dict(venue="binance", instrument=ETH, product="SPOT"), "spot-book",
                            "BOOK_SNAPSHOT", "synthetic-spot-book/1",
                            ["bids", "asks", "best_bid", "best_ask"], "data:controlled:read")
    capability = dict(venue="binance", product="SPOT", channels=[source["channel"]], max_depth=1,
                      supports_history=False, schema_version=source["schema_version"])
    sock.sendall(wire(dict(type="READER_CAPABILITY", feed="controlled-gap", capability=capability,
                           bindings=[source], qualification={"controlled": True})))
    ack = frame(sock)[1]
    require(ack["type"] == "READER_AUTHORIZED", ack.get("code", "Reader rejected"))

    def snapshot(gaps):
        state = status()
        reader = next((r for r in state["market"]["readers"] if r["session"] == ack["session"]), None)
        if not reader or reader["gaps"] != gaps:
            return None
        require(reader["feed"] == "controlled-gap" and reader["typed_events"] == gaps,
                "unexpected Reader activity")
        sale, = [o for o in state["responsibilities"]["orders"] if o["strategy"] == "C"]
        require(state["seq"] == prefix + 2 and state["journal_durable"] == prefix
                and sale["instrument"] == ETH and sale["reserved_qty"] == "0.1" and waiting(),
                "Journal did not retain the pending sale")
        return dict(seq=state["seq"], durable=state["journal_durable"], sale=sale,
                    reader=reader, at_ms=time.time_ns() // 1_000_000)

    before = wait(lambda: snapshot(0), "pending reservation before GAP", 1)
    at = time.time_ns()
    event = dict(schema="myrmeon-normalized-market-event/1", binding=source, channel=source["channel"],
                 schema_version=source["schema_version"], occurrence="eth-gap-3", source_sequence=3,
                 source_generation=1, occurred_at_ns=at, received_at_ns=at, available_at_ns=at,
                 logical_time=dict(timeline=svc["timeline"], ticks_ns=at), provenance="controlled-local-reader",
                 rules_version="controlled/1", continuity="GAP", continuity_reason="missing ETH book",
                 payload=dict(kind="BOOK", bids=[dict(price="99", qty="5")], asks=[dict(price="101", qty="5")],
                              is_snapshot=True, update_id=3))
    event["digest"] = digest({k: v for k, v in event.items() if k != "logical_time"})
    sock.sendall(wire(dict(type="MARKET_EVENT", events=[event], published_utc_ns=time.time_ns())))
    after = wait(lambda: snapshot(1), "Service acceptance of ETH GAP", 1)
    require(after["reader"]["last_gap"] == dict(channel=source["channel"], alias=source["alias"],
            status="GAP", reason=event["continuity_reason"], generation=1, sequence=3),
            "unexpected gap identity")
    return dict(before=before, accepted=after, event=event)


def audit_tags(rows, writes, svc, contracts, *, allowed=("C",)):
    """Join actual wire IDs to the installed order and earlier durable range."""
    namespace = svc["client_namespace"]
    reservations = [event for event in rows if event["type"] == "CLIENT_RANGE_RESERVED"]
    installs = [event for event in rows if event["type"] == "ORDER_INSTALLED"]
    grant, = [event["payload"]["command"] for event in rows if event["type"] == "CAPITAL_MANAGEMENT_INSTALLED"
              and event["payload"].get("schema") != "myrmeon-desk-contract-expired/1"
              and event["payload"]["command"]["action"] == "AUTHORIZE"]
    tags = []
    for write in writes:
        client = write["newClientOrderId"]
        installed, = [event for event in installs if event["payload"]["client_order_id"] == client]
        book = installed["strategy_instance"]
        key = client.removeprefix(namespace + "-")
        require(key != client and len(client) == 36 and key.startswith("S") and key.isalnum()
                and key == key.upper(), "missing native strategy ID")
        number, ordinal = int(key[1:3], 36), int(key[3:], 36)
        previous = [r for r in reservations if r["sequence"] < installed["sequence"]]
        # Prefetch can reserve a new interval while the old tail is active.
        # A rotation or handoff, in contrast, retires every earlier tail.
        matching = [r for r in previous if r["payload"]["start"] <= ordinal < r["payload"]["end_exclusive"]]
        require(len(matching) == 1, ("no unique earlier range", client, ordinal))
        event, = matching
        grant_range = event["payload"]
        for later in previous:
            if later["sequence"] > event["sequence"]:
                other = later["payload"]
                require(other["schema"] != "myrmeon-client-range/3" and
                        all(other[field] == grant_range[field] for field in
                            ("session_id", "writer_epoch", "slots", "namespace", "account", "format")),
                        ("retired client range", client))
        require(grant_range["format"] == "TAGGED_V1" and grant_range["namespace"] == namespace
                and grant_range["account"] == svc["domain"]["account"]
                and grant_range["start"] <= ordinal < grant_range["end_exclusive"], "wrong range")
        slot, = [s for s in grant_range["slots"] if s["slot"] == number]
        contract = contracts[book]
        version = contract["definition"]["manifest"]["strategy_version"]
        activation = digest(dict(schema="myrmeon-managed-client-activation/1", grant=G["grant_id"],
                                 grant_generation=G["grant_generation"], credential=grant["credential_binding"],
                                 task="desktop", allocation=contract["allocation_id"], strategy=book,
                                 version=version, contract=contract["contract_id"], generation=1,
                                 kind="CONTINUOUS", execution=None, configuration=contract["config_digest"],
                                 manifest=contract["manifest_digest"], program=contract["program_digest"]))
        instance = digest(dict(schema="myrmeon-client-slot/1", opening_digest=grant_range["opening_digest"],
                               logical_run=svc["logical_run"], book=book, strategy_version=version,
                               allocation_id=contract["allocation_id"], contract_id=contract["contract_id"],
                               manifest=contract["manifest_digest"], program=contract["program_digest"],
                               activation=activation, generation=1))
        require(slot["book"] == book and slot["generation"] == 1 and slot["strategy_version"] == version
                and slot["activation"] == activation and slot["contract_instance"] == instance,
                "strategy, activation or slot mismatch")
        tags.append(dict(client=client, ordinal=ordinal, range_sequence=event["sequence"],
                         installed_sequence=installed["sequence"], **slot))
    require([t["book"] for t in tags][0] == ("E" if "E" in contracts else "C") and {t["book"] for t in tags[1:3]} == {"A", "B"}
            and all(t["book"] in allowed for t in tags[3:]), "wrong tagged ledger")
    require(len(set(t["ordinal"] for t in tags)) == len(tags), "reused ordinal")
    return tags


def desk_post(call, command):
    """Confirm the exact native financial view, including both transfer books."""
    until = time.monotonic() + 12
    while True:
        state = call(dict(action="STATUS"))["capital"]
        if state["source_balance"]["funding_evidence_ready"] or time.monotonic() >= until:
            break
        time.sleep(.15)
    grant = state["grant"]
    require(state["projection"] == "DURABLE" and not state["pending"]
            and state["source_balance"]["funding_evidence_ready"] and not state["grant_expired"]
            and grant["principal"] == "private-operator", ("desk unavailable", state["projection"], state["source_balance"]))
    books = {b["strategy_id"]: b for b in state["allocations"]}
    task = command["task_id"]
    name = command["strategy_id"]
    plan = dict(operation=command["action"], principal=grant["principal"],
                service_sha256=grant["credential_binding"], credential_revision=1,
                task_id=task, strategy_id=name, grant=grant, source_balance=state["source_balance"],
                allocation=books.get(name), remaining_principal=state["remaining_principal"],
                task_remaining=state["task_remaining"][task], task_committed=state["task_committed"].get(task),
                request=command)
    if command["action"] == "TRANSFER_POSITION":
        plan["financial_revision"] = command["financial_revision"]
        plan["transfer_sources"] = [dict(source, allocation_id=books[source["source_strategy"]]["allocation_id"],
                                         allocation=books[source["source_strategy"]]) for source in command["sources"]]
    return call(dict(action="CONFIRM_PRINCIPAL", command=command, review_sha256=digest(plan)))


def run_case(bins, folder, pg, db, evidence, case, *, tagged=False, native=False):
    cold = case in RESTART_CASES
    desk = case == "desk" or cold
    dispute = DisputeCase(case) if case in DISPUTE_CASES else None
    tagged = (case == "restart-open") if cold else tagged or desk or bool(dispute)
    extended = case.startswith("extended") or desk and not cold
    native = native or tagged or extended or cold or case == "joint-omission"
    base_policy = case in ("extended-base", "extended-third")
    base_fee = base_policy or case == "extended-net"
    ioc = case == "extended-ioc" or base_fee
    fault = case.removeprefix("extended-") if case not in (
        "desk", "independent", "extended", "extended-ioc", "extended-base", "extended-net") else None
    symbols = (BTC, ETH, "LTCUSDT") if extended else (BTC, ETH)
    if dispute:
        symbols = dispute.symbols
    folder.mkdir()
    op = ControlledSpotOperator(bins, folder, account="local-history" if native else "synthetic")
    for key in ("APPDATA", "HOME", "USERPROFILE", "MYRMEON_DATA_ROOT"):
        op.env[key] = str(op.profile)
    books = {"opening": BTC, "A": BTC, "B": BTC, "C": ETH}
    if extended:
        books["D"] = "LTCUSDT"
    if cold:
        books = {"opening": BTC, "A": BTC, "B": ETH}
    elif desk:
        books["E"] = ETH
    if dispute:
        books["C"] = dispute.symbol
        if dispute.race:
            books["D"] = BTC
    contracts = {name: strategy(op, name, symbol, extended=extended, ioc=ioc, base_fee=base_fee,
                                desk=desk, dispute=dispute) for name, symbol in books.items()}
    with ExitStack() as stack:
        first_ms = time.time_ns() // 1_000_000
        if cold:
            peer = stack.enter_context(closing(RestartPeer(op.keys, folder)))
            peer.unknown = case == "restart-lost"
            for name in ("A", "B"):
                contract = contracts[name]
                definition = contract["definition"]
                if name == "B":
                    definition["shared_quote_v1"] = "ACCOUNT_FREE"
                    definition["restart_policy_v1"] = "RESUME_IF_RUNNING"
                contract["config_digest"] = digest(definition)
        elif dispute:
            from controlled_spot_peer import DisputeSpotPeer
            peer = stack.enter_context(closing(DisputeSpotPeer(
                op.keys, folder, inventory=dispute.symbol, symbols=symbols)))
        else:
            peer = stack.enter_context(closing(NativeSpotPeer(op.keys, folder, extended=extended, ioc=ioc,
                                                            base_fee=base_fee) if native else SpotPeer(op.keys, folder)))
        boot = folder / "boot"
        boot.write_text("isolated-" + secrets.token_hex(10))
        common = dict(token=secrets.token_hex(16), boot_file=str(boot), timeline="controlled-spot")
        journal = dict(common, bind=address(), pg=pg, state_dir=str(folder / "journal"),
                       max_received=200000, ready_file=str(folder / "journal-ready.json"))
        seed = contracts.pop("opening")
        auth = dict(schema="myrmeon-strategy-execution-authorization/1", strategy_id="opening",
                    authorization_ref="operator-opening", strategy_version="v1", auth_generation=1,
                    manifest_digest=seed["manifest_digest"], program_digest=seed["program_digest"],
                    max_order_deadline_ns=5_000_000_000)
        sources = [dict(venue="binance", product="SPOT", instrument=symbol,
                        authorized_scope="data:controlled:read", channels=["BOOK_SNAPSHOT", "OBSERVATION"])
                   for symbol in symbols]
        domain_id = "scope-" + secrets.token_hex(5)
        svc = dict(common, bind=address(), control_token=secrets.token_hex(16), mode="LIVE_CONTROLLED",
                   logical_run="isolated-" + domain_id, client_namespace="spot" + secrets.token_hex(3),
                   domain=dict(domain_id=domain_id, risk_domain=domain_id, account=op.account, venue="binance",
                               instrument=BTC, product="SPOT",
                               spot_instruments=[dict(instrument=ETH, base="ETH", quote="USDT", strategies=["C"])]),
                   base="BTC", quote="USDT", fee_bps=10, risk_contract_version="risk/1",
                   balances={"USDT": "10000"}, inventory=[],
                   allocations=[dict(strategy="opening", asset="USDT", amount="100")],
                   limits=dict(max_order_notional="2000", min_order_notional="0.01",
                               max_in_flight_notional="50.05", max_open_orders=4 if fault == "slots" else 5,
                               price_band_bps=10000),
                   capital=dict(cap="10000", policy="FIXED_CAPITAL"),
                   execution_authorizations=[auth], market_sources=sources,
                   execution_risk=dict(manual_operator="operator-opening", account_watch=True,
                                       refresh_ms=5000, valid_ms=20000),
                   rate_capacity=1000, rate_refill_per_second=1000, order_deadline_ns=5_000_000_000,
                   venue=op.venue(peer.address, TLS / "ca.der"), recovery=dict(pg=pg),
                   journal=dict(addr=journal["bind"], token=common["token"]),
                   ready_file=str(folder / "service-ready.json"), status_file=str(folder / "service-status.json"),
                   stop_file=str(folder / "stop.json"))
        if extended:
            svc["domain"]["spot_instruments"].append(
                dict(instrument="LTCUSDT", base="LTC", quote="USDT", strategies=["D"]))
        if desk:
            svc["domain"]["spot_instruments"][0]["strategies"] = ["B"] if cold else ["C", "E"]
            svc["allocations"] = [dict(strategy="desk-tickets", asset="USDT", amount="9900")]
            svc["execution_authorizations"] = []
            svc["execution_risk"]["manual_operator"] = "private-operator"
            svc["account_policy"] = dict(schema="personal-policy/1",
                                         sources={k: "EXPLICIT" for k in ["capital.cap", *svc["limits"]]})
        if base_policy:
            svc["domain"]["spot_fees"] = dict(basis="BASE")
        if dispute:
            dispute.configure(svc)
        if tagged:
            svc["recovery"]["native_client_range"] = True
        if native:
            bind_inventory(svc, folder / "inventory.json", uid=UID, first_ms=first_ms, page_size=1000)
        procs = []

        def stop(proc):
            if proc.poll() is None:
                proc.kill()
            proc.wait(10)

        def start(exe, name, cfg, persistent=True):
            if cold and name.startswith("restart-"):
                path = folder / "service.json"
            else:
                path = folder / (name + ".json")
                save(path, cfg)
            with (folder / (name + ".log")).open("xb") as log:
                proc = subprocess.Popen([bins / ("myrmeon-" + exe + ".exe"), "--config", path],
                                        cwd=folder, stdin=subprocess.DEVNULL, stdout=log, stderr=log,
                                        creationflags=FLAGS, env=op.env)
            stack.callback(stop, proc)
            if persistent:
                procs.append((name, proc))
            return proc

        def wait(test, label, seconds=10):
            end = time.monotonic() + seconds
            while time.monotonic() < end:
                for name, p in procs:
                    require(p.poll() is None, name + " exited")
                try:
                    value = test()
                    if value:
                        return value
                except (FileNotFoundError, PermissionError):
                    pass
                time.sleep(.04)
            raise TimeoutError(label)

        def call(request):
            path = folder / "command.json"
            save(path, request)
            proc = subprocess.run([op.exe, "--config", op.profile / "control.json", "--action", "capital",
                                   "--principal", "private-operator", "--request", path,
                                   "--command-id", secrets.token_hex(16)], timeout=15, env=op.env,
                                  cwd=folder, capture_output=True, creationflags=FLAGS)
            require(proc.returncode == 0, proc.stderr)
            return json.loads(proc.stdout)

        def status():
            return read(folder / "service-status.json")

        def events():
            cursor = db.cursor()
            cursor.execute("SELECT payload FROM myrmeon_journal.journal_events "
                           "WHERE stream_id=%s ORDER BY epoch,sequence", ("domain:" + domain_id,))
            return [r for (r,) in cursor.fetchall()]

        sequences = {}

        def send(symbol, step, bid=99):
            path = folder / (step + ".jsonl")
            sequences[symbol] = sequences.get(symbol, 0) + 1
            row = dict(ts_ns=time.time_ns(), last_price=str(bid + 1),
                       bids=[dict(price=str(bid-i), qty="5") for i in range(5)],
                       asks=[dict(price=str(bid+2+i), qty="5") for i in range(5)])
            path.write_text(json.dumps(row) + "\n")
            # The historical reader offsets availability by interval * sequence.
            # Each dispute input is a single immediate observation, never a future mark.
            cfg = dict(common, logical_run=svc["logical_run"], service_addr=svc["bind"], dataset=str(path),
                       ready_file=str(folder / (step + "-ready.json")), raw_dir=str(folder / ("raw-" + step)),
                       venue="binance", instrument=symbol, interval_ms=0 if dispute else 150, loop=False, limit=0, start_sequence=sequences[symbol],
                       feed_mode="legacy", publish_depth=5, raw_queue=1024, authorized_scope="data:controlled:read",
                       product="SPOT")
            require(start("reader", step, cfg, False).wait(15) == 0, step)

        start("journal", "journal", journal)
        wait(lambda: read(folder / "journal-ready.json"), "Journal startup")
        service = start("trading-service", "service", svc)
        wait(lambda: read(folder / "service-ready.json")["status"] == "READY", "Service startup")
        wait(lambda: status()["responsibilities"]["risk"]["account_watch"]["trusted"], "account watch")
        now = time.time_ns() // 1_000_000
        grant = dict(G, action="AUTHORIZE", command_id="authorize", principal_limit="150",
                     expires_at_ms=now + 180000, instruments=list(symbols),
                     task_limits=dict(desktop=dict(max_principal="150", allow_additional_principal=True)))
        if desk:
            grant["principal_source"] = dict(schema="myrmeon-desk-principal/1", rule="REVOLVING",
                book="desk-tickets", mode=svc["mode"], venue="binance", product="SPOT",
                account=op.account, settlement_asset="USDT", strategies_by_task=dict(desktop=sorted(contracts)),
                rotation_tasks=["desktop"])
        op.grant(folder / "service.json", "private-operator", grant)
        print("durable grant", flush=True)
        def activate_worker(name, contract):
            activate = dict(G, action="ACTIVATE_CONTRACT", command_id="activate-" + name,
                            contract=dict(contract, expires_at_ms=now + 160000))
            if desk:
                wait(lambda: call(dict(action="STATUS"))["capital"]["source_balance"]["funding_evidence_ready"],
                     "activation funding evidence", 15)
            if desk and name == "E" or case == "restart-expired" and name == "B":
                activate["contract"]["expires_at_ms"] = time.time_ns() // 1_000_000 + 12000
            review = call(dict(action="PREFLIGHT", command=activate))
            require(review["status"] == "PREFLIGHTED", review)
            row = call(dict(action="CONFIRM_CONTRACT", command=activate,
                            review_sha256=review["review_sha256"]) if desk else activate)
            require(row["status"] == "DURABLE", row)
            print("activated", name, flush=True)

        for name, contract in contracts.items():
            allocate = dict(G, action="ALLOCATE", command_id="fund-" + name, strategy_id=name, allocation_id=name,
                            task_id="desktop", amount=dispute.amount(name) if dispute else "30",
                            allow_additional_principal=True)
            row = desk_post(call, allocate) if desk else call(allocate)
            require(row["status"] == "DURABLE", row)
            if not desk or name == "E" or cold:
                activate_worker(name, contract)
        def workers(expected):
            rows = call(dict(action="STATUS"))["workers"]
            return len(rows) == expected and all(w["worker_ready"] for w in rows)
        wait(lambda: workers(1 if desk and not cold else len(contracts)), "Worker startup")
        if cold:
            def replace(proc, epoch):
                procs[:] = [(label, p) for label, p in procs if p is not proc]
                stop(proc)
                return start("trading-service", "restart-" + str(epoch), svc)
            return verify_restart(case, peer, folder, service, replace, evidence, send, wait,
                                  status, events, op, require, save, db, bins)
        send(dispute.symbol if dispute else ETH, "purchase", 97 if dispute else 99)
        wait(lambda: status()["fills"] == (2 if extended else 1), "inventory purchase")
        print("purchase received", flush=True)
        if desk:
            def inventory():
                return call(dict(action="STATUS", inventory_instrument=ETH))["inventory"]
            # The source must have retired and the recipient must still be idle.
            wait(lambda: not call(dict(action="STATUS"))["workers"],
                 "source contract expiry", 25)
            before_move = inventory()
            require(before_move["free_by_strategy"]["E"] == "0.1"
                    and before_move["free_by_strategy"]["C"] == "0", before_move)
            transfer = dict(G, action="TRANSFER_POSITION", command_id="move-E-C", task_id="desktop",
                            allocation_id="C", strategy_id="C", instrument=ETH, asset="ETH",
                            sources=[dict(source_strategy="E", quantity="0.06")],
                            financial_revision=before_move["financial_revision"])
            posted = desk_post(call, transfer)
            require(posted["status"] == "DURABLE", posted)
            after_move = inventory()
            require(after_move["free_by_strategy"]["E"] == "0.04"
                    and after_move["free_by_strategy"]["C"] == "0.06"
                    and after_move["financial_revision"] > before_move["financial_revision"], after_move)
            print("durable transfer", flush=True)
            for owner in ("D", "C", "A", "B"):
                activate_worker(owner, contracts[owner])
            wait(lambda: workers(len(contracts) - 1), "recipient startup")
            wait(lambda: call(dict(action="STATUS"))["capital"]["source_balance"]["funding_evidence_ready"],
                 "funding evidence after takeover", 15)
        send(BTC, "bids", 98 if dispute else 99)
        wait(lambda: peer.bids.is_set(), "BTC bids")
        def ambiguous():
            summary = status()
            holds = summary["responsibilities"]["orders"]
            hold = "10" if base_policy else "10.01"
            return summary["journal_durable"] == summary["seq"] and len(holds) == 2 and {
                (o["strategy"], o["state"], o["reserved_cash"]) for o in holds
            } == {("A", "UNKNOWN", hold), ("B", "UNKNOWN", hold)}
        wait(ambiguous, "ambiguous bids")
        baseline = events()
        require(len(baseline) == status()["journal_durable"], "unverified prefix")
        before = status()["responsibilities"]["orders"]
        print("ambiguous pair", flush=True)
        if dispute:
            def restart():
                procs.remove(("service", service))
                stop(service)
                return start("trading-service", "restart", svc, False)

            result = dispute.exercise(peer, send, status, wait, events, call, baseline, before, svc, digest,
                                      restart, folder)
            result["tags"] = audit_tags(events(), result["writes"], svc, contracts,
                                        allowed=("C", "D") if case == "race-buy" else ("C",))
            result["binaries"] = {p.name: hashlib.sha256(p.read_bytes()).hexdigest()
                                  for p in bins.glob("myrmeon-*.exe")}
            save(evidence / (case + ".json"), result)
            print(case, "verified", len(result["writes"]), result["events"], flush=True)
            return
        sale_start = len(peer.tape)
        peer.fault = fault
        stalled = fault in ("expired", "stop", "revoked", "gap")
        lock = db.cursor()
        if stalled:
            # A private test database only. Delay the real insert without
            # changing an event or manufacturing an acknowledgement.
            lock.execute("BEGIN")
            lock.execute("SET LOCAL lock_timeout = '3s'")
            lock.execute("LOCK TABLE myrmeon_journal.journal_events IN SHARE MODE")
        started = time.monotonic()
        if stalled:
            from concurrent.futures import ThreadPoolExecutor
            pool = stack.enter_context(ThreadPoolExecutor(max_workers=1))
        action = None
        try:
            send(ETH, "sale")
            if stalled:
                def waiting():
                    lock.execute("SELECT count(*) FROM pg_locks WHERE NOT granted "
                                 "AND relation='myrmeon_journal.journal_events'::regclass")
                    return lock.fetchone()[0] > 0
                wait(waiting, "actual Journal writer waiting")
                require(len(peer.writes) == 3, "sale escaped before acknowledgement")
                if fault == "gap":
                    gap = interrupt_book(stack, svc, read(folder / "service-ready.json")["boot_namespace"],
                                         status, wait, waiting, len(baseline))
                    save(evidence / "gap-pending.json", gap)
                    require(len(peer.writes) == 3, "unexpected write before Journal release")
                elif fault == "expired":
                    time.sleep(1.1)
                elif fault == "revoked":
                    action = pool.submit(op.revoke, folder / "service.json", "private-operator",
                                         dict(G, action="REVOKE", command_id="withdraw"))
                    time.sleep(.35)
                elif fault == "stop":
                    def stop_service():
                        return json.loads(subprocess.check_output(
                            [op.exe, "--config", op.profile / "control.json", "--action", "stop",
                             "--command-id", secrets.token_hex(12), "--reason", "maintenance-upgrade-reader"],
                            env=op.env, cwd=folder, timeout=12, creationflags=FLAGS))
                    action = pool.submit(stop_service)
                    wait(lambda: (folder / "stop.json").exists(), "STOP recorded", 3)
        finally:
            if stalled:
                lock.execute("COMMIT")
        if fault == "gap":
            def released():
                require(len(peer.writes) == 3, "sale escaped after confirmed ETH GAP")
                return any(r["type"] == "RESERVATION_RELEASED" for r in events()[len(baseline):])
            wait(released, "reservation release after ETH GAP", 1)
            gap["released_ms"] = time.time_ns() // 1_000_000
        if action:
            ack = action.result(timeout=15)
            require(ack.get("durable_ack") if fault == "stop" else ack.get("status") == "DURABLE",
                    "control command was not durable")
        if fault is None:
            wait(lambda: len(peer.writes) == 4, "sale delivery")
            wait(lambda: any(o["strategy"] == "C" and o["state"] == "ACKED"
                             for o in status()["responsibilities"]["orders"]), "sale ack")
        elif stalled:
            wait(lambda: any(r["type"] == "RESERVATION_RELEASED" for r in events()[len(baseline):]),
                 "sealed unsent sale")
        else:
            wait(lambda: status()["domains"]["decision_refusals"] or status()["domains"]["admission_rejects"],
                 "proof denial")
        wait(lambda: status()["seq"] == status()["journal_durable"] == len(events()), "durable prefix")
        time.sleep(.4)
        rows = events()
        summary = status()
        require(rows[:len(baseline)] == baseline and len(rows) == summary["journal_durable"], "prefix changed")
        orders = summary["responsibilities"]["orders"]
        require([o for o in orders if o["strategy"] in ("A", "B")] == before,
                "BTC attribution or hold changed")
        writes = [{k: w[k] for k in ("symbol", "side", "price", "quantity", "newClientOrderId")}
                  for w in peer.writes]
        require([(w["symbol"], w["side"]) for w in writes] ==
                [(ETH, "BUY"), (BTC, "BUY"), (BTC, "BUY")] + ([(ETH, "SELL")] if fault is None else []),
                "unexpected native request")
        require(all(r["authenticated"] for r in peer.tape), "unauthenticated request")
        tags = audit_tags(rows, writes, svc, contracts) if tagged else []
        requests = peer.tape[sale_start:]
        if native:
            require(peer.writes[0]["timeInForce"] == ("IOC" if ioc else "GTC"), "wrong historical TIF")
            require(all("controlledHistory" not in r["params"] and "/myrmeon/" not in r["raw_request_line"]
                        for r in peer.tape), "unexpected non-native method")
            if fault is None or fault == "joint-omission":
                for symbol in symbols:
                    for path in ("allOrders", "myTrades"):
                        reads = [entry for entry in requests if entry["params"].get("symbol") == symbol
                                 and f"/api/v3/{path}?" in entry["raw_request_line"]]
                        require(len(reads) >= 2 and all(r["response_status"] == 200 for r in reads),
                                f"{symbol} missing {path} history")
        new = rows[len(baseline):]
        proofs = [r["payload"]["independent_spot_sale"] for r in new
                  if "independent_spot_sale" in r["payload"]]
        require(len(proofs) == int(stalled or fault is None), "wrong admission count")
        if proofs:
            proof, = proofs
            schema = NATIVE_SCHEMA if native else CONTROLLED_SCHEMA
            if native:
                # Core commits the authenticated history before staging the
                # proposal-specific mark and deadline. Verify the latter against
                # the execution book and the actual order installation.
                raw = {key: value for key, value in proof.items()
                       if key not in {"history_commitment", "reference_price", "position_mark", "deadline_ns", "unsent_facts"}}
                require("unsent_facts" not in proof and digest(raw) == proof["history_commitment"], "native commitment")
                installation, = [r for r in new if r["type"] == "ORDER_INSTALLED"]
                require(proof["deadline_ns"] == installation["payload"]["deadline_mono_ns"]
                        and proof["deadline_ns"] > proof["observed_ns"]
                        and proof["position_mark"] in ("99", "100", "101")
                        and proof["reference_price"] in ("99", "100", "101"),
                        ("proposal terms", proof["reference_price"], proof["deadline_ns"]))
            require(proof["schema"] == schema and proof["account"] == op.account
                    and proof["uid"] == 7819 and proof["revision"] == 1
                    and proof["lane"] == digest(svc) and len(proof["orders"]) == 2
                    and len(proof["history"]) == len(symbols), "unbound proof")
        require(len({w["newClientOrderId"] for w in writes}) == len(writes), "duplicate client ID")
        if fault is None:
            sale, = [o for o in orders if o["strategy"] == "C"]
            reserve = "0.04004" if base_policy else ("0.04" if extended else "0.1")
            require(sale["reserved_qty"] == reserve
                    and sale["instrument"] == ETH, "sale not covered")
            if extended:
                fills, = [page["trades"] for page in proof["history"] if page["symbol"] == ETH]
                if base_fee:
                    eth, = [row for row in proof["wallet"]["balances"] if row["asset"] == "ETH"]
                    require(eth["free"] == "0.0999" and eth["locked"] == "0" and
                            [t["commission"] for t in fills] == ["0.00006", "0.00004"]
                            and all(t["commissionAsset"] == "ETH" for t in fills), "net ETH mismatch")
                require(fills == peer.trades(ETH) and len(fills) == 2 and writes[-1]["price"] == "105"
                        and writes[-1]["quantity"] == "0.04", "partial sale or fills changed")
        elif stalled:
            require(not any(o["strategy"] == "C" for o in orders), "unsent sale still reserved")
            sealed, = [r for r in new if r["type"] == "TRANSPORT_INSTALLED"]
            release, = [r for r in new if r["type"] == "RESERVATION_RELEASED"]
            require(sealed["payload"]["kind"] == release["payload"]["reason"] == "PROVEN_NOT_SENT"
                    and sealed["strategy_instance"] == release["strategy_instance"] == "C"
                    and sealed["attempt_ref"] == release["attempt_ref"]
                    and new.index(sealed) < new.index(release), "unverified unsent receipt")
            if fault == "gap":
                gap["proof_age_ms"] = gap["released_ms"] - proof["observed_ms"]
                require(0 <= gap["proof_age_ms"] < 1000, "proof may have expired before GAP denial")
            if fault in ("stop", "revoked"):
                cause = "STOP_EFFECTIVE" if fault == "stop" else "CAPITAL_MANAGEMENT_INSTALLED"
                before_seal = new[:new.index(sealed)]
                record, = [r for r in before_seal if r["type"] == cause]
                if fault == "revoked":
                    require(record["payload"]["command"]["action"] == "REVOKE", "wrong management action")
                require(before_seal[1]["type"] == "ORDER_INSTALLED" and before_seal.index(record) > 1,
                        "control did not intervene after reservation")
        elif fault == "slots" or (fault == "shared" and not native):
            reason = ("limit max_open_orders exceeded: limit 4, observed 4" if fault == "slots" else
                      "conflict: independent Spot sale requires a complete, current, disjoint account cut")
            require(not new and summary["domains"]["admission_rejects"] == {reason: 1}
                    and summary["domains"]["decision_refusals"] == {"INDEPENDENT_SPOT_PROOF_REJECTED": 1},
                    "wrong shared-risk result")
        else:
            require(not new and summary["domains"]["decision_refusals"] == {
                "INDEPENDENT_SPOT_EVIDENCE_UNAVAILABLE": 1}, "wrong evidence denial")
        result = dict(case=case, tagged=tagged, native=native, tags=tags, purchase_tif=peer.writes[0]["timeInForce"], prefix=len(baseline), durable=len(rows), orders=orders,
                      writes=writes, dispositions=summary["domains"]["decision_refusals"],
                      rejections=summary["domains"]["admission_rejects"],
                      events=[r["type"] for r in new], proof_digest=digest(proofs) if proofs else None,
                      unsent=sealed["payload"]["kind"] if stalled else None,
                      binaries={p.name: hashlib.sha256(p.read_bytes()).hexdigest()
                                for p in bins.glob("myrmeon-*.exe")},
                      authenticated_requests=len(peer.tape), seconds=round(time.monotonic() - started, 3))
        if fault == "gap":
            result["gap"] = gap
        if native:
            result["fee_policy"] = "BASE" if base_policy else "QUOTE"
            result["history_fee_asset"] = "ETH" if base_fee else "USDT"
            if proofs:
                result["verified_wallet"] = proof["wallet"]["balances"]
                result["verified_history"] = proof["history"]
            result["native_reads"] = [dict(path=e["raw_request_line"].split("?")[0],
                                             symbol=e["params"].get("symbol"), result=e["response_status"],
                                             digest=digest(e["response"])) for e in requests if e["method"] == "GET"]
        if desk:
            retired, = [r for r in baseline if r["type"] == "CAPITAL_MANAGEMENT_INSTALLED"
                        and r["payload"]["schema"] == "myrmeon-desk-contract-expired/1"]
            expiry = retired["payload"]
            require(expiry["account"] == op.account and expiry["strategy_id"] == expiry["allocation_id"] == "E"
                    and expiry["contract_id"] == contracts["E"]["contract_id"] and expiry["generation"] == 1
                    and expiry["expires_at_ms"] <= expiry["authority_time_ms"], "wrong source expiry")
            transfer_event, = [r for r in baseline if r["type"] == "CAPITAL_MANAGEMENT_INSTALLED"
                               and r["payload"]["schema"] != "myrmeon-desk-contract-expired/1"
                               and r["payload"]["command"]["action"] == "TRANSFER_POSITION"]
            require(transfer_event["payload"]["command"] == transfer and
                    tags[0]["installed_sequence"] < retired["sequence"] < transfer_event["sequence"] < tags[1]["installed_sequence"],
                    "transfer was not durable before the disputed bids")
            result["transfer"] = dict(command=transfer, expiry=expiry, sequence=transfer_event["sequence"],
                                      before=before_move, after=after_move, evidence=digest(transfer_event))
        save(evidence / (case + ".json"), result)
        print(result["case"], "verified", len(writes), result["events"], flush=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--pg-bin", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--tagged", action="store_true")
    parser.add_argument("--native", action="store_true")
    parser.add_argument("--cases", nargs="+", default=["independent", "missing", "fees", "shared", "slots", "uid", "stale",
                                                       "expired", "revoked", "stop", "gap"])
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    with tempfile.TemporaryDirectory(dir=out) as temp:
        root = Path(temp)
        with database(root, args.pg_bin.resolve()) as db:
            pg = read(root / "test.json")["pg"]
            for index, case in enumerate(args.cases):
                require(case in DISPUTE_CASES or case in RESTART_CASES or case in ("desk", "extended", "extended-ioc", "extended-base", "extended-net", "extended-third", "extended-missing", "extended-shared", "extended-joint-omission", "joint-omission", "independent", "missing", "fees", "shared", "slots", "uid", "stale", "expired", "revoked", "stop", "gap"), case)
                folder = root / ("lane-" + str(index))
                try:
                    run_case(args.bin_dir.resolve(), folder, pg, db, out, case, tagged=args.tagged, native=args.native)
                except Exception:
                    if case.startswith("restart-"):
                        for file in folder.glob("*.management.log"):
                            for line in file.read_text().splitlines():
                                if "CAPITAL_RESTART_" in line:
                                    print(line)
                        if (folder / "service-status.recovery.json").exists():
                            save(out / "failure-recovery.json", read(folder / "service-status.recovery.json"))
                    for file in folder.glob("*.log"):
                        if "management" not in file.name and "facts" not in file.name:
                            print(file.name, file.read_text(errors="replace")[-350:])
                    if (folder / "service-status.recovery.json").exists():
                        cut = read(folder / "service-status.recovery.json")
                        print("Recovery", cut.get("status"), cut.get("reason"), cut.get("restore_reason"),
                              cut.get("recovery_proof"))
                    if (folder / "peer.jsonl").exists():
                        tape = [json.loads(line) for line in (folder / "peer.jsonl").read_bytes().splitlines()]
                        print("Peer", [(e["method"], e["raw_request_line"].split("?")[0], e["response_status"])
                                       for e in tape if e["method"] != "GET" or "/order?" not in e["raw_request_line"]][-28:])
                    if (folder / "service-status.json").exists():
                        summary = read(folder / "service-status.json")
                        print(summary["domains"].get("admission_rejects"), summary["domains"]["decision_refusals"],
                              summary["market"]["cuts_received"], summary["seq"])
                        (out / "failure-status.json").write_text(json.dumps(summary, indent=2))
                        rows = db.cursor()
                        rows.execute("SELECT event_type FROM myrmeon_journal.journal_events ORDER BY sequence DESC LIMIT 9")
                        print([k for k, in rows.fetchall()])
                    raise


if __name__ == "__main__":
    main()
