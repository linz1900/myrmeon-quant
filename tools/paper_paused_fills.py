"""Test-only fill callback and independent Journal checks for isolated PAPER."""
from copy import deepcopy
from hashlib import sha256
import json
import os
from pathlib import Path
import sys
from unittest.mock import patch

from check_strategy_paper import cli, read
from paper_pause_witness import _canonical
from paper_paused_observer import _project
from research.prepare_paper_callback import prepare


RUST_SHA256 = "4d92a4793a59eb9d36e4ffb75fd1c3675d80c53d9fc4bb16c5f4de843494513c"


def interleaved_callback(rust_process):
    if rust_process:
        return dict(policy="myrmeon-paper-rust-fills/1", source_sha256=RUST_SHA256)
    script = Path(__file__).resolve().parent / "research" / "paused_fill_count.py"
    return dict(policy="myrmeon-paper-fills/2", source_sha256=sha256(script.read_bytes()).hexdigest())


def _reviewed_rust(path):
    if path.suffix.lower() != ".exe" or not path.is_file() or path.stat().st_size > 64 * 1024 * 1024:
        raise ValueError("expected the reviewed paused_fill_count.exe")
    data = path.read_bytes()
    if sha256(data).hexdigest() != RUST_SHA256:
        raise ValueError("unreviewed Rust callback SHA-256")
    return data


def rust_fills_path(value):
    """Reject a different artifact at argument parsing, before the database starts."""
    from argparse import ArgumentTypeError
    path = Path(value)
    try:
        _reviewed_rust(path)
    except (OSError, ValueError) as error:
        raise ArgumentTypeError(str(error)) from error
    return path


def stage(root, resources, policy, *, partial=False, interleaved=False, rust_fills=None):
    profile = root / "profile"
    if rust_fills is not None:
        if not (interleaved and partial and policy == "three"):
            raise ValueError("Rust callback requires the interleaved three-fill fixture")
        original = _reviewed_rust(rust_fills)
        staged = prepare(profile, rust_fills, language="RUST_PROCESS")
        digest = staged["source_sha256"]
        if digest != RUST_SHA256:
            raise ValueError("Rust callback changed during staging")
        copy = (profile / "strategies" / (digest + ".exe")).read_bytes()
        if copy != original or sha256(copy).hexdigest() != RUST_SHA256:
            raise ValueError("staged Rust callback does not match reviewed executable")
    else:
        script = Path(__file__).resolve().parent / "research" / "paused_fill_count.py"
        staged = prepare(profile, script)
        digest = staged["source_sha256"]
        assert sha256(script.read_bytes()).hexdigest() == digest
        assert (profile / "strategies" / (digest + ".py")).read_bytes() == script.read_bytes()
    assert Path(staged["MYRMEON_PAPER_CALLBACK_ROOT"]) == profile.resolve(strict=True)
    assert read(profile / "python-profile.json") == {"python": sys.executable}
    resources.enter_context(patch.dict(os.environ, MYRMEON_PAPER_CALLBACK_ROOT=str(profile),
                                       MYRMEON_TEST_PYTHON=sys.executable))
    if partial:
        assert policy == "three"
        (profile / "fixture-partial").touch(exist_ok=False)
    result = dict(threshold={"two": 2, "three": 3}[policy], source_sha256=digest, partial=partial)
    if interleaved:
        (profile / "fixture-sibling-pending").write_bytes(b"between")
        result["interleaved"] = True
    if rust_fills is not None:
        (profile / "fixture-rust-fills").write_bytes(digest.encode("ascii"))
        result["rust_process"] = True
        print("PASS staged reviewed Rust process callback", digest, len(copy), "bytes", flush=True)
    return result


def with_callback(source, policy):
    """Only the target owns this rule. Leave the sibling and the two entry rules untouched."""
    target = deepcopy(source)
    assert target["strategy_id"] == "example-paper"
    rules = target["program"]["rules"]
    assert [r["id"] for r in rules] == ["starter", "open", "close"]
    close = rules[-1]
    output = dict(kind="STRATEGY_OUTPUT", name="count")
    close["when"] = dict(kind="AND", items=[close["when"], cli["compare"](output, "EQ", str(policy["threshold"]))])
    language = "RUST_PROCESS" if policy.get("rust_process") else "PYTHON"
    action = dict(kind="CUSTOM_STRATEGY", name="paused_fills", language=language, version=1, events=True,
                  source_sha256=policy["source_sha256"], inputs=dict(bid=dict(kind="BEST_BID")), outputs=["count"])
    rules.insert(0, dict(id="fill_counter", when=dict(kind="ALWAYS"), action=action))
    return target


def _engine(checkpoint):
    raw = bytes.fromhex(checkpoint["state_bytes"])
    assert sha256(raw).hexdigest() == checkpoint["state_digest"]
    body = {k: v for k, v in checkpoint.items() if k != "checkpoint_digest"}
    assert cli["_desk_digest"](body) == checkpoint["checkpoint_digest"]
    return json.loads(raw)


