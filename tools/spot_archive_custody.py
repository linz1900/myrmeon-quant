"""Independent parent-held evidence for the two synthetic RV1 archive probes."""
from contextlib import closing
from dataclasses import dataclass, replace
from hashlib import sha256
import json
import os
from pathlib import Path

SCHEMA = "myrmeon-controlled-spot-custody/1"
LAUNCH = "MYRMEON_RV1_CUSTODY"
# DomainEvent::identity_json, myrmeon-domain-event/2
IDENTITY = ("schema", "domain_id", "stream_epoch", "sequence", "type", "payload_digest",
            "order_ref", "attempt_ref", "fill_ref", "financial_revision")


def canonical(value):
    return json.dumps(value, sort_keys=True, ensure_ascii=False, allow_nan=False, separators=(",", ":"))


def digest(value):
    return sha256(canonical(value).encode("utf-8")).hexdigest()


def require(ok, reason):
    if not ok:
        raise AssertionError(reason)


def unique(pairs):
    row = dict(pairs)
    require(len(row) == len(pairs), "duplicate custody field")
    return row


def commitment(predecessor, funding, origins):
    receipts = sorted(digest(row) for row in origins)
    require(receipts and len(receipts) == len(set(receipts)), "missing or duplicate placement receipt")
    return digest(dict(schema=SCHEMA, predecessor=predecessor, funding=digest(funding), receipts=receipts))


def revoke_boundary(funding, origins):
    """Bind the witnessed revocation to four earlier admissions and their original funding heads."""
    if funding.get("schema") != "myrmeon-spot-funding/2":
        return None
    links = funding["links"]
    events = [link["body"]["event"] for link in links]
    actions = [e["payload"]["command"]["action"] for e in events]
    if len(links) <= 6 and "REVOKE" not in actions:
        return None
    require(actions == ["AUTHORIZE", "ALLOCATE", "ALLOCATE", "ACTIVATE_CONTRACT", "ACTIVATE_CONTRACT",
                        "ALLOCATE", "REVOKE"], "unexpected terminal capital history")
    require(links[-1]["body"]["previous"] == links[5]["pin"]
            and digest(links[-1]["body"]) == links[-1]["pin"] == funding["head"], "unbound revocation")
    at = events[-1]["payload"]["authority_time_ms"]
    heads = {"mixed-manual": 2, "A": 3, "B": 4, "late-manual": 5}
    for row in origins:
        owner = row["owner"]
        name = owner["request_id"] if owner["kind"] == "PERSONAL" else owner["book"]
        require(name in heads, "unexpected or repeated owner before revocation")
        i = heads.pop(name)
        require(row["capital_head"] == links[i]["pin"]
                and events[i]["financial_revision"] < row["admission_revision"] < events[i + 1]["financial_revision"]
                and row["ack"]["time"]["ticks_ns"] < at * 1_000_000,
                "admission or ACK outside pre-revocation funding history")
    require(not heads, "missing pre-revocation ACK")
    return at


def verify_idle_decision(previous, row):
    """Only an accepted decision with no placement or cancel can trail this retained Spot cut."""
    # A decision or a personal admission can reserve funds before ORDER_INSTALLED.
    # A pending fill can also be RECOVERY_OBSERVED before there is any FILL_APPLIED.
    # Treat every unknown suffix as unverified, including an incomplete decision.
    require(row.get("type") == "DECISION_ACCEPTED" and isinstance(row.get("payload"), dict),
            "unretained economic change after final capture")
    data = row["payload"]
    proposal, receipt = data.get("original_proposal"), data.get("receipt")
    require(isinstance(proposal, dict) and isinstance(receipt, dict)
            and type(data.get("actions")) is int and data["actions"] == 0
            and data.get("orders") == [] and data.get("cancellations", []) == []
            and "capital_order_owner" not in data
            and isinstance(proposal.get("actions"), list)
            and all(action == {"kind": "NO_ORDER"} for action in proposal["actions"])
            and receipt.get("order_refs") == []
            and all(key in row and row[key] is None for key in ("order_ref", "attempt_ref", "fill_ref")),
            "unretained economic change or incomplete idle decision after final capture")
    require(row.get("schema") == previous["schema"] == "myrmeon-domain-event/2"
            and all(row.get(field) == previous[field] for field in
                    ("domain_id", "stream_epoch", "logical_run", "auth_generation"))
            and row.get("sequence") == previous["sequence"] + 1
            and row.get("financial_revision") == previous["financial_revision"] + 1,
            "idle decision outside original Journal sequence or writer")
    require(row.get("payload_digest") == digest(data)
            and row.get("event_id") == digest({key: row[key] for key in IDENTITY}),
            "unverified idle decision event")
    key = proposal.get("decision_key")
    require(proposal.get("schema") == "myrmeon-decision-proposal/1"
            and isinstance(row.get("strategy_instance"), str) and row["strategy_instance"]
            and isinstance(key, dict) and key.get("strategy_id") == row["strategy_instance"]
            and all(proposal.get(k) == row[k] for k in ("strategy_instance", "logical_run", "auth_generation"))
            and isinstance(data.get("payload_digest"), str) and proposal.get("payload_digest") == data["payload_digest"]
            and receipt.get("schema") == "myrmeon-decision-receipt/1"
            and receipt.get("decision_key") == data.get("decision_key") == digest(key)
            and receipt.get("disposition") == dict(disposition="ACCEPTED", code=None)
            and receipt.get("accepted_cursor") == row["sequence"]
            and receipt.get("economic_revision") == row["financial_revision"],
            "unverified idle decision proposal or receipt")


