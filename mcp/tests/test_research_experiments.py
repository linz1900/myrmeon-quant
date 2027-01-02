"""Offline proofs for the experiment journal, prediction segments and holdout tool."""
from copy import deepcopy
from decimal import Decimal
import hashlib
import json
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

import myrmeon_mcp_experiments as exp
import myrmeon_mcp_segments as segments
import myrmeon_mcp_workbench as wb
from myrmeon_mcp_rustbridge import BridgeError
from myrmeon_mcp_schema import validate, SchemaViolation

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "tools/research/polymarket"))
import holdout
import replay_segments


class Experiments(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        self.product = SimpleNamespace(state=root / "alice", data_root=root, principal="alice")
        self.report = root / "research-reports/topic/a.md"
        self.report.parent.mkdir(parents=True)
        self.report.write_bytes(b"analysis")
        ref = {"id": "topic/a.md", "sha256": hashlib.sha256(b"analysis").hexdigest()}
        self.ledger = Mock()
        self.ledger.iter_tasks.return_value = []
        self.row = dict(market="prediction", contract="C", direction="Up", hypothesis="test",
                        parameter_version="v1", parameters={"threshold": "0.5"}, status="COMPLETE",
                        window={"start_utc": "2026-01-01T00:00:00Z", "end_utc": "2026-01-02T00:00:00Z"},
                        sources=[ref], execution="estimates", fees="included", slippage="unknown", latency="unknown",
                        initial_capital="100", metrics={"ending": "93"}, result="93", sample_size=3,
                        report=ref, evidence=[ref], task_ids=[])

    def register(self, **args):
        row = {**self.row, **args}
        validate(exp.SCHEMAS["register_research_experiment"], row)
        return exp.register(self.product, row, self.ledger)["experiment"]

    def read_report(self, key, **options):
        args = dict(experiment_id=key, **options)
        validate(exp.SCHEMAS["read_research_report"], args)
        return exp.call(self.product, "read_research_report", args, self.ledger)

    def test_report_pages_keep_original_utf8_and_newlines(self):
        text = "\ufeff# 研究 📊\r\n\r\nline\n" * 350
        raw = text.encode("utf-8")
        self.report.write_bytes(raw)
        ref = dict(id="topic/a.md", sha256=hashlib.sha256(raw).hexdigest())
        key = self.register(report=ref, evidence=[])["experiment_id"]
        pages, offset = [], 0
        while offset is not None:
            page = self.read_report(key, offset=offset)
            self.assertEqual(page["experiment_id"], key)
            self.assertEqual(page["report_id"], ref["id"])
            self.assertEqual(page["sha256"], ref["sha256"])
            self.assertEqual(page["integrity"], "VERIFIED")
            self.assertEqual(page["total_chars"], len(text))
            self.assertEqual(page["offset"], offset)
            self.assertEqual(page["limit"], 2048)
            self.assertEqual(page["markdown"], text[offset:offset + 2048])
            pages.append(page["markdown"])
            offset = page["next_offset"]
            self.assertTrue(offset is None or offset == page["offset"] + 2048)
        self.assertEqual("".join(pages).encode("utf-8"), raw)
        self.assertEqual(self.read_report(key, offset=len(text))["markdown"], "")
        with self.assertRaisesRegex(BridgeError, "INVALID_REPORT_OFFSET"):
            self.read_report(key, offset=len(text) + 1)

    def test_report_rechecks_each_page_and_rejects_missing_or_invalid_bytes(self):
        key = self.register()["experiment_id"]
        self.assertEqual(self.read_report(key, limit=1)["next_offset"], 1)
        for raw, reason in ((b"modified", "HASH_MISMATCH"), (b"x" * (exp.REPORT_BYTES + 1), "TOO_LARGE")):
            self.report.write_bytes(raw)
            with self.assertRaisesRegex(BridgeError, reason):
                self.read_report(key, offset=1)
        self.report.rename(self.report.with_suffix(".bak"))
        with self.assertRaisesRegex(BridgeError, "MISSING"):
            self.read_report(key)
        self.report.write_bytes(b"\xff")
        invalid = dict(id="topic/a.md", sha256=hashlib.sha256(b"\xff").hexdigest())
        key = self.register(report=invalid, evidence=[])["experiment_id"]
        with self.assertRaisesRegex(BridgeError, "RESEARCH_REPORT_INVALID_UTF8"):
            self.read_report(key)

    def test_report_requires_registered_owner_and_no_path(self):
        preview = self.register(preview=True)
        key = preview["experiment_id"]
        with self.assertRaisesRegex(BridgeError, "EXPERIMENT_NOT_FOUND"):
            self.read_report(key)
        self.register()
        for options in (dict(path="topic/a.md"), dict(report_id="topic/a.md"), dict(offset=-1),
                        dict(limit=0), dict(limit=4097), dict(ledger_page={"evidence": 0})):
            with self.assertRaises(SchemaViolation):
                self.read_report(key, **options)
        self.product.principal = "other"
        with self.assertRaisesRegex(BridgeError, "EXPERIMENT_INTEGRITY_FAILED"):
            self.read_report(key)
        self.product.principal = "alice"
        path = self.product.state / "experiments" / (key + ".json")
        row = json.loads(path.read_text(encoding="utf-8"))
        row["report"]["id"] = "other.md"
        path.write_text(json.dumps(row), encoding="utf-8")
        with self.assertRaisesRegex(BridgeError, "EXPERIMENT_INTEGRITY_FAILED"):
            self.read_report(key)

    def test_report_dispatch_requires_research_without_recovery(self):
        import myrmeon_mcp_server as server
        args = dict(experiment_id=self.register()["experiment_id"])
        instance = SimpleNamespace(local_workbench=False, grants=Mock(), product=self.product,
                                   ensure_recovered=Mock(), ledger=self.ledger)
        instance._authorize = server.ManagementFacade._authorize.__get__(instance)
        self.product.call = server.product.Product.call.__get__(self.product)
        with patch.object(server, "facade", return_value=instance), \
                patch.object(server.session_entry, "installation_alert", return_value=None):
            result = server._dispatch_selected("read_research_report", args)
            self.assertEqual(result.structured_content["markdown"], "analysis")
            instance.grants.require_capabilities.assert_called_once_with(("research",))
            instance.grants.require_capabilities.side_effect = server.PolicyError("PERMISSION_DENIED", "research")
            with self.assertRaises(server.PolicyError):
                server._dispatch_selected("read_research_report", args)
            instance.ensure_recovered.assert_not_called()

    def test_mixed_evidence_keeps_unknown_columns_and_independent_research(self):
        import myrmeon_mcp_studies as api
        data = b"published,temp,rain,note,bid,ask\n900,2,.2,dry,4,5\n1200,4,.3,storm,6,7\n"
        source = self.report.with_name("weather.csv")
        source.write_bytes(data)
        ref = dict(id="topic/weather.csv", sha256=hashlib.sha256(data).hexdigest())
        mapping = dict(evidence=0, time="published", time_unit="ms", events=[dict(at_ns=1000000000)],
                       series=[dict(field="temp", type="numeric", unit="C"),
                               dict(field="rain", type="probability"),
                               dict(field="note", type="category"),
                               dict(field="missing", type="numeric"),
                               dict(type="book", name="price", bid="bid", ask="ask")])
        row = self.register(evidence=[ref], parameters={"event_mapping": mapping})
        args = dict(experiment_id=row["experiment_id"])
        def review(**opts):
            params = {**args, **opts}
            validate(api.SCHEMAS["read_event_study"], params)
            return api.call(self.product, "read_event_study", params, self.ledger)
        view = review()
        self.assertIsNone(view["side"])
        self.assertEqual(view["anchor"], "EVENT")
        self.assertEqual(view["sources"], ["temp · C", "rain", "price"])
        self.assertEqual(view["layers"][0]["points"], [[-.1, 2], [.2, 4]])
        self.assertEqual(view["aggregate"]["bins"][6]["mean"], 2)
        self.assertEqual([s["reason"] for s in view["omitted"]], ["UNKNOWN_TYPE", "MISSING_FIELD"])
        self.assertTrue(review(series="price")["aggregate"]["unsigned"])
        unavailable = review(mapping={**mapping, "series": [dict(field="note", type="text")]})
        self.assertIsNone(unavailable["aggregate"])
        self.assertEqual(unavailable["layers"], [])
        self.assertEqual(unavailable["mapping_source"], "REQUEST")
        for bad in (dict(time_unit="auto"), dict(evidence=-1), dict(evidence=2), dict(time="absent")):
            with self.assertRaises(BridgeError):
                review(mapping={**mapping, **bad})
        self.assertEqual(exp.call(self.product, "read_research_experiment", args, self.ledger)["experiment"], row)
        self.assertEqual(source.read_bytes(), data)
        source.write_bytes(data+b"\n")
        with self.assertRaisesRegex(BridgeError, "EVENT_EVIDENCE_UNVERIFIED"):
            review()

    def test_adhoc_json_mapping_preserves_existing_experiment(self):
        import myrmeon_mcp_studies as api
        records = [{"t": 1000, "x": 1}, {"t": 2000, "x": 2}]
        for ext, data in (("json", json.dumps(records)), ("jsonl", "\n".join(map(json.dumps, records)))):
            source = self.report.with_name("data."+ext)
            source.write_bytes(data.encode())
            ref = dict(id="topic/"+source.name, sha256=hashlib.sha256(data.encode()).hexdigest())
            row = self.register(evidence=[ref])
            mapping = dict(evidence=0, time="t", time_unit="us", events=[dict(at_ns=1500000)],
                           series=[dict(field="x", type="numeric")])
            args = dict(experiment_id=row["experiment_id"], mapping=mapping)
            view = api.call(self.product, "read_event_study", args, self.ledger)
            self.assertEqual(view["layers"][0]["points"], [[-.0005, 1], [.0005, 2]])
            self.assertEqual(exp.load(self.product, row["experiment_id"]), row)

    def test_event_files_keep_valid_series_when_one_is_unknown_or_invalid(self):
        import myrmeon_mcp_studies as api
        path = self.report.with_name("mixed.events.json")
        path.write_text(json.dumps(dict(schema="myrmeon-event-series/1", clock="available_at_ns",
            events=[dict(at_ns=4, side="BUY", status="entered")],
            series=[dict(kind="PROBABILITY", name="bad", points=[[2,.5], [4, 1.1]]),
                    dict(kind="TEXT",name="news",points=[[3, "headline"]]),
                    dict(kind="PRICE",name="price",points=[[2, 1], [4, 2]])])))
        ref = dict(id="topic/mixed.events.json", sha256=hashlib.sha256(path.read_bytes()).hexdigest())
        row = self.register(evidence=[ref])
        view = api.call(self.product, "read_event_study", dict(experiment_id=row["experiment_id"]), self.ledger)
        self.assertEqual(view["sources"], ["price"])
        self.assertEqual(len(view["omitted"]), 2)
        self.assertEqual(view["aggregate"]["bins"][6]["mean"], 10000)

    def test_registered_event_evidence(self):
        import myrmeon_mcp_studies as api
        path = self.report.with_name("example.events.json")
        doc = dict(schema="myrmeon-event-series/1", clock="available_at_ns", events=[
            dict(at_ns=1000000000, side="BUY", status="entered", result="lost"),
            dict(at_ns=2000000000, side="SELL", status="skipped")], series=[
                dict(kind="INDICATOR", name="signal", points=[[1, -1], [1000000000, 0]]),
                dict(kind="BOOK", name="book", points=[[999, 9, 11], [1000000000, 10, 12]])])
        path.write_text(json.dumps(doc))
        ref = {"id": "topic/" + path.name, "sha256": hashlib.sha256(path.read_bytes()).hexdigest()}
        eid = self.register(evidence=[ref])["experiment_id"]
        def read(**options):
            args = dict(experiment_id=eid, **options)
            validate(api.SCHEMAS["read_event_study"], args)
            return api.call(self.product, "read_event_study", args, self.ledger)
        self.assertEqual(read(group="lost")["aggregate"]["bins"][6]["mean"], 1)
        self.assertEqual(read(series="book")["aggregate"]["bins"][6]["median"], 1000)
        self.assertEqual(read(offset=1)["side"], "SELL")
        with self.assertRaises(BridgeError):
            read(run_id="d"*64)
        path.write_text("{}")
        with self.assertRaises(BridgeError):
            read()

    def test_immutable_preview_retry_links_and_ownership(self):
        self.register(preview=True)
        self.assertFalse(self.product.state.exists())
        first = self.register()
        self.assertEqual(first, self.register())
        second = self.register(parent_id=first["experiment_id"], parameters={"threshold": ".6"})
        self.assertEqual(second["lineage_id"], first["experiment_id"])
        self.assertNotEqual(first["parameter_sha256"], second["parameter_sha256"])
        self.assertEqual(exp.load(self.product, first["experiment_id"]), first)
        other = SimpleNamespace(principal="bob", state=self.product.state.parent / "bob")
        with self.assertRaises(BridgeError):
            exp.load(other, first["experiment_id"])
        self.ledger.get_task.return_value = {"principal": "bob", "task_type": "BACKTEST"}
        with self.assertRaises(BridgeError):
            self.register(task_ids=["task-111"])
        self.ledger.get_task.return_value["principal"] = "alice"
        self.register(task_ids=["task-111"])
        self.assertFalse(exp.timeline(self.product, {"task_id": "task-11"}, self.ledger)["experiments"])
        self.ledger.create_task.assert_not_called()

    def test_archived_entries_explicit_groups_and_integrity(self):
        import zipfile
        target = self.report.with_suffix(".zip")
        with zipfile.ZipFile(target, "w") as z:
            z.writestr("summary.csv", "irrelevant,headers\n1,2\n")
            z.writestr("one.csv", "sample,rule,mode,slot,market,asset,up,seconds,cap,qty,paid,fee,won,closed,net,locked,cash,total\n"
                       + "train,pull,base,1,007,x,0,12.5,1,2,0.80,0.01,1,44,1.19,0,2.19,2.19\n"*21
                       + "test,pull,base,2,008,x,1,13,1,2,0.80,0.01,1,45,1.19,0,2.19,2.19\n")
        ref = dict(id="topic/a.zip", sha256=hashlib.sha256(target.read_bytes()).hexdigest())
        item = self.register(evidence=[ref])
        def read(**q):
            args = {"experiment_id": item["experiment_id"], "ledger_page": {"evidence": 0, **q}}
            validate(exp.SCHEMAS["read_research_experiment"], args)
            return exp.call(self.product, "read_research_experiment", args, self.ledger)
        choices = read()
        self.assertEqual(choices["rows"], [])
        self.assertEqual([g["count"] for g in choices["groups"]], [21, 1])
        key = choices["groups"][0]["id"]
        self.assertEqual(len(read(group=key)["rows"]), 20)
        last = read(group=key, offset=20)["rows"]
        self.assertEqual([(r["sample"], r["market"], r["paid"]) for r in last], [("train", "007", "0.80")])
        with self.assertRaises(BridgeError):
            read(group="0"*64)
        with self.assertRaises(SchemaViolation):
            read(path="../other.zip")
        target.write_bytes(b"changed")
        with self.assertRaises(BridgeError):
            read(group=key)

    def test_cursor_ties_more_than_fifty_and_filters(self):
        with patch.object(exp.time, "time_ns", return_value=100):
            keys = {self.register(status="SKIPPED", parameters={"n": n})["experiment_id"] for n in range(53)}
        self.ledger.iter_tasks.return_value = [
            dict(principal=name, task_type="BACKTEST", task_id=f"task-{name}", state="SUCCEEDED", created_at_ns=100)
            for name in ("alice", "bob")]
        query = {"source": "ALL", "limit": 13}
        seen = []
        while True:
            result = exp.timeline(self.product, query, self.ledger)
            seen.extend(r.get("experiment_id") or r["task_id"] for r in result["experiments"])
            if not result["before"]:
                break
            query["before"] = result["before"]
        self.assertEqual(seen, sorted(keys | {"task-alice"}, reverse=True))

    def test_pins_missing_traversal_and_invalid_dates(self):
        for path in ("../report.md", "/report.md", "a\\b.md", "C:/x.md", "x.md:stream"):
            with self.assertRaises(BridgeError):
                self.register(report={**self.row["report"], "id": path})
        with self.assertRaises(BridgeError):
            self.register(window={**self.row["window"], "start_utc": "2026-01-01"})
        row = self.register()
        self.report.write_bytes(b"different")
        self.assertEqual(exp.integrity(self.product, row)["report"], "HASH_MISMATCH")
        with self.assertRaises(BridgeError):
            self.register(status="FAILED")
        self.report.unlink()
        self.assertEqual(exp.integrity(self.product, row)["report"], "MISSING")

    def test_segment_scope_and_payout(self):
        with self.assertRaises(SchemaViolation):
            validate(segments.SCHEMAS["record_prediction_books"],
                     dict(capture_id="../escape", market="btc-15m", seconds=1, ws="other"))
        with self.assertRaises(BridgeError):
            segments.select(self.product, self.product.state, {"status": "PARTIAL"}, [])
        scope = {"venue": "polymarket", "product": "PREDICTION_CLAIM", "instrument": "pm." + "a"*64}
        target = dict(target_id="book", execution_scope=scope, base=scope["instrument"], quote="pUSD",
                      fee_bps=500, capital="100")
        with self.assertRaises(BridgeError):
            wb.register_target(self.product, {**target, "base": "other"})
        for evidence in ("", "  "):
            with self.assertRaises(BridgeError):
                wb.register_target(self.product, {**target, "prediction_settlement": {
                    "available_at_ns": 100, "payout_per_share": "1", "evidence": evidence}})

    def test_rolling_windows_use_new_market_and_stop_at_deadline(self):
        folder = self.product.state
        folder.mkdir()
        for asset in ("btc", "eth"):
            args = dict(capture_id="bounded", market=asset + "-15m", seconds=30, outcome="Up")
            (folder / "request.json").write_text(json.dumps(args), encoding="utf8")
            clock = [890]
            def advance(seconds):
                clock[0] += seconds
            def resolve(host, route, params):
                return {"id": str(int(clock[0])), "slug": route.split("/")[-1]}, {}
            def capture(command, **kwargs):
                duration = int(command[command.index("--seconds") + 1])
                deadline = int(command[command.index("--deadline-ns") + 1])
                advance(duration)
                self.assertEqual(int(clock[0] * segments.SECOND), deadline)
                return SimpleNamespace(returncode=0)
            with (patch.object(segments.time, "time_ns", side_effect=lambda: int(clock[0] * segments.SECOND)),
                  patch.object(segments.time, "sleep", side_effect=advance),
                  patch("myrmeon_mcp_polymarket.read_public", side_effect=resolve) as public,
                  patch.object(segments.subprocess, "run", side_effect=capture) as reader):
                segments.record(folder, folder)
                self.assertEqual([call.args[1].split("/")[-1] for call in public.call_args_list],
                                 [asset + "-updown-15m-0", asset + "-updown-15m-900"])
                self.assertEqual([c.args[0][-2] for c in reader.call_args_list], ["890", "900"])
                self.assertEqual(clock[0], 920)
                self.assertEqual(len(segments.status(folder)["windows"]), 2)

    def test_native_archive_gap_requires_new_snapshot(self):
        rows = []
        for seq, channel in enumerate(["BOOK_SNAPSHOT", "disconnect", "BOOK_DELTA", "BOOK_SNAPSHOT"], 1):
            event = dict(channel=channel, source_generation=1, source_sequence=seq, occurrence=str(seq),
                         available_at_ns=seq, binding={}, rules_version="1", provenance="test", continuity="COMPLETE",
                         payload={"asks": [dict(price=".6", qty="2")], "bids": [dict(price=".4", qty="2")]})
            row = dict(raw_seq=seq, raw_session="capture", event=event,
                       schema="disconnect" if seq == 2 else replay_segments.EVENT)
            rows.append(json.dumps(row).encode())
        report = dict(first_seq=1, session="capture", readback={"content_sha256": hashlib.sha256(b"".join(rows)).hexdigest()})
        with patch.object(replay_segments, "records", return_value=rows):
            spans, excluded, _ = replay_segments.scan(None, report, 1)
        self.assertEqual([s["first_raw_seq"] for s in spans], [1, 4])
        self.assertEqual(excluded[-1]["reason"], "WAITING_FOR_COMPLETE_SNAPSHOT")


def event(second, **values):
    stamp = second * holdout.SECOND
    return dict(occurred_at_ns=stamp, received_at_ns=stamp, available_at_ns=stamp, **values)


class Validation(unittest.TestCase):
    def setUp(self):
        self.rules = dict(discovery=[2000*holdout.SECOND, 3000*holdout.SECOND], holdout=[0, 2000*holdout.SECOND],
                          max_age_ns=15*holdout.SECOND, pullback="0.05", minimum="0.5")
        self.market = dict(id="m1", open_ns=0, mode="continuous", fee_rate="0.05",
                           observations=[event(290, price=".65"), event(419, price=".55")],
                           books=[event(t, kind="snapshot", seq=i, continuity="COMPLETE", asks=[[".55", "2"], [".56", "1"]])
                                  for i, t in enumerate([422, 482])],
                           settlement={"available_at_ns": 910*holdout.SECOND, "payout": "1", "evidence": "controlled"})

    def test_freeze_visibility_gaps_and_partial_depth(self):
        with self.assertRaises(ValueError):
            holdout.freeze({**self.rules, "holdout": [0, 2001*holdout.SECOND]})
        lock = holdout.freeze(deepcopy(self.rules))
        lock["rules"]["minimum"] = ".1"
        with self.assertRaises(ValueError):
            holdout.evaluate(lock, [self.market])
        lock = holdout.freeze(self.rules)
        results = holdout.evaluate(lock, [self.market])["scenarios"]
        self.assertEqual(len(results), 32)
        base = results["all/7/fixed5/0/2"]
        self.assertEqual(base["counts"]["PARTIAL"], 1)
        self.assertGreater(base["cash"], results["all/7/fixed5/0.01/2"]["cash"])
        self.assertEqual(base["cash"], Decimal(100) + base["net_realized"])
        self.market["books"].insert(1, event(425, kind="gap"))
        results = holdout.evaluate(lock, [self.market])["scenarios"]
        self.assertEqual(results["all/7/fixed5/0/10"]["counts"]["NO_VISIBLE_BOOK"], 1)
        self.assertEqual(results["paired/8/fixed5/0/10"]["samples"], 0)
        self.market["observations"][1]["available_at_ns"] = 421*holdout.SECOND
        self.assertEqual(holdout.signal(self.market, self.rules), "MISSING_SIGNAL")

    def test_no_unconfirmed_profit_or_duplicated_cash(self):
        del self.market["settlement"]
        asks = [(Decimal(".5"), Decimal(100))]
        rows = [(n, {**self.market, "id": str(n)}, asks) for n in range(50)]
        report = holdout.account(rows, True, Decimal(0), 100)
        self.assertGreater(report["counts"]["INSUFFICIENT_CASH"], 0)
        self.assertEqual(report["cash"] + report["committed_cost"], 100)
        self.assertEqual(report["settled"], 0)
        self.assertIsNone(report["win_rate"])
        self.assertLessEqual(holdout.account(rows[:1], False, Decimal(0), 100)["committed_cost"], 5)
