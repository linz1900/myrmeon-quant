"""Verify one built-in EMA strategy at the shared PAPER snapshot boundary."""
from copy import deepcopy
from decimal import Decimal, ROUND_HALF_EVEN
import json

from check_prepared_paper_once import until
from check_strategy_paper import cli, read
from paper_paused_fills import _engine


def initial_market(lane, stack):
    """Use the same two target bids as the continuous control, independent of process speed."""
    from paper_fee_sale_restart import FeeTradeFeed
    from paper_resume_probe import market_images

    path = lane / "reader.json"
    original = path.read_bytes()
    dataset = lane / "fixture-depth.jsonl"
    frames = dataset.read_bytes().splitlines()
    feed = FeeTradeFeed(lane, stack)
    stack.callback(path.write_bytes, original)

    def connect(control):
        feed.connect(stack)
        feed.before = 2
        feed.last_update = json.loads(frames[1])["u"]
        feed.send(b"\n".join(frames[:2]) + b"\n")
        until(lambda: control()["last_cut_sequence"] == feed.before, "initial Reader book")
        until(lambda: (market_images(lane) or [{}])[-1].get("seq") == feed.before, "initial simulator book")

        def advance(qty):
            frame = feed.update(1, qty, bid="100")
            feed.last_update = frame["u"]
            feed.before += 1
            until(lambda: control()["last_cut_sequence"] == feed.before, "controlled initial bid")
            if feed.before == 6:
                # Later Readers must replay the actual frames through the first pause.
                assert len(feed.frames) == 6 and json.loads(frames[6])["u"] == feed.last_update + 1
                dataset.write_bytes(b"\n".join(feed.frames + frames[6:]) + b"\n")

        return advance

    return connect


def with_snapshot(source):
    target = deepcopy(source)
    assert target["strategy_id"] == "example-paper"
    book, = target["source_bindings"]
    assert book["channel"] == "BOOK_DELTA" and book["required_fields"] == ["bids", "asks"] and book["required_depth"] == 2, book
    book["required_fields"].append("best_bid")
    prices = dict(kind="SOURCE_FIELD", alias=book["alias"], field="best_bid")
    ema = dict(instance_id="ema", component_id="ema.standard", semantic_version="1",
               parameters=dict(period=2), inputs=[dict(port="in", source=prices)])
    target["component_plan"] = dict(plan_id="shared-ema", instances=[ema], edges=[], max_nodes=8, max_depth=4)
    rules = target["program"]["rules"]
    assert [r["id"] for r in rules] == ["starter", "open", "close"]
    close = rules[-1]
    close["when"] = dict(kind="AND", items=[
        close["when"],
        cli["compare"](dict(kind="POSITION"), "EQ", "1"),
        cli["compare"](dict(kind="COMPONENT", instance_id="ema"), "EQ", "100.33333333")])
    return target


def initial_decisions(lane, events):
    """The two equal prices must come from different books and decisions."""
    from paper_resume_probe import decision_book

    buy, idle = [e for e in events if e["type"] == "DECISION_ACCEPTED"
                 and e["strategy_instance"] == "example-paper"]
    assert [a["qty"] for a in buy["payload"]["original_proposal"]["actions"]] == ["0.4", "0.6"]
    assert idle["payload"]["original_proposal"]["actions"] == [dict(kind="NO_ORDER")]
    books = []
    for row, seq, prefix, qty in ((buy, 5, 1, "54"), (idle, 6, 4, "52")):
        proposal = row["payload"]["original_proposal"]
        cut = proposal["cut_ref"]
        assert cut["apply_sequence"] == seq and proposal["trigger_key"]["channel"] == "BOOK_DELTA"
        book = decision_book(lane, proposal, until, trade_prefix=prefix)
        assert book["bids"][0] == dict(price="100", qty=qty)
        assert book["asks"][0] == dict(price="101", qty="50")
        books.append(dict(book=book, actions=proposal["actions"], sequence=seq))
    first, second = (row["payload"]["original_proposal"]["cut_ref"] for row in (buy, idle))
    assert first["source_identity"] != second["source_identity"]
    assert first["source_generation"] == second["source_generation"]
    print("PASS target entry and no-order at two distinct 100 bids, depths 54 and 52", flush=True)
    return books