@dataclass(frozen=True)
class Retained:
    """The parent keeps the seals in memory. No digest next to a mutable file is trusted."""
    path: Path
    content: str
    predecessor: str
    origin: str
    closed: bool = False

    def read(self):
        data = self.path.read_bytes()
        require(sha256(data).hexdigest() == self.content, "retained bytes changed after original writer loss")
        return json.loads(data, object_pairs_hook=unique)

    def compare_closed(self, events, *, final):
        # Check the overlap and the final suffix. The suffix is never added
        # to the evidence available to the replacement.
        mark = json.loads(self.predecessor)
        end = mark["sequence"]
        retained = self.read()["events"]
        require(mark["kind"] == "JOURNAL" and end == len(retained) and len(events) >= end > 0
                and mark["event"] == retained[-1]["event_id"]
                and mark["journal"] == digest(retained) == digest(events[:end]),
                "retained prefix differs from the closed Journal")
        if final:
            for index in range(end, len(events)):
                verify_idle_decision(events[index - 1], events[index])
        tail = [row["type"] for row in events[end:]]
        print(f"RV1 overlap retained={end} closed={len(events)} final={final} "
              f"excluded={len(tail)} types={sorted(set(tail))}", flush=True)

        return replace(self, closed=final)

    def earlier_comparison(self, earlier):
        # The explicit two-ACK control belongs only to the closed three-ACK
        # run. Never use it across a later draw, order, or revoked grant.
        full, old = self.read(), earlier.read()
        links = full["funding"]["links"]
        require(self.closed and len(links) == 5 and len(old["funding"]["links"]) == 4
                and old["funding"]["links"] == links[:4]
                and links[-1]["body"]["event"]["payload"]["command"]["action"] == "ACTIVATE_CONTRACT"
                and len(full["origins"]) == 3 and len(old["origins"]) == 2
                and all(o in full["origins"] for o in old["origins"])
                and full["events"][:len(old["events"])] == old["events"], "unverified earlier control")
        return replace(earlier, closed=True)

    def launch(self, archive, observations):
        self.read()
        original = json.loads(self.predecessor)
        require(original["kind"] == "GATEWAY" or self.closed, "unconfirmed final Journal evidence")
        cuts = archive["cuts"]
        # Recompute the coverage from the separate synthetic peer script.
        # The original writer could not know these later observations.
        require(len(cuts) == len(observations) >= 2, "incomplete synthetic window")
        funding = archive["funding"]["body"]
        origins = [o["body"] for o in cuts[-1]["origins"]]
        require(self.origin == commitment(original, funding, origins), "archive differs from pre-loss custody")
        revoked = revoke_boundary(funding, origins)
        for seq, (cut, rows) in enumerate(zip(cuts, observations, strict=True), 1):
            wallet, opens, statement = rows["wallet"], rows["opens"], rows["statement"]
            require(cut["sequence"] == seq and wallet["uid"] == 7819
                    and wallet["openOrdersComplete"] is True and wallet["openOrderCount"] == len(opens)
                    and wallet["nextCursor"] is None and cut["wallet"] == digest(wallet)
                    and cut["opens"] == digest(opens), "unbound wallet or open inventory")
            if seq == 1:
                require(cut["history"] is None and statement is None, "unexpected first statement")
            else:
                require(cut["history"] == digest(statement) and statement["from_id"] == 0
                        and statement["scope"] == dict(account="synthetic", native_account_uid=7819,
                                                        product="SPOT", venue="binance")
                        and statement["through_ms"] == wallet["updateTime"]
                        and set(statement["symbols"]) == {"BTCUSDT", "ETHUSDT"}
                        and all(isinstance(index[k], list) for index in statement["symbols"].values()
                                for k in ("allOrders", "myTrades")), "unbound Spot history")
            if revoked is not None:
                require(wallet["updateTime"] > revoked, "observation does not follow revocation")
                if statement is not None:
                    require(all(t["time"] > revoked for symbol in statement["symbols"].values()
                                for t in symbol["myTrades"]), "trade does not follow revocation")
        return canonical(dict(schema=SCHEMA, predecessor=original, origin=self.origin, archive=digest(archive)))


def retain(path, data, predecessor, funding, origins):
    """Called while the old writer is alive. Never reopen an existing custody path for writing."""
    seal = commitment(predecessor, funding, origins)
    with path.open("xb") as dest:
        dest.write(data)
        dest.flush()
        os.fsync(dest.fileno())
    witness = Retained(path, sha256(data).hexdigest(), canonical(predecessor), seal)
    witness.read()
    return witness