def _memory(pause, events):
    """Compute exactly the target callback's ordered state from economic facts."""
    visible = [event for event in events if event["strategy_instance"] == pause["strategy_id"]
               and event["type"] in ("ORDER_INSTALLED", "TRANSPORT_INSTALLED", "ORDER_SENT",
                                     "ORDER_ACKNOWLEDGED", "FILL_APPLIED", "ORDER_TERMINAL", "RESERVATION_RELEASED")]
    assert visible and all(a["sequence"] < b["sequence"] for a, b in zip(visible, visible[1:]))
    fills = [e["fill_ref"] for e in visible if e["type"] == "FILL_APPLIED"]
    assert len(fills) == len(set(fills)) and all(len(bytes.fromhex(ref)) == 32 for ref in fills)
    entries = []
    for event in visible:
        kind = event["type"]
        if kind in ("FILL_APPLIED", "ORDER_TERMINAL"):
            item = [kind, str(event["stream_epoch"]), str(event["sequence"])]
            if kind == "FILL_APPLIED":
                item.append(event["fill_ref"])
            entries.append(":".join(item))
    last = visible[-1]
    return dict(schema="external/1", program=pause["program_digest"], state=",".join(entries),
                epoch=last["stream_epoch"], sequence=last["sequence"], last_event=cli["_desk_digest"](_project(last)))


def check_initial(saved, anchor):
    pause = saved["pause"]
    memory = _memory(pause, anchor["events"])
    assert memory["state"] == "" and memory["epoch"] == 1
    original = _engine(json.loads(saved["state_bytes"]))
    assert original["callback_memory"] == memory, (original["callback_memory"], memory)
    assert "callback_memory" not in _engine(read(saved["sibling_state"]))
    language = "Rust process" if saved["fill_policy"].get("rust_process") else "Python"
    print(f"PASS original {language} callback, no fills before PAUSE, last observed sequence", memory["sequence"],
          saved["fill_policy"], flush=True)


def check_refresh(saved, closure, verified, candidate):
    """Compare the frozen engine with the delivered candidate before new market input."""
    pause = saved["pause"]
    rows = saved["observed_events"]
    whole = closure["events"]
    if saved.get("interleaved"):
        assert len(whole) == 7
        assert _canonical(rows) == _canonical([whole[0], *whole[3:]])
        assert all(e["strategy_instance"] == "second-paper" for e in whole[1:3])
        assert _memory(pause, whole) == _memory(pause, rows)
    else:
        assert _canonical(rows) == _canonical(whole)
    memory = _memory(pause, rows)
    entries = memory["state"].split(",")
    extra = int(saved.get("partial", False))
    kinds = ["FILL_APPLIED"] * extra + ["FILL_APPLIED", "ORDER_TERMINAL"] * 2
    assert [entry.split(":")[0] for entry in entries] == kinds
    assert [entry.split(":")[-1] for entry in entries if entry.startswith("FILL_APPLIED:")] == [
        row["fill_ref"] for row in rows if row["type"] == "FILL_APPLIED"]
    assert len(rows) == 4 + extra and rows[-1]["type"] == "ORDER_TERMINAL"
    assert memory["sequence"] == pause["durable_prefix"] + len(whole)
    source = json.loads(saved["state_bytes"])
    original = _engine(source)
    loaded = _engine(candidate)
    digest = cli["_desk_digest"](loaded["callback_memory"])
    assert verified["callback_memory_digest"] == digest == cli["_desk_digest"](memory)
    assert _canonical(loaded) == _canonical(dict(original, callback_memory=memory))
    assert source["account"]["base_free"] == "0" and source["account"]["projected_position"] == "1"
    assert candidate["account"] == verified["account"]
    from paper_fee_confirmation import purchases
    costs = purchases(saved.get("fee_confirmation", False))
    assert candidate["account"]["cash_free"] == costs.target and candidate["account"]["base_free"] == "1"
    if saved.get("fee_confirmation"):
        assert [row["payload"]["report"]["fee"] for row in rows if row["type"] == "FILL_APPLIED"] == [
            "0.0202", "0" if saved.get("first_fee") else "0.0202", "0.0606"]
        assert verified["prefix"] == memory["sequence"] + 3
        print("PASS fee-bearing callback through", memory["sequence"], "account through", verified["prefix"],
              "cash", costs.target, flush=True)
    for key in ("input_cursor", "accepted_cursor", "last_decision_key", "receipt_digest", "pending_digest"):
        assert candidate["resume"][key] == source["resume"][key], key
    assert not candidate["resume"]["pending_decisions"]
    assert verified["prefix"] == saved["callback_head"]["sequence"]
    assert verified["event_id"] == saved["callback_head"]["event_id"]
    print("PASS restored callback alone changed in engine,", 2 + extra, "fills and both terminals in order",
          memory["sequence"], memory["last_event"], "callback digest", digest, flush=True)


