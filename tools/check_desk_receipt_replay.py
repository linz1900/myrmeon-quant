"""Recover stopped Spot ownership on a new Journal, with and without the last receipt."""
from contextlib import closing, nullcontext
import json
import subprocess

from check_spot_archive_service import (ArchivePeer, child, configure, database, EXE, FLAGS, read,
                                        require, save, synthetic_lease, verify_journal, wait_for)
from check_supervised_execution import cli
from desk_extension_boundary import ExtensionBoundary
from spot_archive_custody import LAUNCH


class SettlementBoundary(ExtensionBoundary):
    """Hold every copy of the last durable recovery ACK on the loopback Journal wire."""

    def __init__(self, stream, prefix):
        super().__init__()
        self.target = (stream, prefix + 1, prefix)
        self.held = None

    def _hold_expiry(self, batch):
        return False

    def _matches(self, ack):
        if (ack["stream_id"], ack["epoch"], ack["durable_prefix"]) != self.target:
            return False
        with self._lock:
            self.held = ack
        return True

    def check(self, db, prefix, previous, cut, stream):
        require(self.ack_held.wait(15), "missing durable settlement acknowledgement")
        rows = verify_journal(db, prefix, previous, cut, stream_id=stream)
        assert self.held["received_prefix"] == prefix and self.held["verified_digest"] == rows[-1][3]
        print(f"RV1 settlement reply withheld prefix={prefix} digest={rows[-1][3]}", flush=True)
        return rows


def opening_digest(funding):
    # Independent expectation for an opening with fully allocated USDT and no trade.
    strategies = []
    for name, allocation in sorted(funding["books"].items()):
        assets = dict(balances=[dict(asset="USDT", free=allocation["cash"], reserved="0")])
        strategies.append(dict(strategy=name, book=dict(assets=assets, lots=[], realized_pnl="0",
                                                       fees_paid="0", lifetime_bought="0", lifetime_sold="0")))
    return cli["_desk_digest"](dict(schema="myrmeon-ledger-state/2", strategies=strategies,
                                    unallocated=[dict(asset="USDT", amount="0")], suspense=[]))


def venue_rows(peer, *, late_manual=False):
    # Only venue-side data supplies the account statement, even when a receipt is missing.
    with peer.lock:
        assert not any(fills for _, fills in peer.orders.values())
        rows = [dict(order) for order, _ in peer.orders.values()]
    assert len(rows) == (4 if late_manual else 3)
    assert len({o["orderId"] for o in rows}) == len({o["clientOrderId"] for o in rows}) == len(rows)
    terms = dict(symbol="BTCUSDT", type="LIMIT", timeInForce="GTC", side="BUY", origQty="0.05",
                 executedQty="0", price="105", status="NEW")
    assert all(terms.items() <= row.items() for row in rows)
    opens = [dict(terms, orderId=o["orderId"], clientOrderId=o["clientOrderId"],
                  orderListId=-1, updateTime=o["transactTime"]) for o in rows]
    opens.sort(key=lambda o: o["orderId"])
    # One external order repeats the last alias and economics, never its native key.
    opens.append(dict(opens[-1], orderId=opens[-1]["orderId"] + 1))
    return opens


