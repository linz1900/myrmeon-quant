"""Synthetic loopback only. One manual GTC while a separately funded strategy runs."""
from decimal import Decimal

from check_personal_contract import run


def verify(out, ticket, status, posts):
    """Exercise manual GTC submission, duplicate delivery and cancellation on the synthetic peer."""
    from check_supervised_execution import cli, read
    from check_supervised_retirement import wait_for

    svc = read(out / "service.json")
    assert svc["mode"] == "LIVE_CONTROLLED" and svc["venue"]["addr"].startswith("127.0.0.1:")
    assert svc["venue"]["adapter"] in ("BINANCE_NATIVE_LOOPBACK", "POLYMARKET_NATIVE_LOOPBACK")
    key = ticket["terms"]["request_id"]

    def order(op, **fields):
        return cli["personal_control"](out, op, key, **fields)

    def funds():
        row = status()
        assert len(row["workers"]) == 1 and row["workers"][0]["worker_ready"]
        cap = row["capital"]
        book, = cap["allocations"]
        assert book["strategy_id"] == "A" and book["principal"] == book["free_cash"] == "10"
        assert cap["allocated_principal"] == "10"
        source = cap["source_balance"]
        return Decimal(source["free"]), Decimal(source["reserved"])

    before = funds()
    assert before[1] == 0 and not posts()
    order("SUBMIT", **ticket)
    live = wait_for(lambda: order("STATUS"), lambda s: "CANCEL" in s.get("actions", []))
    free, reserved = funds()
    assert reserved > 0 and free + reserved == before[0] and len(posts()) == 1
    order("SUBMIT", **ticket)
    current = order("STATUS")
    assert current["order_id"] == live["order_id"] and funds() == (free, reserved)
    row, = current["orders"]
    order("CANCEL", order=row["id"], order_revision=row["revision"])
    wait_for(lambda: order("STATUS"), lambda s: s["state"] in ("CANCELED", "CANCELLED"))
    assert funds() == before and len(posts()) == 1
    print("PASS", svc["quote"], "one synthetic GTC, duplicate did not resend, cancel released manual reserve only")


if __name__ == "__main__":
    run(verify)
