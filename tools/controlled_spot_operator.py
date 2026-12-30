"""Isolated operator for the synthetic Binance Spot loopback acceptance case.

No LIVE configuration, external endpoint, existing catalogue or fixture authority
file is accepted. Pass the same env to the Service before requesting a grant.
"""
import ipaddress
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile


def _require(ok, reason):
    if not ok:
        raise ValueError(reason)


def _loopback(address):
    host, port = address.rsplit(":", 1)
    _require(ipaddress.ip_address(host.strip("[]")).is_loopback and 0 < int(port) <= 65535,
             "numeric loopback address required")
    return address


class ControlledSpotOperator:
    def __init__(self, bin_dir, run_dir, uid=7819, *, account="synthetic"):
        _require(account in ("synthetic", "local-history"), "only isolated synthetic aliases are allowed")
        self.account = account
        self.run_dir = Path(run_dir).resolve(strict=True)
        self.exe = (Path(bin_dir) / ("myrmeon-control.exe" if os.name == "nt"
                                    else "myrmeon-control")).resolve(strict=True)
        _require(type(uid) is int and 0 < uid < 2**63, "positive synthetic UID required")
        self.profile = Path(tempfile.mkdtemp(prefix="spot-profile-", dir=self.run_dir))
        self.env = dict(os.environ, LOCALAPPDATA=str(self.profile), XDG_DATA_HOME=str(self.profile),
                        MYRMEON_OPERATOR_ROOT=str(self.profile))
        self.keys = dict(api_key="fixture-rv1-writer", hmac_secret="fixture-rv1-test-only")
        _require(self._call("credentials", "status")["accounts"] == [], "nonempty profile")
        registered = self._call("credentials", "apply", dict(
            action="put", command_id=secrets.token_hex(16), account_id=self.account,
            expected_revision=0, venue="binance", product="SPOT", environment="LIVE_CONTROLLED",
            account_scope=str(uid), signature_type="HMAC_SHA256", credentials=self.keys,
        ))["account"]
        _require(registered["verification"] == "NOT_TESTED" and registered["revision"] == 1
                 and not registered["live_enabled"], "unexpected registration")

    def _call(self, group, command, payload=None):
        _require(all(self.env[key] == str(self.profile)
                     for key in ("LOCALAPPDATA", "XDG_DATA_HOME", "MYRMEON_OPERATOR_ROOT"))
                 and self.profile.resolve(strict=True).parent == self.run_dir, "profile mismatch")
        out = subprocess.run(
            [self.exe, group, command], cwd=self.profile, env=self.env, timeout=25,
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0), check=True,
            input=b"" if payload is None else json.dumps(payload).encode(), stdout=subprocess.PIPE,
        )
        return json.loads(out.stdout)

    def venue(self, addr, ca_der):
        return dict(adapter="BINANCE_NATIVE_LOOPBACK", addr=_loopback(addr),
                    ca_der=str(Path(ca_der).resolve(strict=True)),
                    credential_ref=self.account, credential_revision=1)

    def grant(self, service, principal, request):
        return self._review(service, principal, request, "AUTHORIZE")

    def revoke(self, service, principal, request):
        return self._review(service, principal, request, "REVOKE")

    def _review(self, service, principal, request, action):
        path = Path(service).resolve(strict=True)
        _require(path.is_relative_to(self.run_dir), "isolated service file required")
        config = json.loads(path.read_text(encoding="utf-8-sig"))
        venue, domain = config["venue"], config["domain"]
        _require(config["mode"] == "LIVE_CONTROLLED" and domain["account"] == self.account
                 and domain["venue"] == "binance" and domain["product"] == "SPOT"
                 and venue["adapter"] == "BINANCE_NATIVE_LOOPBACK"
                 and venue["credential_ref"] == self.account and venue["credential_revision"] == 1
                 and "fixture_credentials" not in venue and "capital_fixture_authority_dir" not in config
                 and Path(config["boot_file"]).resolve(strict=True).is_relative_to(self.run_dir)
                 and Path(config["boot_file"]).is_absolute(), "isolated native service required")
        for addr in (config["bind"], config["journal"]["addr"], venue["addr"]):
            _loopback(addr)
        if "principal_source" in request:
            source = request["principal_source"]
            _require(action == "AUTHORIZE" and config["execution_authorizations"] == []
                     and config["execution_risk"]["manual_operator"] == "private-operator"
                     and config["execution_risk"]["account_watch"] is True
                     and config["allocations"][0]["strategy"] == source["book"] == "desk-tickets"
                     and source["venue"] == "binance" and source["product"] == "SPOT"
                     and source["mode"] == "LIVE_CONTROLLED" and source["account"] == self.account
                     and source["settlement_asset"] == config["quote"], "wrong controlled desk")
        _require(principal == "private-operator" and request["action"] == action
                 and not ({"credential_binding", "principal"} & request.keys()),
                 "exact operator command required")
        accounts = self._call("credentials", "status")["accounts"]
        _require(len(accounts) == 1 and accounts[0]["credential_ref"] == self.account
                 and accounts[0]["verification"] == "CONTROLLED_ACCOUNT_VERIFIED"
                 and accounts[0]["revision"] == 1 and not accounts[0]["live_enabled"],
                 "native peer UID has not been confirmed")
        control = self.profile / "control.json"
        document = dict(control_addr=config["bind"], scope="binance-" + domain["instrument"],
                        principal=principal, **{k: config[k] for k in
                        ("token", "control_token", "mode", "boot_file", "timeline")})
        if not control.exists():
            with control.open("x", encoding="utf-8") as f:
                json.dump(document, f)
        _require(json.loads(control.read_text(encoding="utf-8")) == document, "control mismatch")
        entry = dict(service_config=str(path), control_config=str(control), account_id=self.account,
                     credential_revision=1, venue="binance", product="SPOT", principal=principal,
                     instrument=domain["instrument"], asset=config["quote"], request=request)
        if action == "AUTHORIZE":
            payload = dict(batch_id=request["grant_id"], lanes=[entry],
                           asset_limits={config["quote"]: request["principal_limit"]})
            result = self._call("capital", "grant", payload)
        else:
            result = self._call("capital", "revoke", entry)
        member, = result["members"]
        reply = member.get("reply", {})
        if result["status"] != "OK" or not result["operator_review_recorded"] or (
                reply.get("status") != "DURABLE" or
                reply.get("receipt", {}).get("command_id") != request["command_id"]):
            raise RuntimeError(member.get("error") or reply.get("reason") or reply.get("status"))
        return reply