def inspect_builtin(checkpoint, phase):
    """Check all samples from the two initial bids through any subsequent market decision."""
    prices = {"held": ["100"] * 2, "idle": ["100"] * 3,
              "sale": ["100", "100", "100.5"], "flat": ["100", "100", "100.5", "100.5"],
              "idle-sale": ["100"] * 3 + ["100.5"], "idle-flat": ["100"] * 3 + ["100.5"] * 2}[phase]
    ema = Decimal(prices[0])
    for price in prices[1:]:
        ema += ((Decimal(price) - ema) * 2 / 3).quantize(Decimal("0.00000001"), rounding=ROUND_HALF_EVEN)
    value = format(ema, "f").rstrip("0").rstrip(".") if ema.as_tuple().exponent < 0 else str(ema)
    body = _engine(checkpoint)
    assert "paused_observer" not in checkpoint and "callback_memory" not in body
    assert not checkpoint["resume"]["pending_decisions"]
    worker = json.loads(body["worker"])
    count = len(prices)
    # Each market and its accepted receipt advance separate numbered inputs.
    assert checkpoint["resume"]["input_cursor"] == count * 2, (phase, checkpoint["resume"]["input_cursor"])
    assert body["updates"] == worker["samples"] == checkpoint["warmup_samples"] == count, (
        phase, body["updates"], worker["samples"], checkpoint["warmup_samples"], body["plan"]["instances"])
    assert worker["accepted_cursor"] == body["last_accepted_cursor"] == checkpoint["accepted_cursor"]
    assert checkpoint["accepted_cursor"] == checkpoint["resume"]["accepted_cursor"]
    node, = body["plan"]["instances"]
    assert node["instance_id"] == "ema"
    assert node["state"] == dict(schema="ema-standard/1", period=2, value=value, samples=count), node
    output = body["plan"]["values"]["ema"]
    assert output["state"] == "READY" and output["numeric"] == value
    cursor, = body["cursors"]
    fact, = body["facts"]
    event = fact["event"]
    assert cursor["alias"] == fact["alias"] and event["occurrence"] == cursor["occurrence"]
    assert worker["last_apply_sequence"] == event["source_sequence"] == cursor["sequence"]
    assert event["available_at_ns"] == output["available_at_ns"]
    assert body["book_projection"] == "source-market-state/1" and not body["invalidated_sources"]
    return dict(plan_digest=body["plan_digest"], accumulator=node["state"], value=output["numeric"],
                status=output["state"], updates=count)


def check_refresh(saved, verified, candidate):
    pause = saved["pause"]
    original = json.loads(saved["state_bytes"])
    assert inspect_builtin(original, "held") == inspect_builtin(candidate, "held")
    for key in ("warmup_samples", "state_schema", "dedup", "quality", "source_cuts", "state_bytes",
                "manifest_digest", "state_digest", "accepted_cursor"):
        assert candidate[key] == original[key], key
    for key in ("input_cursor", "accepted_cursor", "last_decision_key", "receipt_digest", "pending_digest",
                "program_digest"):
        assert original["resume"][key] == candidate["resume"][key], key
    assert original["resume"]["clean_close"] and not candidate["resume"]["clean_close"]
    assert candidate["resume"]["input_cursor"] == pause["input_cursor"] == 4
    assert original["resume"]["service_epoch"] == 1 and candidate["resume"]["service_epoch"] == 3
    assert candidate["resume"]["owner_session"] == verified["worker_session"]
    assert original["account"]["position"] == original["account"]["base_free"] == "0"
    assert original["account"]["projected_position"] == "1" and original["account"]["cash_free"] == "198.899"
    assert not ({"callback_memory_digest", "observer_digest"} & verified.keys())
    head = saved["snapshot_head"]
    assert head["type"] == "RECOVERY_OBSERVED" and head["sequence"] == verified["prefix"]
    assert verified["event_id"] == head["event_id"] and verified["prefix"] == pause["durable_prefix"] + 10
    assert candidate["account"] == verified["account"] == dict(cash_free="198.899", base_free="1",
        position="1", projected_position="1", economic_revision=head["financial_revision"])
    print("PASS one snapshot, unchanged EMA, market state, input and receipts, no callback, account",
          verified["account"], "head", verified["prefix"], flush=True)


def wait_decision(saved, payload, phase):
    path = saved["path"].parent / "resume-3" / "private-state.json"

    def committed():
        try:
            state = read(path)
        except (FileNotFoundError, PermissionError):
            return None
        if state["accepted_cursor"] != payload["receipt"]["accepted_cursor"] or state["resume"]["pending_decisions"]:
            return None
        assert state["resume"]["last_decision_key"] == payload["decision_key"]
        assert state["account"] == dict(cash_free="198.899", base_free="1", position="1", projected_position="1",
                                        economic_revision=payload["original_proposal"]["predecessor_revision"])
        assert state["resume"]["input_cursor"] == saved["pause"]["input_cursor"] + (4 if phase == "idle-sale" else 2)
        signal = inspect_builtin(state, phase)
        print("PASS built-in market decision", phase, signal, flush=True)
        return signal

    return until(committed, "committed built-in " + phase)


def check_flat(saved):
    path = saved["path"].parent / "resume-3" / "private-state.json"
    final = read(path)
    assert final["resume"]["clean_close"] and final["account"]["cash_free"] == "299.2985"
    assert all(final["account"][k] == "0" for k in ("base_free", "position", "projected_position"))
    assert final["resume"]["input_cursor"] == saved["pause"]["input_cursor"] + (6 if saved.get("snapshot_idle") else 4)
    signal = inspect_builtin(final, "idle-flat" if saved.get("snapshot_idle") else "flat")
    print("PASS built-in closed EMA", signal, "no external callback", flush=True)
