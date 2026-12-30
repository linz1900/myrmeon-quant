"""Negative controls for a terminal REVOKE after four original Spot placements."""
from copy import deepcopy

from spot_archive_custody import IDENTITY, digest


CAPITAL_FAULTS = ("wrong grant", "wrong generation", "invented credit", "skipped C", "revision tied to C",
                  "ACK at revoke", "ACK after revoke", "admission at revoke", "admission on revoked head",
                  "missing late ACK")
CUSTODY_FAULTS = ("deleted revoke", "replaced revoke")


def changed_revoke(archive, fault):
    """Recompute the local pins up to the archive, leaving the independent seal untouched."""
    altered = deepcopy(archive)
    funding = altered["funding"]["body"]
    links = funding["links"]
    assert len(links) == 7 and len(altered["cuts"][-1]["origins"]) == 4
    last = links[-1]["body"]
    event = last["event"]
    payload = event["payload"]
    command = payload["command"]
    assert command["action"] == "REVOKE"
    if fault == "deleted revoke":
        links.pop()
    elif fault in ("ACK at revoke", "ACK after revoke", "admission at revoke", "admission on revoked head",
                   "missing late ACK"):
        for cut in altered["cuts"]:
            records = []
            for record in cut["origins"]:
                body = record["body"]
                if body["owner"].get("request_id") == "late-manual":
                    if fault == "missing late ACK":
                        continue
                    if fault == "admission at revoke":
                        body["admission_revision"] = event["financial_revision"]
                    elif fault == "admission on revoked head":
                        body["capital_head"] = funding["head"]
                        body["admission_revision"] = event["financial_revision"] + 1
                        body["ack"]["time"]["ticks_ns"] = (payload["authority_time_ms"] + 1) * 1_000_000
                    else:
                        ms = payload["authority_time_ms"] + int(fault == "ACK after revoke")
                        body["ack"]["time"]["ticks_ns"] = ms * 1_000_000
                    record["pin"] = digest(body)
                records.append(record)
            cut["origins"] = records
    else:
        if fault == "wrong grant":
            command["grant_id"] = "other-desk"
        elif fault == "wrong generation":
            command["grant_generation"] += 1
        elif fault == "invented credit":
            payload["effect"]["credits"] = [dict(book="C", amount="100")]
        elif fault == "skipped C":
            last["previous"] = links[4]["pin"]
        elif fault == "revision tied to C":
            event["financial_revision"] = links[5]["body"]["event"]["financial_revision"]
        elif fault == "replaced revoke":
            # A structurally valid revocation still cannot replace the one witnessed pre-loss.
            command["command_id"] = "alternate-revoke"
        else:
            raise ValueError(fault)
        event["payload_digest"] = digest(payload)
        event["event_id"] = digest({k: event[k] for k in IDENTITY})
        last["receipt"].update(command_id=command["command_id"], command_digest=digest(command),
                               event_id=event["event_id"], effect=payload["effect"])
        links[-1]["pin"] = digest(last)
    funding["head"] = links[-1]["pin"]
    altered["funding"]["pin"] = digest(funding)
    assert digest(altered) != digest(archive)
    return altered


def reject_changed_revoke(command, lane, env, archive, service, db, reader, start, verify_empty):
    from check_supervised_execution import save
    from spot_receipt_principal import reject_repinned
    try:
        for fault in CAPITAL_FAULTS + CUSTODY_FAULTS:
            altered = changed_revoke(archive, fault)
            expected = (b"controlled Spot custody evidence" if fault in CUSTODY_FAULTS
                        else b"controlled Spot capital history mismatch")
            reject_repinned(command, lane, env, altered, deepcopy(service), db, reader, start, verify_empty, fault, expected)
            print(f"PASS late revoke refused {fault}, zero signed access and unchanged Journal", flush=True)
    finally:
        save(lane / "recovery-input.json", archive)
        save(lane / "service.json", service)
