"""Parent custody for the synthetic Spot transfer case. Standalone replay needs no Service or SQL."""
from contextlib import ExitStack
from argparse import ArgumentParser
from hashlib import file_digest, sha256
import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory

from spot_archive_custody import canonical, digest, require

WORK = Path(__file__).resolve().parents[2] / "plans/2.5.0/work"


class TransferDepth:
    """Publish fresh loopback depth for each connected transfer and restart."""

    def __init__(self):
        self.feeds = ExitStack()

    def depth(self, lane, reader=None):
        from spot_receipt_depth import receipt_depth
        from check_supervised_execution import save
        if reader is not None:
            self.template = reader.copy()
        configured = self.feeds.enter_context(receipt_depth(lane, self.template))
        save(lane / "reader.json", configured)


class TransferObserver(TransferDepth):
    def __init__(self, owner, pin, output):
        super().__init__()
        self.owner = owner.resolve(strict=True)
        self.pin = pin.lower()
        self.output = output.resolve()
        require(self.owner.is_relative_to(WORK) and self.output.is_relative_to(WORK)
                and self.owner.suffix == ".exe" and self.output != WORK, "private test images only")
        self.check_owner()
        self.output.mkdir(exist_ok=False)
        self.capture = {}
        self.sequence = 0
        self.replacement = None

    def check_owner(self):
        with self.owner.open("rb") as stream:
            require(file_digest(stream, "sha256").hexdigest() == self.pin,
                    "unexpected observer executable")

    def run(self, data, **options):
        self.sequence += 1
        env = {k: os.environ[k] for k in ("SystemRoot", "WINDIR") if k in os.environ}
        with TemporaryDirectory(dir=self.output) as scratch:
            env.update(TEMP=scratch, TMP=scratch, MYRMEON_DATA_ROOT=scratch, **options)
            proc = subprocess.run([self.owner, "rv1_transfer_observer", "--ignored", "--nocapture",
                                   "--test-threads=1"], input=data, cwd=scratch, env=env,
                                  capture_output=True, timeout=30, creationflags=subprocess.CREATE_NO_WINDOW)
        if proc.returncode or b"1 passed; 0 failed" not in proc.stdout:
            # Restrict output to this disposable observer's own diagnostics.
            (self.output / f"failure-{self.sequence}.log").write_bytes(proc.stderr)
            raise AssertionError("transfer observer failed")
        lines = [s[s.index("TRANSFER_"):] for s in proc.stdout.decode().splitlines() if "TRANSFER_" in s]
        line, = lines
        return line

    def opening(self, out, account):
        self.lane = out.resolve()
        require(account.startswith("fixture-"), "synthetic account required")
        line = self.run(b"", MYRMEON_TEST_TRANSFER_OPENING=str(self.lane / "service.json"))
        require(line.startswith("TRANSFER_OPENING "), "missing opening")
        self.capture.update(account=account, opening=json.loads(line.split(" ", 1)[1]))

    def purchase(self, rows, order, trade):
        require(len(rows) == 11 and rows[8]["type"] == "FILL_APPLIED", "wrong desk prefix")
        report = rows[8]["payload"]["report"]
        require(report["account"] == self.capture["account"] and report["instrument"] == "BTCUSDT"
                and report["venue_order_id"] == str(order["orderId"]) == str(trade["orderId"])
                and report["native_trade_id"] == str(trade["id"]), "original peer did not agree")
        self.purchase_pin = digest(rows)
        self.capture["peer"] = dict(order_id=order["orderId"], status=order["status"],
                                    trade={k: trade[k] for k in ("id", "orderId", "qty", "price",
                                                                 "commission", "commissionAsset")})

    def transfer(self, rows, review, receipt):
        require(len(rows) == 12 and digest(rows[:-1]) == self.purchase_pin, "purchase changed")
        self.transfer_pin = digest([rows, review, receipt])

    def seal(self, evidence):
        rows = evidence["events"]
        require(len(rows) == 13 and rows[-1]["payload"]["command"]["action"] == "REVOKE"
                and digest([rows[:-1], evidence["reviews"][0], evidence["receipts"][2]]) == self.transfer_pin,
                "transfer changed before revocation")
        self.capture.update(events=rows, reviews=evidence["reviews"], receipts=evidence["receipts"],
                            source_fill=evidence["source_fill"])
        self.data = canonical(self.capture).encode()
        require(not any(k in self.data for k in (b'"password":', b'"token":', b'"api_key":',
                                                 b'"hmac_secret":', b'"credentials":')), "unexpected private fields")
        self.seal_pin = sha256(self.data).hexdigest()
        with (self.output / "economic.json").open("xb") as stream:
            stream.write(self.data)
        print("TRANSFER_SEALED", self.seal_pin, self.purchase_pin, self.transfer_pin, flush=True)

    def restore(self):
        # This method runs outside the Service, database and writer-directory contexts.
        require(not self.lane.exists(), "writer lane remains")
        self.verify(self.output / "economic.json", self.seal_pin)

    def verify(self, archive, seal_pin):
        self.check_owner()
        require(archive.resolve(strict=True).is_relative_to(WORK), "private archive required")
        raw = archive.read_bytes()
        require(sha256(raw).hexdigest() == seal_pin, "changed economic archive")
        evidence = json.loads(raw)
        purchase = digest(evidence["events"][:11])
        transfer = digest([evidence["events"][:12], evidence["reviews"][0], evidence["receipts"][2]])
        if self.capture:
            require((self.purchase_pin, self.transfer_pin) == (purchase, transfer), "original cuts changed")

        def observe(data):
            return self.run(data, MYRMEON_TEST_TRANSFER_DIGEST=seal_pin)

        result = observe(raw)
        require(result.startswith("TRANSFER_VERIFIED "), "unverified cumulative state")
        changes = {
            "missing-predecessor": lambda d: d["events"].pop(10),
            "superseded-prefix": lambda d: d["events"].pop(),
            "changed-recipient": lambda d: d["events"][11]["payload"]["effect"]["position_transfer"].update(
                destination_strategy="A"),
            "changed-commission": lambda d: d["peer"]["trade"].update(commission="0.00000002"),
            "duplicate-transfer": lambda d: d["events"].insert(12, d["events"][11]),
        }
        for name, change in changes.items():
            candidate = json.loads(raw)
            change(candidate)
            require(observe(canonical(candidate).encode()) == "TRANSFER_REFUSED ORIGINAL_REQUIRED", name)
        require(observe(raw) == result, "independent replay changed")
        self.check_owner()
        with (self.output / "result.json").open("x", encoding="utf-8") as stream:
            json.dump(dict(observer=self.pin, original=seal_pin, purchase=purchase,
                           transfer=transfer, denied=list(changes), restores=2, result=result), stream, indent=2)
        print("PASS", result, "two read-only restores, five changed captures refused", flush=True)


if __name__ == "__main__":
    parser = ArgumentParser(description="Repeat only the read-only comparison against a pre-loss pin")
    parser.add_argument("owner", type=Path)
    parser.add_argument("pin")
    parser.add_argument("archive", type=Path)
    parser.add_argument("seal")
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    TransferObserver(args.owner, args.pin, args.output).verify(args.archive, args.seal)
