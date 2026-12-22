"""Independent synthetic CONTINUOUS proposal, never derived from a manual order."""


def prediction_strategy(cli, market):
    claim, = cli.native("myrmeon-reader", "--polymarket-claims", request=[market])
    outcome = next(row for row in claim["outcomes"] if row["name"] == "Yes")
    book = next(row for row in outcome["source_bindings"] if row["channel"] == "BOOK_DELTA")
    scope = dict(venue="polymarket", product="PREDICTION_CLAIM", instrument=outcome["instrument"])
    buy = dict(kind="PLACE_NATIVE", side="BUY", native_order=dict(order_type="FAK"),
               total_pusd=dict(kind="CONST", value="5"), price=dict(kind="CONST", value="0.5"))
    rule = dict(id="entry", when=cli.compare(dict(kind="BEST_BID"), "LT", "0.5"), action=buy)
    plan = cli.compose("strategy-example", scope, book, [rule])
    return cli.native("myrmeon-replay", "--research", request=dict(plan, action="compose"))["request"]
