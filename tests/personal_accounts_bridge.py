"""Bridge-to-native smoke test for the read-only personal account commands.

Run with an isolated native test bin directory as argv[1]. All stores are in a
temporary LocalAppData; no installed profile, database or network is used.
"""
import json
import os
import secrets
import shutil
import subprocess
import sys
import tempfile
import uuid
from hashlib import sha256
from pathlib import Path

here = Path(__file__).resolve().parent
source = here.parent
if len(sys.argv) != 2:
    print("SKIP: pass the isolated myrmeon-control bin directory")
    raise SystemExit(0)
bins = Path(sys.argv[1]).resolve()
control = bins / ("myrmeon-control.exe" if os.name=="nt" else "myrmeon-control")
if not control.is_file():
    raise SystemExit("isolated myrmeon-control is required")

with tempfile.TemporaryDirectory() as tmp:
    home = Path(tmp).resolve()
    config, data, profile = home / "config", home / "data", home / "profile"
    for folder in (config, data, profile):
        folder.mkdir()
    program = home / "program"
    (program / "scripts").mkdir(parents=True)
    (program / "bin").mkdir()
    shutil.copyfile(source / "release/runtime/Myrmeon.py", program / "scripts/Myrmeon.py")
    shutil.copy2(control, program / "bin" / control.name)

    env = dict(os.environ, LOCALAPPDATA=str(profile), XDG_DATA_HOME=str(profile))
    env.pop("MYRMEON_OPERATOR_ROOT", None)
    os.environ.update(env)
    sys.path[:0] = [str(source / "mcp"), str(source / "desktop/bridge"), str(source / "release/runtime")]
    os.environ.update(MYRMEON_DESKTOP_ROOT=str(source), MYRMEON_DESKTOP_CONFIG_ROOT=str(config),
                      MYRMEON_DATA_ROOT=str(data), MYRMEON_DESKTOP_CONTROL=str(control),
                      MYRMEON_DESKTOP_STATE=str(home / "desktop-state"))

    from eth_account import Account
    private_key = "0x" + sha256(secrets.token_bytes(32)).hexdigest()
    keys = dict(api_key=str(uuid.uuid4()), api_secret="synthetic-" + uuid.uuid4().hex,
                passphrase="synthetic-" + uuid.uuid4().hex, private_key=private_key)
    signer = Account.from_key(private_key).address
    account_id = "bridge-fixture-" + uuid.uuid4().hex[:8]
    apply = dict(action="put", command_id=uuid.uuid4().hex, account_id=account_id,
                 expected_revision=0, venue="polymarket", product="PREDICTION_CLAIM",
                 environment="LIVE", account_scope=signer, signature_type="EOA", credentials=keys)
    applied = subprocess.run([str(control), "credentials", "apply"],
                             input=json.dumps(apply).encode(), env=env, capture_output=True)
    if applied.returncode:
        raise AssertionError(applied.stderr.decode(errors="replace")[:1000])
    assert json.loads(applied.stdout)

    import workbench_bridge as bridge
    bridge.ROOT = program  # operator_live gets the staged program; imports stay in the source test tree.
    response = bridge.handle(json.dumps({"id": 1, "method": "personal.accounts", "params": {}}))
    assert response["ok"] is True, response
    accounts = response["result"]["accounts"]
    assert len(accounts) == 1 and accounts[0]["account_id"] == account_id
    row = accounts[0]
    assert row["service_status"] == "not_enabled" and row["allowed_actions"] == []
    assert "recovery_receipt" not in row and "ticket_defaults" not in row
    assert row["trading_authorized"] is False
    for value in (True, False, True):
        params = dict(operation="ACCOUNT_TRADING", id=account_id, revision=str(row["credential_revision"]),
                      enabled=str(value).lower())
        saved = bridge.handle(json.dumps({"id": 3, "method": "manual_live.manage", "params": params}))
        assert saved["ok"] and saved["result"]["trading_authorized"] is value, saved
        snapshot = bridge.handle(json.dumps({"id": 4, "method": "personal.accounts", "params": {}}))
        current = snapshot["result"]["accounts"][0]
        assert current["trading_authorized"] is value and current["credential_revision"] == row["credential_revision"]
        assert not list((config/"personal"/"live").glob("owner-*"))
    encoded = json.dumps(response)
    assert signer not in encoded and keys["api_secret"] not in encoded and keys["passphrase"] not in encoded

    activity = bridge.handle(json.dumps({"id": 2, "method": "personal.activity", "params": {"account": account_id}}))
    assert activity["ok"] is True, activity
    reply = activity["result"]
    assert reply["complete"] is False and reply["orders"] == [] and reply["requests"] == []
    assert reply["reason"] == "NO_CURRENT_ACCOUNT_SERVICE"
    assert keys["api_secret"] not in json.dumps(activity)
    log = getattr(sys.stderr, "_stream", None)
    if log is not None:
        log.close()

print("PASS bridge personal.accounts/personal.activity against isolated native credentials; no secrets in results")