def wait_released_callback(saved, active, payload, release, until):
    """A refused SELL still delivers installation, transport and release to the callback."""
    from paper_resume_trade import check_checkpoint
    verified = active["resume_verified"]
    assert release["type"] == "RESERVATION_RELEASED" and release["payload"]["reason"] == "PROVEN_NOT_SENT"
    assert release["order_ref"] == payload["receipt"]["order_refs"][0]["logical_order_id"]
    path = saved["path"].parent / "resume-3" / "private-state.json"
    # Two markets, two receipts and three economic observations since catch-up.
    expected_input = verified["input_cursor"] + 7

    def committed():
        try:
            state = read(path)
        except (FileNotFoundError, PermissionError):
            return None
        actual = state["resume"]["input_cursor"]
        if actual < expected_input:
            return None
        assert actual == expected_input and not state["resume"]["clean_close"]
        check_checkpoint(state, active, payload)
        # The SELL market carries the revision after NO_ORDER. Later callback
        # observations advance memory independently of that market snapshot.
        revision = payload["original_proposal"]["predecessor_revision"]
        assert revision == verified["account"]["economic_revision"] + 1
        assert state["account"] == dict(verified["account"], economic_revision=revision), state["account"]
        assert cli["_desk_digest"](state["paused_observer"]) == verified["observer_digest"]
        memory = _engine(state)["callback_memory"]
        assert memory["epoch"] == 3 and memory["sequence"] == release["sequence"]
        assert memory["last_event"] == cli["_desk_digest"](_project(release))
        print("PASS callback release before STOP", actual, "accepted", state["accepted_cursor"],
              "economic event", memory["sequence"], flush=True)
        return state

    return until(committed, "callback and receipt through the exact unsent release")


def check_closed(saved, events, sold, *, released=False):
    """A clean STOP retains the updated callback without repeating any paused fill."""
    state = read(saved["path"].parent / "resume-3" / "private-state.json")
    assert state["resume"]["clean_close"]
    memory = _memory(saved["pause"], events)
    assert _engine(state)["callback_memory"] == memory
    assert [entry.split(":")[0] for entry in memory["state"].split(",")] == (
        ["FILL_APPLIED"] * int(saved.get("partial", False)) + ["FILL_APPLIED", "ORDER_TERMINAL"] * (3 if sold else 2))
    if released:
        assert not sold and events[-1]["type"] == "RESERVATION_RELEASED"
        assert events[-1]["payload"]["reason"] == "PROVEN_NOT_SENT"
        assert memory["sequence"] == events[-1]["sequence"]
        prior = [event for event in events if event["stream_epoch"] < 3]
        assert memory["state"] == _memory(saved["pause"], prior)["state"]
    assert memory["epoch"] == (3 if sold or released else 1)
    language = "Rust process" if saved["fill_policy"].get("rust_process") else "Python"
    print(f"PASS closed {language} callback", saved["fill_policy"]["threshold"], "required,",
          "one SELL" if sold else "no sale", "last event", memory["sequence"], flush=True)


def verify_no_sale(lane, db, target, saved, until, active, sequence, payload, feed, args, reply):
    """The very same sale signal must yield one accepted NO_ORDER with the threshold raised to three."""
    from clean_paper_restore import strategy
    from paper_resume_probe import economic_decision, stop_resumed
    from paper_resume_trade import check_checkpoint, check_execution, check_signal, trade_events

    assert saved["fill_policy"]["threshold"] == 3
    verified = active["resume_verified"]
    assert sequence == verified["prefix"] + 1
    assert payload["original_proposal"]["cut_ref"]["source_generation"] == verified["source_generation"]
    economic_decision(payload, active["strategy_id"], active["generation"],
                      verified["account"]["economic_revision"], sequence)
    check_signal(lane, payload["original_proposal"], feed.sale, feed.before + 1, 3, until)
    current = target()
    assert current["auth_generation"] == current["gateway_auth_generation"] == active["generation"]
    assert current["send_control"] == "SCOPED_RESTART_AUTHORIZED" and not current["gateway_stopped"]
    assert current["gateway_sent"] == current["gateway_attempted"] == 0
    assert current["fills"] == 3 and not current["open_orders"]
    assert not current["responsibilities"]["reserved"] and not current["responsibilities"]["settlement_pending"]
    assert current["responsibilities"]["positions"] == [dict(asset="BTC", quantity="2")]
    assert target(*args) == reply and strategy(target)["worker_session"] == active["worker_session"]
    stop_resumed(target, saved, active, until)
    stream = saved["pause"]["book"]["stream_id"]
    events = trade_events(db, stream, include_acks=True)
    only, = [e for e in events if e[0] == 3]
    assert only[1] == sequence and only[3] == "DECISION_ACCEPTED" and only[4] is None and only[5] == payload
    check_execution(lane, events, saved)
    assert (lane / "venue-tape.jsonl").read_bytes() == saved["tape"]
    path = saved["path"].parent / "resume-3" / "private-state.json"
    assert sha256(path.read_bytes()).hexdigest() == read(path.with_name(saved["path"].name))["checkpoint_file_digest"]
    state = read(path)
    check_checkpoint(state, active, payload)
    assert state["account"]["cash_free"] == "199" and state["account"]["base_free"] == "1"
    assert state["account"]["position"] == state["account"]["projected_position"] == "1"
    print("PASS two fills below the three-fill threshold, bid 100.5, durable NO_ORDER and clean STOP",
          sequence, flush=True)