def archive_inputs(retained, opens, *, deferred=False):
    digest = cli["_desk_digest"]
    bundle = retained["funding"]
    opening = bundle["opening"]["body"]
    # The peer assigns ascending native IDs in placement order. Resolve both
    # desk tickets by their own request and ACK, never by their shared book.
    late_manual = len(opens) == 5
    assert len(opens) in (4, 5) and opens[-1] == dict(opens[-2], orderId=opens[-2]["orderId"] + 1)
    assert len({o["orderId"] for o in opens}) == len(opens)
    count = len(retained["origins"])
    assert count in ((3, 4) if late_manual else (2, 3))
    placement = ["mixed-manual", "A", "B", "late-manual"][:count]
    schedule = ["A", "mixed-manual", *placement[2:]]
    by_id = {r["ack"]["venue_order_id"]: r for r in retained["origins"]}
    assert len(by_id) == count and set(by_id) == {str(o["orderId"]) for o in opens[:count]}
    origins = {}
    for name, row in zip(placement, opens[:count], strict=True):
        record = by_id[str(row["orderId"])]
        assert record["ack"]["client_order_id"] == row["clientOrderId"]
        owner = record["owner"]
        if name in ("A", "B"):
            assert owner["kind"] == "STRATEGY" and owner["book"] == name
        else:
            assert owner["kind"] == "PERSONAL" and owner["book"] == "desk-tickets"
            assert owner["request_id"] == owner["request"]["request_id"] == name
        origins[name] = dict(body=record, pin=digest(record))
    start = max(o["updateTime"] for o in opens)
    links = bundle["links"]
    last = links[-1]["body"]["event"]["payload"]
    action = last["command"]["action"]
    if action in ("ALLOCATE", "REVOKE"):
        from spot_receipt_principal import projected_cash
        opening, allocated = projected_cash(bundle)
        assert max(o["updateTime"] for o in opens[:3]) < allocated
        if late_manual:
            assert allocated < opens[3]["updateTime"]
            if "late-manual" in origins:
                assert origins["late-manual"]["body"]["capital_head"] == links[5]["pin"]
        if action == "REVOKE":
            assert len(links) == 7 and count == 4 and last["authority_time_ms"] > start
            start = last["authority_time_ms"]
        else:
            assert len(links) == 6 and links[5]["pin"] == bundle["head"]
            start = max(start, allocated)
    else:
        assert not late_manual
    free, locked = ("9973.75", "26.25") if late_manual else ("9979", "21")
    ledger = opening_digest(opening)
    history = [dict(row, time=row["updateTime"], cummulativeQuoteQty="0") for row in opens]
    symbols = dict(BTCUSDT=dict(allOrders=history, myTrades=[]), ETHUSDT=dict(allOrders=[], myTrades=[]))
    scope = dict(account="synthetic", native_account_uid=7819, product="SPOT", venue="binance")
    cuts, inputs = [], []
    for seq in range(1, len(schedule) + 3):
        at = start + seq
        wallet = dict(uid=7819, accountType="SPOT", canTrade=True, openOrdersComplete=True, openOrderCount=len(opens),
                      nextCursor=None, makerCommission=10, takerCommission=10, updateTime=at,
                      balances=[dict(asset="USDT", free=free, locked=locked),
                                dict(asset="BTC", free="0", locked="0"), dict(asset="ETH", free="0", locked="0")])
        statement = None if seq == 1 else dict(schema="myrmeon-spot-statement/1", scope=scope,
                                                from_id=0, through_ms=at, symbols=symbols)
        cuts.append(dict(wallet=wallet, opens=opens, statement=statement))
        inputs.append(dict(sequence=seq, action="QUARANTINE" if seq == 1 else "DISCOVER",
                           ledger=ledger, orders=[], wallet=digest(wallet), opens=digest(opens),
                           history=digest(statement) if statement else None,
                           origins=[origins[name] for name in schedule[:max(0, seq - 2)]]))
    archive = dict(schema="myrmeon-controlled-spot-archive/1", funding=dict(pin=digest(bundle), body=bundle),
                   cuts=inputs)
    if "B" in origins:
        from desk_receipt_fills import extend
        extend(archive, cuts, opens, origins, opening, deferred=deferred)
    return archive, cuts, opening


