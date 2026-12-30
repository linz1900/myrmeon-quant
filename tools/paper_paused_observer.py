"""Independent scalar projections for the local shared PAPER observer fixture."""
import json

from check_strategy_paper import cli, read
from paper_pause_witness import _canonical


_REPORT_FIELDS = (
    "venue", "instrument", "product", "side", "price", "qty", "fee", "fee_asset", "gross_quote",
    "kind", "state", "filled_qty", "released", "reduce_only", "close_only", "native_trade_id",
)


def registration(saved):
    """Bind the subscription to the stopped installation, never the replacement session."""
    pause = saved["pause"]
    expected = dict(schema="myrmeon-paper-observer/1", strategy=pause["strategy_id"],
                    manifest_digest=pause["manifest_digest"], program_digest=pause["program_digest"],
                    owner_session=pause["owner_session"], service_epoch=pause["service_epoch"],
                    stream_id=pause["book"]["stream_id"])
    if "fill_policy" in saved:
        digest = saved["fill_policy"]["source_sha256"]
        if saved["fill_policy"].get("rust_process"):
            from paper_paused_fills import interleaved_callback
            expected["callback"] = interleaved_callback(True)
            assert saved["interleaved"] and digest == expected["callback"]["source_sha256"]
        else:
            policy = "myrmeon-paper-fills/2" if saved.get("partial") else "myrmeon-paper-fills/1"
            expected["callback"] = dict(policy=policy, source_sha256=digest)
    if saved.get("interleaved"):
        assert saved["fee_confirmation"] and saved["partial"]
        expected["coverage_policy"] = "myrmeon-paper-sibling/1"
    original = json.loads(saved["state_bytes"])
    assert _canonical(original["paused_observer"]) == _canonical(expected)
    assert "paused_observer" not in read(saved["sibling_state"])
    print("PASS observer bound only to original paused Worker", expected["strategy"], expected["owner_session"],
          flush=True)
    return expected


def _project(event):
    """Reconstruct the strategy-visible fields from a single ordered Journal event."""
    assert event["type"] in ("ORDER_INSTALLED", "TRANSPORT_INSTALLED", "ORDER_SENT", "ORDER_ACKNOWLEDGED",
                             "FILL_APPLIED", "ORDER_TERMINAL", "RESERVATION_RELEASED") and event["order_ref"]
    report = {}
    payload = event["payload"]
    # A scalar venue report value supersedes the economic payload. The
    # surrounding account identity and any free-form fields stay private.
    for source in (payload, payload.get("report")):
        if not isinstance(source, dict):
            continue
        report.update({key: source[key] for key in _REPORT_FIELDS if type(source.get(key)) in (str, bool)})
        timestamp = source.get("time")
        if isinstance(timestamp, dict) and type(timestamp.get("ticks_ns")) is int:
            report["time_ns"] = timestamp["ticks_ns"]
    projected = dict(kind=event["type"], epoch=event["stream_epoch"], sequence=event["sequence"],
                     time_ns=event["logical_time"]["ticks_ns"], order_id=event["order_ref"], report=report)
    if event["fill_ref"] is not None:
        projected["fill_ref"] = event["fill_ref"]
    return projected


def verify_observer(saved, closure, verified, candidate):
    pause = saved["pause"]
    origin = saved["observer"]
    assert closure["pause_seal"] == pause["seal"] and closure["stream_id"] == origin["stream_id"]
    assert closure["after"] == dict(sequence=pause["durable_prefix"], event_id=pause["durable_digest"])
    events = closure["events"]
    extra = int(saved.get("partial", False))
    interleaved = saved.get("interleaved", False)
    count = 4 + extra + 2 * int(interleaved)
    assert closure["through"] == dict(sequence=pause["durable_prefix"] + count, event_id=events[-1]["event_id"])
    assert len(events) == len({event["event_id"] for event in events}) == count
    owned, excluded = [], []
    for offset, event in enumerate(events, 1):
        assert event["stream_epoch"] == origin["service_epoch"]
        assert event["sequence"] == pause["durable_prefix"] + offset
        if interleaved and offset in (2, 3):
            assert event["strategy_instance"] == saved["sibling"]["strategy_id"] != origin["strategy"]
            assert event["order_ref"] == pause["pending_order"]["sibling_order"]["order_ref"]
            assert event["type"] == ("FILL_APPLIED" if offset == 2 else "ORDER_TERMINAL")
            excluded.append(dict(sequence=event["sequence"], event_id=event["event_id"], kind=event["type"]))
        else:
            assert event["strategy_instance"] == origin["strategy"]
            owned.append(event)
    assert [event["type"] for event in owned] == ["FILL_APPLIED"] * extra + ["FILL_APPLIED", "ORDER_TERMINAL"] * 2
    observed = []
    for event in owned:
        observed.append(dict(event_id=event["event_id"], digest=cli["_desk_digest"](_project(event))))
    for key in ("input_cursor", "accepted_cursor"):
        assert verified[key] == pause[key]
    observation = dict(pause_seal=pause["seal"], closure_digest=saved["overlap_digest"],
                       after=closure["after"], through=closure["through"],
                       input_cursor=pause["input_cursor"], accepted_cursor=pause["accepted_cursor"],
                       account_digest=cli["_desk_digest"](verified["account"]), observed=observed,
                       fills=2 + extra, terminals=2)
    if interleaved:
        assert owned == saved["observed_events"] and len(excluded) == 2
        observation["excluded"] = excluded
        print("PASS complete domain coverage, only owned callbacks", [e["sequence"] for e in owned],
              "excluded headers", [e["sequence"] for e in excluded], flush=True)
    expected = dict(origin, observation=observation)
    assert verified["observer_digest"] == cli["_desk_digest"](expected)
    if candidate is not None:
        assert _canonical(candidate["paused_observer"]) == _canonical(expected)
        original = json.loads(saved["state_bytes"])
        for field in ("warmup_samples", "state_schema", "dedup", "quality", "source_cuts"):
            assert _canonical(original[field]) == _canonical(candidate[field]), field
        if "fill_policy" in saved:
            from paper_paused_fills import check_refresh
            check_refresh(saved, closure, verified, candidate)
    return expected