def retain_gateway(path, data, expected):
    bundle = json.loads(data, object_pairs_hook=unique)
    require(digest(bundle) == expected and bundle["schema"] == "myrmeon-rv1-retained/1",
            "original Gateway input did not match the live writer marker")
    return retain(path, data, dict(kind="GATEWAY", at=bundle["at"]), bundle["funding"], bundle["origins"])


def journal_prefix(db, stream):
    # Watermark and rows from one statement snapshot, while the writer still runs.
    with closing(db.cursor()) as cursor:
        cursor.execute("""SELECT e.epoch, e.sequence, e.event_id, e.event_type, e.payload,
                                 e.logical_run, e.auth_generation, e.financial_revision,
                                 s.durable_prefix, s.durable_digest
                          FROM myrmeon_journal.journal_events e FULL JOIN myrmeon_journal.journal_streams s
                          USING (stream_id, epoch) WHERE stream_id=%s ORDER BY epoch,e.sequence""", (stream,))
        rows = cursor.fetchall()
    require(rows and rows[-1][-2] == len(rows) and rows[-1][-1] == rows[-1][2], "incomplete live prefix")
    events = []
    for i, (epoch, seq, event_id, kind, event, run, auth, revision, end, last) in enumerate(rows, 1):
        require(event and (epoch, seq, event_id, kind) == (1, i, event["event_id"], event["type"])
                and event["sequence"] == i and event["stream_epoch"] == 1
                and event["schema"] == "myrmeon-domain-event/2" and stream == "domain:" + event["domain_id"]
                and (run, auth, revision) == (event["logical_run"], event["auth_generation"], event["financial_revision"])
                and (end, last) == (len(rows), rows[-1][2]), "wrong live Journal boundary")
        require(digest(event["payload"]) == event["payload_digest"], "wrong live payload digest")
        require(digest({k: event[k] for k in IDENTITY}) == event_id, "wrong live event identity")
        events.append(event)
    require(len({e["logical_run"] for e in events}) == 1, "mixed live logical runs")
    return events


def retain_desk(path, db, stream, snapshot, links):
    events = journal_prefix(db, stream)
    predecessor = dict(kind="JOURNAL", stream=stream, epoch=1, sequence=len(events),
                       event=events[-1]["event_id"], journal=digest(events))
    require([link["body"]["event"] for link in links]
            == [e for e in events if e["type"] == "CAPITAL_MANAGEMENT_INSTALLED"], "unretained capital change")
    records = {k: json.loads(v, object_pairs_hook=unique) for k, v in snapshot.items()}
    require(all(digest(r["body"]) == r["pin"] for r in records.values()), "invalid placement or opening pin")
    opening = records.pop("opening")
    funding = dict(schema="myrmeon-spot-funding/2", links=links, head=links[-1]["pin"],
                   opening=dict(pin=opening["pin"], body=opening["body"]))
    origins = [r["body"] for r in records.values()]
    acks = [e for e in events if e["type"] == "ORDER_ACKNOWLEDGED"]
    require(len(acks) == len(records) and {e["order_ref"] for e in acks} == records.keys(),
            "missing or unretained ACK")
    if revoke_boundary(funding, origins) is not None:
        revoke = links[-1]["body"]["event"]
        installed = [e["order_ref"] for e in events if e["type"] == "ORDER_INSTALLED"]
        require(len(installed) == len(acks) and set(installed) == records.keys()
                and all(e["sequence"] < revoke["sequence"] for e in acks),
                "revocation must follow all placement ACKs")
    for ack in acks:
        key = ack["order_ref"]
        body = records[key]["body"]
        placed, = [e for e in events if e["type"] == "ORDER_INSTALLED" and e["order_ref"] == key]
        owner = body["owner"]
        require(body["logical_order"] == key and body["ack"] == ack["payload"]["report"]
                and body["attempt"] == ack["attempt_ref"] and body["admission_revision"] == placed["financial_revision"]
                and owner["book"] == ack["strategy_instance"] and placed["sequence"] < ack["sequence"],
                "placement differs from the Journal")
        if owner["kind"] == "STRATEGY":
            decision = events[placed["sequence"] - 2]["payload"]
            require(owner["proposal"] == decision["original_proposal"]
                    and owner["decision"] == decision["decision_key"], "unretained decision")
        else:
            admitted, = [e["payload"] for e in events if e["type"] == "PERSONAL_REQUEST_CHANGED"
                         and e["payload"]["request"] == "ADMITTED"
                         and e["payload"]["terms"]["request_id"] == owner["request_id"]]
            require(owner["kind"] == "PERSONAL" and owner["request"] == admitted["terms"]
                    and owner["request_id"] == placed["payload"]["request_id"]
                    and owner["request_digest"] == admitted["terms_sha256"] == digest(owner["request"])
                    and admitted["approved"]["logical_order_id"] == key, "unretained manual request")
    data = canonical(dict(events=events, funding=funding, origins=origins)).encode("utf-8")
    witness = retain(path, data, predecessor, funding, origins)
    print(f"RV1 parent retained live Journal prefix={len(events)} capital={len(links)} ACKs={len(acks)} "
          f"origin={witness.origin}", flush=True)
    return witness