def check_holds(report, cut, opens, ack_count, *, deferred=False):
    from desk_receipt_fills import expected_resources
    seq = cut["sequence"]
    assert (cut["action"] == "SETTLE") == (seq == ack_count + 6)
    initial = 5 if deferred else 2
    discovery = [opens[1], opens[0], *opens[2:ack_count]]
    assert [r["body"]["ack"]["venue_order_id"] for r in cut["origins"]] == [
        str(o["orderId"]) for o in discovery[:max(0, seq - initial)]]
    expected = {str(o["orderId"]): ("EXTERNAL", None) for o in opens}
    # The venue can report a partial fill before the owner is known.
    first_fill = 3 if deferred else ack_count + 3
    partial = str(opens[2]["orderId"]) if seq >= first_fill else None
    for claim in cut["origins"]:
        body = claim["body"]
        owner = body["owner"]
        native = body["ack"]["venue_order_id"]
        expected[native] = (owner["kind"], owner["book"])
    for paid in cut["orders"]:
        assert expected.pop(str(paid["orderId"]))[1] in ("A", "B")
    obligations = report["spot_responsibilities"]
    actual = {r["native_key"]["native_id"]: (r["attribution"], r["book"]) for r in obligations}
    assert report["external_order_count"] == len(obligations) == len(actual)
    assert actual == expected, (actual, expected)
    for unmatched in opens[ack_count:]:
        assert actual[str(unmatched["orderId"])] == ("EXTERNAL", None)
    for row in obligations:
        native = row["native_key"]["native_id"]
        assert row["native_key"] == dict(account="synthetic", native_account_uid=7819, product="SPOT",
                                         venue="binance", instrument="BTCUSDT", native_id_type="ORDER_ID",
                                         native_id=native)
        amounts = (("3.15", "0.00315", "3.15315") if native == partial
                   else ("5.25", "0.00525", "5.25525"))
        assert row["asset"] == "USDT" and (row["principal"], row["fee_hold"], row["required_hold"]) == amounts, row
    amounts = expected_resources(seq, len(opens), ack_count, deferred=deferred)
    assert report["resources"]["USDT"] == amounts, (seq, report["resources"]["USDT"], amounts)
    assert report["ledger_digest"] == cut["ledger"] and not report["liability_recovered"]
    assert not report["can_recheck_personal"] and not report["narrow_personal_recovery_eligible"]


def reject_bad_capital(command, lane, observer, archive, service, db, reader, start):
    """Re-pin the archive so that every refusal exercises the inner capital proof."""
    digest = cli["_desk_digest"]
    try:
        for fault in ("missing allocation", "wrong receipt", "swapped cash", "premature owner",
                      "intermediate substitution", "changed decision", "changed proposal", "late admission"):
            altered = json.loads(json.dumps(archive))
            funding = altered["funding"]["body"]
            links = funding["links"]
            if fault == "missing allocation":
                del links[1]
            elif fault == "wrong receipt":
                last = links[-1]
                last["body"]["receipt"]["event_id"] = links[-2]["body"]["receipt"]["event_id"]
                last["pin"] = funding["head"] = digest(last["body"])
            elif fault == "swapped cash":
                opening = funding["opening"]
                books = opening["body"]["books"]
                books["A"]["cash"], books["B"]["cash"] = books["B"]["cash"], books["A"]["cash"]
                opening["pin"] = digest(opening["body"])
            for cut in altered["cuts"]:
                for claim in cut["origins"]:
                    body = claim["body"]
                    owner = body["owner"]
                    if owner["book"] == "A":
                        if fault == "intermediate substitution" and cut["sequence"] == 3:
                            body["capital_head"] = links[2]["pin"]
                        elif fault == "changed decision":
                            owner["decision"] = "1" * 64
                        elif fault == "changed proposal":
                            owner["proposal_digest"] = "2" * 64
                        elif fault == "late admission":
                            body["admission_revision"] = links[4]["body"]["event"]["financial_revision"]
                    if owner["book"] == "B":
                        if fault == "wrong receipt":
                            body["capital_head"] = funding["head"]
                        elif fault == "premature owner":
                            body["capital_head"] = links[-2]["pin"]
                    claim["pin"] = digest(body)
            altered["funding"]["pin"] = digest(funding)
            save(lane / "recovery-input.json", altered)
            recovery = dict(service["recovery"], controlled_spot_archive_sha256=digest(altered))
            save(lane / "service.json", dict(service, recovery=recovery))
            refused = subprocess.run(command, cwd=lane, env=observer, capture_output=True, timeout=15,
                                     creationflags=FLAGS)
            assert refused.returncode == 1 and b"controlled Spot capital history mismatch" in refused.stderr, fault
            assert reader.check(start) == 0 and not (lane / "service-status.epoch").exists()
            verify_journal_empty(db, fault)
            print(f"PASS rejected {fault} before reads or Journal changes", flush=True)
    finally:
        save(lane / "recovery-input.json", archive)
        save(lane / "service.json", service)


