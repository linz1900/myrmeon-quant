"""Stage either SDK fixture and emit its helper-generated test program."""


def on_event(frame):
    from myrmeon_strategy import economic_events

    changes = economic_events(frame)
    if frame["inputs"]["sample"] == "103":
        return dict(sample=None, snapshot=None, position_changed=None, fees_changed=None)
    return dict(sample=frame["inputs"]["sample"],
                snapshot=str(int("SNAPSHOT" in changes)),
                position_changed=str(int("POSITION_CHANGED" in changes)),
                fees_changed=str(int("FEES_CHANGED" in changes)))


if __name__ == "__main__":
    import json
    import sys

    _, sdk, root, language, source = sys.argv
    sys.path.insert(0, sdk)
    from myrmeon_strategy import with_economic_events
    from prepare_paper_callback import prepare

    staged = prepare(root, source, language=language)
    outputs = ["sample", "snapshot", "position_changed", "fees_changed"]
    callback = dict(kind="CUSTOM_STRATEGY", language=language, name="economic_callback",
                    version=1, source_sha256=staged["source_sha256"],
                    inputs=dict(sample=dict(kind="LAST_PRICE")), outputs=outputs)

    def rule(name, action):
        return dict(id=name, when=dict(kind="ALWAYS"), action=action)

    def remember(name, operand):
        return rule(name, dict(kind="SET_STATE", name=name, value=operand))

    rules = [rule("callback", callback), remember("ordinary", dict(kind="POSITION"))]
    rules.extend(remember(key, dict(kind="STRATEGY_OUTPUT", name=key)) for key in outputs)
    rules.append(dict(
        id="trade_on_change",
        when=dict(kind="COMPARE", left=dict(kind="STRATEGY_OUTPUT", name="position_changed"),
                  op="GT", right=dict(kind="CONST", value="0")),
        action=dict(kind="BUY_IOC", cash_bps=1000, price_offset_bps=0),
    ))
    print(json.dumps(dict(schema="myrmeon-strategy-ir/1", rules=with_economic_events(rules))))
