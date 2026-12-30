"""Read-only synthetic claim observation across missing receipt and Journal cuts."""
import argparse
from decimal import Decimal
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time

import pg8000.dbapi
from verify import HERE, read, stop, until, write
from verify_redemption import BLOCK, COLLATERAL, LEDGER, WALLET, ObservedChain, addrtopic, run


def missing_row_copy(pg, stream, events):
    """Keep the source untouched. The recovery reader sees a copy minus one fact."""
    assert pg["host"] == "127.0.0.1" and pg["database"] == "interval_test"
    with pg8000.dbapi.connect(**pg) as source:
        source.autocommit = True
        cur = source.cursor()
        cur.execute("SELECT epoch, durable_prefix, durable_digest FROM myrmeon_journal.journal_streams "
                    "WHERE stream_id=%s", (stream,))
        heads = cur.fetchall()
        assert (1, 1, events[0]["event_id"]) in [tuple(h) for h in heads]
        assert max(head[1] for head in heads) == len(events)
        assert all(head[1] > 0 and head[2] == events[head[1] - 1]["event_id"] for head in heads)
        cur.execute("SELECT epoch, sequence, event_id, event_type, payload::text, logical_run, "
                    "auth_generation, financial_revision FROM myrmeon_journal.journal_events "
                    "WHERE stream_id=%s ORDER BY epoch, sequence", (stream,))
        rows = cur.fetchall()
        assert [json.loads(row[4]) for row in rows] == events
        assert [row[1] for row in rows] == list(range(1, len(rows) + 1))
        assert events[0]["payload"]["disposition"] == "PREDICTION_REDEMPTION_SETTLED"
        assert all(event["payload"]["disposition"] == "ACCOUNT_DIFFERENCES" for event in events[1:])
        name = "missing_claim" if len(events) == 1 else "missing_claim_with_history"
        cur.execute("CREATE DATABASE " + name)
    replica = dict(pg, database=name)
    insert = ("INSERT INTO myrmeon_journal.journal_events VALUES "
              "(%s,%s,%s,%s,%s,%s::jsonb,%s,%s,%s)")
    with pg8000.dbapi.connect(**replica) as db:
        cur = db.cursor()
        cur.execute("CREATE SCHEMA myrmeon_journal")
        cur.execute("CREATE TABLE myrmeon_journal.journal_streams (stream_id text, epoch bigint, "
                    "durable_prefix bigint, durable_digest text)")
        cur.execute("CREATE TABLE myrmeon_journal.journal_events (stream_id text, epoch bigint, "
                    "sequence bigint, event_id text, event_type text, payload jsonb, logical_run text, "
                    "auth_generation bigint, financial_revision bigint)")
        for head in heads:
            cur.execute("INSERT INTO myrmeon_journal.journal_streams VALUES (%s,%s,%s,%s)", (stream, *head))
        for row in rows[1:]:
            cur.execute(insert, (stream, *row))
        cur.execute("SELECT payload::text FROM myrmeon_journal.journal_events ORDER BY epoch, sequence")
        assert [json.loads(row[0]) for row in cur.fetchall()] == events[1:]
        db.commit()

    def return_original():
        with pg8000.dbapi.connect(**replica) as db:
            cur = db.cursor()
            cur.execute(insert, (stream, *rows[0]))
            db.commit()

    return replica, return_original


def wallet(chain, asset):
    # Independent peer transfers and gas, no Service projection or Journal input.
    receipt = chain.receipt()
    assert receipt["transactionHash"] == chain.tx and receipt["status"] == "0x1"
    burn, credit = receipt["logs"][:2]
    assert burn["address"] == LEDGER and burn["topics"][2] == "0x" + addrtopic(WALLET)
    assert credit["address"] == COLLATERAL and credit["topics"][2] == "0x" + addrtopic(WALLET)
    gas = Decimal(int(receipt["gasUsed"], 16) * int(receipt["effectiveGasPrice"], 16)) / 10**18
    remaining = {asset: Decimal(5) - Decimal(int(burn["data"][-64:], 16)) / 10**6,
                 "pUSD": Decimal(20) + Decimal(int(credit["data"], 16)) / 10**6, "POL": Decimal(2) - gas}
    assert remaining == {asset: Decimal(0), "pUSD": Decimal("21.25"), "POL": Decimal("1.997")}
    return {key: format(value, "f") for key, value in remaining.items()}


