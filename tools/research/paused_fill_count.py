"""Reviewed, deterministic PAPER order-event counter for paused_fills version 1."""


def on_event(frame):
    history = frame["state"].split(",") if frame["state"] else []
    fills = [entry.rsplit(":", 1)[1] for entry in history if entry.startswith("FILL_APPLIED:")]
    event = frame["event"]
    if event is None:
        return {"count": str(len(fills))}
    kind = event["kind"]
    if kind not in ("FILL_APPLIED", "ORDER_TERMINAL"):
        return {}
    epoch, sequence = event["epoch"], event["sequence"]
    if type(epoch) is not int or type(sequence) is not int or min(epoch, sequence) <= 0:
        raise ValueError("Invalid event position")
    if history:
        _, last_epoch, last_sequence, *_ = history[-1].split(":")
        if epoch < int(last_epoch) or sequence <= int(last_sequence):
            raise ValueError("Repeated or regressing event")
    entry = f"{kind}:{epoch}:{sequence}"
    if kind == "FILL_APPLIED":
        identity = event["fill_ref"]
        if (not isinstance(identity, str) or len(identity) != 64
                or any(c not in "0123456789abcdef" for c in identity)
                or identity in fills):
            raise ValueError("Unproven or repeated fill")
        entry += ":" + identity
    updated = ",".join([*history, entry])
    if len(updated) > 4096:
        raise ValueError("Event history exceeds callback capacity")
    frame["state"] = updated
    return {}
