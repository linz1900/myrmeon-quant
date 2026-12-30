"""Round-trip a private owner projection and original receipt without dispatch or a real account."""
import json
from pathlib import Path
import sys
import time


def offline(event, args):
    if event.startswith("socket.") or event in {"subprocess.Popen", "os.system"}:
        raise RuntimeError("This fixture must remain offline")


sys.addaudithook(offline)
root = Path(__file__).resolve().parents[3]
sys.path[:0] = [str(root / folder) for folder in ("release/runtime", "desktop/bridge", "mcp")]
import Myrmeon as cli
import funding_actions

data = json.load(sys.stdin)
status = data["before"]
grant = status["capital"]["grant"]
source = grant["principal_source"]
account, quote = source["account"], source["settlement_asset"]
svc = dict(account_schema="myrmeon-account/2", mode=source["mode"], base="BTC", quote=quote,
           account_policy=dict(schema="personal-policy/1"), execution_authorizations=[],
           domain=dict(account=account, venue="binance", product="SPOT", instrument="BTCUSDT"),
           venue=dict(adapter="BINANCE_NATIVE_LIVE", credential_ref=account, credential_revision=1),
           recovery=dict(enabled=True), execution_risk=dict(manual_operator="private-operator", account_watch=True),
           capital=dict(cap="5000"), allocations=[dict(strategy="desk-tickets", asset=quote)])
now = time.time_ns() // 1_000_000
ctx = dict(cli=cli, svc=svc, status=status, environment="live", account_id=account, now_ms=now, operator=True,
           principal="private-operator", owner=dict(binding=status["desk_binding"]),
           verify_endpoint=lambda: None, watch_deadline=time.monotonic_ns() + 10_000_000_000)
expiry = grant["expires_at_ms"]
for delta, operation in [(0, "UNCHANGED"), (60_000, "EXTEND_GRANT")]:
    plan, changes = funding_actions.build(ctx, dict(action="renew", expires_at_ms=str(expiry + delta)),
                                          "desk-extension", expiry)
    if changes["operation"] != operation or plan["operation"] != operation:
        raise ValueError("Unexpected command classification")
request = plan["request"]
if "reply" in data:
    row, = data["reply"]["receipts"]
    checked = funding_actions.extension_reply(cli, request, row)
    if checked["status"] != "DURABLE":
        raise ValueError("The original extension receipt failed bridge verification")
    effect = checked["receipt"]["effect"]
    for point in ("before", "after"):
        current = data[point]["capital"]["source_balance"]["financial_revision"]
        if effect["financial_revision_" + point] != current:
            raise ValueError("The receipt does not match the owner transition")
    if data["after"]["capital"]["grant"] != dict(grant, expires_at_ms=expiry + 60_000):
        raise ValueError("Unexpected change to grant authority")
print(json.dumps(request, ensure_ascii=False, sort_keys=True))
