"""Stateful local PAPER example for execution_score version 2."""
from decimal import Decimal, localcontext


def on_event(frame):
    score, qty, price = (frame["state"] or "0,0,0").split(",")
    event = frame["event"]
    if event is None:
        return {"count": score}
    if event["kind"] == "FILL_APPLIED":
        score = str(int(score) + 2)
        price = event["report"]["price"]
        with localcontext() as context:
            context.prec = 48
            total = Decimal(qty) + Decimal(event["report"]["qty"])
            qty = format(total.normalize(), "f")
    elif event["kind"] == "ORDER_TERMINAL":
        score = str(int(score) + 3)
    else:
        return {}
    frame["state"] = ",".join((score, qty, price))
    return {}
