"""Pass real controlled owner STATUS and STOP replies through the desktop bridge."""
from hashlib import sha256
import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
from types import SimpleNamespace

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "desktop" / "bridge"))
from operator_live import Operator


def check(sample, root):
    identity = sample["id"]
    status = sample["status"]
    lane = "live/owner-demo/" + "a" * 24
    (root / lane).mkdir(parents=True)
    (root / "manual-contracts").mkdir()
    book = dict(contract=status["contract"], strategy=status["strategy"],
                generation=status["capital_stop_generation"])
    digest = sha256(json.dumps(["pin", book], sort_keys=True).encode()).hexdigest()
    docs = {
        identity + ".review.json": dict(lane=lane, strategy=book["strategy"], book=book, review=digest),
        identity + ".submitted.json": dict(review_sha256=digest),
        identity + ".json": dict(kind="CONTINUOUS", expires_at=1),
        "service.json": dict(mode=sample["mode"], domain=sample["domain"],
                             execution_risk=dict(manual_operator="static")),
    }
    operator = Operator(root, root)
    operator.check = lambda: None
    for replayed, response in zip((False, True), sample["responses"], strict=True):
        calls = []

        def native(name, *args, **kwargs):
            options = dict(zip(args[::2], args[1::2], strict=True))
            calls.append(options["--action"])
            request = json.loads(Path(options["--request"]).read_text())
            if calls == ["operator-contract"]:
                assert request == dict(operation="STATUS", contract=status["contract"])
                return status
            assert calls == ["operator-contract", "stop"], "follow-up status replaced the receipt"
            assert request == dict(schema="myrmeon-capital-stop/1", target_digest=status["capital_stop_target"])
            assert options["--command-id"] == response["command_id"]
            return response

        operator.cli = lambda: SimpleNamespace(TemporaryDirectory=TemporaryDirectory,
            document=lambda path: docs[path.name], write=lambda path, data: path.write_text(json.dumps(data)),
            connection_id=lambda *args: "pin", static_operator_grant=lambda service: {}, native=native)
        try:
            receipt = operator.manage(dict(operation="STOP_STRATEGY", id=identity, revision=status["revision"]))
        except ValueError:
            print("Control evidence", {key: response.get(key) for key in (
                "type", "status", "scope", "mode", "strategy", "durable_ack", "strategy_stopped", "replayed")},
                {key: response["stop_record"].get(key) for key in ("schema", "target", "strategy_tag")},
                sample["domain"], file=sys.stderr)
            raise
        assert calls == ["operator-contract", "stop"]
        assert receipt["schema"] == "myrmeon-strategy-stop-receipt/1" and receipt["id"] == identity
        assert receipt["target"] == "CAPITAL_CONTRACT" and receipt["generation"] == book["generation"]
        assert receipt["strategy"] == book["strategy"] and receipt["contract"] == book["contract"]
        assert receipt["account"] == sample["domain"]["account"] and receipt["revision"] == status["revision"]
        assert receipt["replayed"] is replayed and receipt["durable_ack"] is True
        assert receipt["command_id"] == response["command_id"] and int(receipt["received_at_ns"]) > 0
    print(receipt["command_id"])


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Receipt verification requires assertions")
    with TemporaryDirectory() as tmp:
        check(json.load(sys.stdin), Path(tmp).resolve())