def reject_bad_custody(command, lane, observer, archive, service, db, reader, start):
    """Even a perfectly re-pinned replacement config cannot supply the trusted launcher's proof."""
    digest = cli["_desk_digest"]
    try:
        for fault in ("missing custody", "different Journal", "shorter history", "repinned placement"):
            launch = dict(observer)
            altered = json.loads(json.dumps(archive))
            if fault == "missing custody":
                del launch[LAUNCH]
            elif fault == "different Journal":
                proof = json.loads(launch[LAUNCH])
                proof["predecessor"]["journal"] = "9" * 64
                launch[LAUNCH] = json.dumps(proof)
            elif fault == "shorter history":
                altered["cuts"].pop()
            else:
                # Substitute the fourth native order under the same economics, client
                # and decision. No corresponding original placement was retained.
                for cut in altered["cuts"]:
                    for entry in cut["origins"]:
                        if entry["body"]["owner"]["book"] == "B":
                            ack = entry["body"]["ack"]
                            ack["venue_order_id"] = str(int(ack["venue_order_id"]) + 1)
                            entry["pin"] = digest(entry["body"])
                # Simulate a trusted schedule compiler accepting the spoofed
                # native key. The independently sealed origin must still fail.
                proof = json.loads(launch[LAUNCH])
                proof["archive"] = digest(altered)
                launch[LAUNCH] = json.dumps(proof)
            save(lane / "recovery-input.json", altered)
            recovery = dict(service["recovery"], controlled_spot_archive_sha256=digest(altered))
            save(lane / "service.json", dict(service, recovery=recovery))
            refused = subprocess.run(command, cwd=lane, env=launch, capture_output=True, timeout=15,
                                     creationflags=FLAGS)
            require(refused.returncode == 1 and b"controlled Spot custody evidence" in refused.stderr,
                    f"{fault} was not refused by custody: {refused.stderr[-250:]!r}")
            require(reader.check(start) == 0 and not (lane / "service-status.epoch").exists(),
                    f"{fault} reached signed reads or epoch creation")
            verify_journal_empty(db, fault)
            print(f"PASS rejected {fault} before reads or Journal changes", flush=True)
    finally:
        save(lane / "recovery-input.json", archive)
        save(lane / "service.json", service)


def verify_journal_empty(db, fault):
    with closing(db.cursor()) as cursor:
        for table in ("journal_events", "journal_streams"):
            cursor.execute(f"SELECT count(*) FROM myrmeon_journal.{table}")
            count, = cursor.fetchone()
            require(count == 0, f"{fault} changed {table}")