def probe(args, root, service, chain, start, entries, env):
    assert type(chain) is ObservedChain and not chain.reverted and chain.payout == 250000
    assert "controlled_redemption" not in service["venue"]
    assert service["venue"]["redemption_reconcile"]["tx"] == chain.tx
    domain = service["domain"]
    asset = service["base"]
    original_pg = service["recovery"]["pg"]
    cfg = write(root / "control.json", dict(control_addr=service["bind"], token=service["token"],
                control_token=service["control_token"], boot_file=service["boot_file"],
                mode="LIVE_CONTROLLED", scope="polymarket-" + asset))
    tape = root / "empty-trades.jsonl"
    tape.touch(exist_ok=False)
    writers = set()
    evidence = args.evidence / args.case
    evidence.mkdir()
    keys = ("pid", "writer_instance_id", "restore_epoch", "restore_reason", "restore_durable_prefix",
            "live_durable_prefix", "economic_restore_complete", "stopped", "gateway_stopped",
            "gateway_attempted", "gateway_sent", "open_orders", "fills", "unresolved_settlement")

    def status(proc, minimum=0):
        def current():
            if proc.poll() is not None:
                raise RuntimeError("Claim observer exited before status")
            result = subprocess.run([args.bin / "myrmeon-control.exe", "--config", cfg,
                                     "--action", "status", "--performance", "historical"],
                                    env=env, capture_output=True, timeout=10)
            if result.returncode:
                return None
            view = json.loads(result.stdout)
            if view["pid"] != proc.pid or view["live_durable_prefix"] < minimum:
                return None
            assert view["risk_domain"] == domain["risk_domain"] and view["mode"] == "LIVE_CONTROLLED"
            assert view["gateway_attempted"] == view["gateway_sent"] == view["open_orders"] == view["fills"] == 0
            assert chain.forbidden == chain.broadcasts == 0
            return view
        return until(current, "No fresh status from current claim observer", seconds=25)

    def facts():
        rows = entries()
        assert all(row["payload"].get("disposition") in
                   ("PREDICTION_REDEMPTION_SETTLED", "ACCOUNT_DIFFERENCES") for row in rows)
        return [row for row in rows if row["payload"]["disposition"] == "PREDICTION_REDEMPTION_SETTLED"]

    def record(name, view, **extra):
        if name == "settled":
            assert view["writer_instance_id"] == pending["writer_instance_id"] and view["pid"] == pending["pid"]
        else:
            assert view["writer_instance_id"] not in writers
            writers.add(view["writer_instance_id"])
        assert view["restore_epoch"] == len(writers)
        result = dict(status={k: view[k] for k in keys}, receipt_reads=chain.receipts,
                      module_reads=chain.module_reads, broadcasts=chain.broadcasts, forbidden=chain.forbidden,
                      facts=[row["event_id"] for row in facts()], performance=view.get("strategy_performance"),
                      **extra)
        write(evidence / (name + ".json"), result)
        print(args.case, name, view["restore_reason"], "epoch", view["restore_epoch"],
              "stopped", view["stopped"], view["gateway_stopped"], "facts", len(result["facts"]),
              "reads", chain.receipts, "module", chain.module_reads, flush=True)

    def witness(balances):
        cut = time.time_ns()
        statement = dict(schema="myrmeon-account-witness/1", account=domain["account"],
            risk_domain=domain["risk_domain"], venue=domain["venue"], product=domain["product"],
            cutoff_ns=cut, coverage=dict(from_ns=0, through_ns=cut, complete=True),
            balances=[dict(asset=k, free=v, locked="0") for k, v in balances.items()],
            positions=[], settlements=[])
        service["recovery"].update(venue_tape=str(tape),
            account_witness=str(write(root / "peer-state.json", statement)))
        return statement

    def replace(name, reason, statement, *, gaps=()):
        prior = entries()
        reads, modules = chain.receipts, chain.module_reads
        success = reason == "DURABLE_REPLAY_AND_VENUE_RECONCILIATION_COMPLETE"
        proc = start("myrmeon-trading-service", service, "-" + name)
        before = status(proc)
        if success and before["economic_restore_complete"]:
            until(lambda: chain.receipts >= reads + (2 if chain.withhold_receipt else 1)
                  and chain.module_reads == modules + int(not chain.withhold_receipt),
                  "No independent observation cycle after replay")
        time.sleep(1.3)
        after = status(proc)
        details = read(root / "status.recovery.json")
        stop(proc)
        diagnostic = {k: details[k] for k in ("reason", "durable_prefix", "durable_digest", "current_epoch",
                      "witness_differences", "recovery_proof", "account_authority") if k in details}
        gap = "expected 1 stored rows (absolute sequences 1..=1), found 0"
        if reason == "RESTORE_FAILED":
            assert "durable prefix gap for stream domain:" + domain["risk_domain"] in details["error"]
            assert gap in details["error"]
            diagnostic["verified_gap"] = gap
            diagnostic["reader_omitted_sequence"] = 1
            diagnostic["reader_retained_ids"] = [e["event_id"] for e in prior[1:]]
            diagnostic["reader_watermark"] = [len(prior), prior[-1]["event_id"]]
        record(name, after, witness=statement, diagnostics=diagnostic, receipt_hidden=chain.withhold_receipt,
               new_reads=chain.receipts - reads, new_module_reads=chain.module_reads - modules)
        assert before["writer_instance_id"] == after["writer_instance_id"]
        assert details["reason"] == reason
        if "current_epoch" in details:
            assert details["current_epoch"] == after["restore_epoch"]
        for view in (before, after):
            assert view["stopped"] and view["gateway_stopped"]
            assert view["restore_reason"] == reason and view["economic_restore_complete"] is success
            if not success:
                assert "strategy_performance" not in view
        journal = entries()
        assert journal[:len(prior)] == prior
        if not success:
            assert (chain.receipts, chain.module_reads) == (reads, modules)
        if reason in ("NO_DURABLE_PREFIX", "RESTORE_FAILED"):
            assert journal == prior
            return
        account, = journal[len(prior):]
        assert account["sequence"] == len(journal) == after["live_durable_prefix"]
        assert account["payload"]["disposition"] == "ACCOUNT_DIFFERENCES"
        assert account["payload"]["witness"] == statement
        assert account["payload"]["differences"] == sorted(gaps)
        assert after["unresolved_settlement"] is bool(gaps)
        assert details["account_authority"] == "EXTERNAL" and details["account_witness_configured"]
        assert details["durable_prefix"] == after["restore_durable_prefix"] == len(prior)
        assert details["durable_digest"] == prior[-1]["event_id"]
        assert details["recovery_proof"]["account_history"] is success
        assert details["witness_differences"] == sorted(gaps), details["witness_differences"]
        assert facts() == [event]
        if success:
            assert after["strategy_performance"] == original["strategy_performance"]
            assert not after["financial_reconciliation"]["unresolved"]

    chain.withhold_receipt = True
    proc = start("myrmeon-trading-service", service)
    until(lambda: chain.receipts >= 2, "No repeated missing receipt observations")
    pending = status(proc)
    assert pending["economic_restore_complete"] and entries() == []
    books = {row["strategy"]: row for row in pending["strategy_performance"]}
    assert set(books) == {"alice", "bob"} and all(Decimal(row["net_realized_pnl"]) == 0 for row in books.values())
    assert chain.module_reads == 0
    record("held", pending, receipt_hidden=True)
    if args.case == "unconfirmed":
        stop(proc)
        replace("empty-held", "NO_DURABLE_PREFIX", witness(service["balances"]))
        # A later external wallet delta and even a newly available receipt
        # cannot authorize observer work when the recovery cut is unverified.
        chain.final, chain.withhold_receipt = True, False
        replace("empty-paid", "NO_DURABLE_PREFIX", witness(wallet(chain, asset)))
        assert entries() == []
        return

    chain.withhold_receipt = False
    until(lambda: chain.unfinalized_checks >= 2, "Missing repeated non-final reads")
    assert entries() == [] and chain.module_reads == 0
    chain.final = True
    event, = until(facts, "No finalized claim", seconds=30)
    assert event["sequence"] == 1
    receipt = event["payload"]["fact"]["evidence"]
    assert receipt["status"] == "FINALIZED_REDEMPTION" and receipt["tx"] == chain.tx
    assert receipt["block_hash"] == BLOCK and receipt["wallet"] == receipt["fee_payer"] == WALLET
    assert (receipt["burned_1e6"], receipt["received_1e6"]) == ("5000000", "1250000")
    assert (receipt["fee_asset"], receipt["fee_wei"]) == ("POL", "3000000000000000")
    original = status(proc, 1)
    stop(proc)
    assert entries() == [event] and chain.module_reads == 1
    books = {row["strategy"]: row for row in original["strategy_performance"]}
    assert set(books) == {"alice", "bob"}
    for name, pnl in (("alice", "-0.3"), ("bob", "-0.2")):
        assert Decimal(books[name]["gross_realized_pnl"]) == Decimal(pnl)
        assert books[name]["net_realized_pnl"] is None
        assert "UNVALUED_REALIZED_FEE_ASSET" in books[name]["unavailable_reasons"]
    record("settled", original, attribution=event["payload"]["attribution"],
           unfinalized_reads=chain.unfinalized_checks)
    balances = wallet(chain, asset)
    complete = "DURABLE_REPLAY_AND_VENUE_RECONCILIATION_COMPLETE"
    incomplete = "VENUE_RECONCILIATION_INCOMPLETE"
    def omit_settlement(suffix):
        statement = witness(balances)
        replica, repair = missing_row_copy(original_pg, "domain:" + domain["risk_domain"], entries())
        service["recovery"]["pg"] = replica
        replace("absent-fact" + suffix, "RESTORE_FAILED", statement)
        repair()
        replace("returned-fact" + suffix, complete, statement)
        service["recovery"]["pg"] = original_pg

    omit_settlement("")
    chain.withhold_receipt = True
    for label, omitted in (("token", asset), ("cash", "pUSD"), ("fee", "POL")):
        replace("absent-" + label, incomplete, witness({k: v for k, v in balances.items() if k != omitted}),
                gaps=["missing venue balance " + omitted])
    replace("old-wallet", incomplete, witness(service["balances"]),
            gaps=[asset + " external 5, accounted 0", "pUSD external 20, accounted 21.25",
                  "POL external 2, accounted 1.997"])
    replace("absent-receipt", complete, witness(balances))
    chain.withhold_receipt = False
    replace("returned-receipt", complete, witness(balances))
    assert len(entries()) == 8
    omit_settlement("-with-history")
    assert facts() == [event] and chain.broadcasts == chain.forbidden == 0


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Assertions are required")
    parser = argparse.ArgumentParser()
    for option in ("--bin", "--pg-bin", "--output"):
        parser.add_argument(option, type=Path, required=True)
    args = parser.parse_args()
    sys.path.insert(0, str(HERE.parents[3] / "tools"))
    from check_supervised_execution import database

    args.evidence = args.output.resolve()
    args.evidence.mkdir()
    args.bin = args.bin.resolve()
    with tempfile.TemporaryDirectory(prefix="claim-cuts-") as temp:
        root = Path(temp)
        args.pg_config = root / "test.json"
        with database(root, args.pg_bin.resolve()):
            for args.case in ("unconfirmed", "settled"):
                args.output = root / args.case
                args.output.mkdir()
                run(args, 250000, reverted=False, observation=probe)
                print("PASS", args.case, "zero broadcasts or gateway attempts", flush=True)