def replay(args, original, peer, env, witness, label):
    fourth_placed = label in ("late-manual", "without-late-manual", "late-revoke")
    allocated = fourth_placed or label == "late-principal"
    opens = venue_rows(peer, late_manual=fourth_placed)
    retained = witness.read()
    ack_count = {"without-B": 2, "with-B": 3, "late-principal": 3,
                 "late-manual": 4, "without-late-manual": 3, "late-revoke": 4}[label]
    assert len(retained["origins"]) == ack_count
    deferred = getattr(args, "deferred_receipts", False)
    assert not deferred or label == "late-revoke"
    archive, cuts, opening = archive_inputs(retained, opens, deferred=deferred)
    assert ("C" in opening["books"]) == allocated
    assert (len(retained["funding"]["links"]) == 7) == (label == "late-revoke")
    assert len(cuts) == (ack_count + 6 if ack_count >= 3 else 4)
    if label == "late-revoke":
        earlier, observations, _ = archive_inputs(peer.manual_witness.read(), opens)
        try:
            peer.manual_witness.launch(earlier, observations)
        except AssertionError as exc:
            assert str(exc) == "unconfirmed final Journal evidence"
        else:
            raise AssertionError("superseded pre-revocation evidence accepted")
        print("PASS complete earlier four-ACK archive refused before launch", flush=True)
    proof = witness.launch(archive, cuts)
    root = original.parent / ("lost-" + label)
    lane = root / "replacement"
    lane.mkdir(parents=True)
    # Do not pass the original Service config, its database or worker state.
    scope = opening["scope"]
    stream = "domain:" + scope["risk_domain"]
    save(lane / "recovery-input.json", archive)
    # The original private operator and the grant-free observer are different
    # owners. A second synthetic profile has its own key on a GET-only peer.
    profile = root / "observer"
    profile.mkdir()
    observer = dict(env, LOCALAPPDATA=str(profile), XDG_DATA_HOME=str(profile), MYRMEON_OPERATOR_ROOT=str(profile))
    keys = synthetic_lease(args.bin_dir, lane, observer)
    assert keys["api_key"] != peer.credentials["api_key"]
    service_env = dict(observer, **{LAUNCH: proof})
    reply = closing(SettlementBoundary(stream, len(cuts))) if deferred else nullcontext()
    with database(root, args.pg_bin) as db, closing(ArchivePeer(keys, lane, cuts)) as reader, reply as boundary:
        db.cursor().execute("SET default_transaction_read_only = on")
        configure(lane, profile, read(root / "test.json")["pg"], reader, opening,
                  cli["_desk_digest"](archive))
        service = read(lane / "service.json")
        service["domain"].update(domain_id=scope["domain"], risk_domain=scope["risk_domain"])
        service.update(logical_run=scope["run"], timeline=scope["timeline"], client_namespace=scope["run"])
        if deferred:
            boundary.route(service)
        save(lane / "service.json", service)
        journal = read(lane / "journal.json")
        journal["timeline"] = scope["timeline"]
        save(lane / "journal.json", journal)
        previous = []
        command = [args.bin_dir / ("myrmeon-trading-service" + EXE), "--config", lane / "service.json"]
        for step in range(len(cuts) + 3):
            prefix = min(step, len(cuts))
            epoch = step + 1
            exhausted = step > len(cuts)
            external, hold = 0, ""
            start = reader.select(prefix)
            jready = lane / "journal-ready.json"
            jready.unlink(missing_ok=True)
            with child([args.bin_dir / ("myrmeon-journal" + EXE), "--config", lane / "journal.json"],
                       lane, observer, f"journal-{epoch}") as log:
                wait_for(jready, [log], lambda r: r["pid"] == log.pid, "new Journal")
                if step == 0:
                    if label in ("late-principal", "late-manual", "late-revoke") and args.expect_legacy_principal_block:
                        refused = subprocess.run(command, cwd=lane, env=service_env, capture_output=True,
                                                 timeout=15, creationflags=FLAGS)
                        assert refused.returncode == 1 and b"controlled Spot capital history mismatch" in refused.stderr
                        assert reader.check(start) == 0 and not (lane / "service-status.epoch").exists()
                        verify_journal_empty(db, label)
                        print(f"PASS old reader blocked {label} before reads or Journal changes", flush=True)
                        return
                    if label == "late-revoke" and not deferred:
                        from spot_revoke_replay import reject_changed_revoke
                        reject_changed_revoke(command, lane, service_env, archive, service,
                                              db, reader, start, verify_journal_empty)
                    if label == "late-manual":
                        from spot_receipt_manual import reject_changed_manual
                        reject_changed_manual(command, lane, service_env, archive, service,
                                              db, reader, start, verify_journal_empty)
                    if label == "late-principal":
                        from spot_receipt_principal import reject_changed_principal
                        reject_changed_principal(command, lane, service_env, archive, service,
                                                 db, reader, start, verify_journal_empty)
                    if label == "with-B":
                        reject_bad_capital(command, lane, service_env, archive, service, db, reader, start)
                        reject_bad_custody(command, lane, service_env, archive, service, db, reader, start)
                    refused = subprocess.run(command, cwd=lane, env=dict(env, **{LAUNCH: proof}),
                                             capture_output=True, timeout=15,
                                             creationflags=FLAGS)
                    assert refused.returncode == 1 and b"CREDENTIAL_ACCOUNT_DIFFERENT_RECOVERY_OWNER" in refused.stderr
                    assert reader.check(start) == 0 and not (lane / "service-status.epoch").exists()
                    verify_journal_empty(db, "private operator lease")
                    print("PASS private operator lease rejected before signed access", flush=True)
                with child(command, lane, service_env, f"service-{epoch}") as proc:
                    boot = wait_for(lane / "service-ready.json", [proc, log],
                                    lambda r: r["restore_epoch"] == epoch, "replacement Service")
                    assert boot["status"] == "BLOCKED" and boot["stopped"] and boot["durable_prefix"] == len(previous)
                    assert not boot["economic_restore_complete"] and boot["recovery_correction_end"] == prefix
                    interrupt = deferred and step == len(cuts)
                    if interrupt:
                        seen = boundary.check(db, prefix, previous, cuts[-1], stream)
                    status = wait_for(lane / "service-status.json", [proc, log],
                                      lambda r: r["pid"] == proc.pid and r["restore_epoch"] == epoch
                                      and r["live_durable_prefix"] == prefix - int(interrupt), "durable replacement")
                    assert status["gateway_stopped"] and status["gateway_claimed"] == 0
                    assert status["send_control"] == "CREDENTIAL_RECONCILIATION_ONLY"
                    if prefix == 1:
                        report = read(lane / "service-status.recovery.json")
                        assert boot["restore_reason"] == "EMPTY_SPOT_PREFIX_QUARANTINED"
                        assert report["current_epoch"] == epoch and report["verified_empty_watermark_epoch"] == 1
                        assert report["correction_end"] == 1 and report["external_order_count"] == len(opens)
                        external = report["external_order_count"]
                        assert report["account_authority"] == "NATIVE_READ_ONLY"
                        assert not report["liability_recovered"] and not report["can_recheck_personal"]
                        assert not report["narrow_personal_recovery_eligible"] and not any(report["recovery_proof"].values())
                    elif prefix >= 2:
                        report = read(lane / "service-status.recovery.json")
                        assert report["stream_id"] == stream and report["current_epoch"] == epoch
                        assert report["durable_digest"] == previous[-1][3] and report["durable_prefix"] == len(previous)
                        assert report["archive_exhausted"] is exhausted and report["correction_end"] == prefix
                        check_holds(report, archive["cuts"][prefix - 1], opens, ack_count, deferred=deferred)
                        external = sum(r["attribution"] == "EXTERNAL" for r in report["spot_responsibilities"])
                        hold = f" hold={report['resources']['USDT']['effective_hold']}"
            previous = verify_journal(db, prefix, previous, cuts[prefix - 1] if prefix else None, stream_id=stream)
            if interrupt:
                assert previous == seen
                boundary.recover()
                print(f"RV1 killed before ACK delivery, unchanged SQL prefix={prefix}", flush=True)
            expected = [] if not prefix else archive["cuts"][prefix - 1]["origins"]
            if prefix:
                evidence = previous[-1][-1]["payload"].get("historical_spot_evidence", {})
                assert evidence.get("origins", []) == expected
                cut = archive["cuts"][prefix - 1]
                if cut["action"] == "SETTLE":
                    paid = evidence["settled_spot_buys"]
                    history = cuts[prefix - 1]["statement"]
                    keys_paid = sorted(cli["_desk_digest"](dict(history["scope"], instrument=o["symbol"],
                                       native_id_type="ORDER_ID", native_id=str(o["orderId"]))) for o in cut["orders"])
                    assert len(keys_paid) == 2 and paid["batch"] == paid["orders"] == keys_paid
                    assert paid["funding"] == archive["funding"] and paid["settled_ms"] == history["through_ms"]
                else:
                    assert "settled_spot_buys" not in evidence
            gets = reader.check(start, exhausted=exhausted)
            assert gets == (1 if exhausted or not prefix else 5 if prefix == 1 else 14)
            assert external == (len(opens) - len(expected) if prefix else 0)
            print(f"RV1 {label} epoch={epoch} prefix={prefix} receipts={len(expected)} "
                  f"external={external} reads={gets} writes=0{hold}", flush=True)
        require(len(previous) == len(cuts), "unverified last prefix")
    result = "4 bids, 21.021 USDT held"
    if ack_count >= 3:
        result = "A 794.7948 + 0.05 BTC, B 397.93794 + 0.02 BTC, "
        result += "15.76575 USDT held" if fourth_placed else "10.5105 USDT held"
    if label == "without-late-manual":
        result += ", unacknowledged bid and alias both EXTERNAL"
    if allocated:
        result += ", C 100 USDT, desk 8700 USDT before holds"
    if label == "late-revoke":
        result += ", grant revoked after all four ACKs"
        if deferred:
            result += ", disclosures after fee and lost settlement reply"
    print(f"PASS {label} cold Service ownership, {result}, 2 exhausted restarts", flush=True)
