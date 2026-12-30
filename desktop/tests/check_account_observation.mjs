import assert from "node:assert/strict";
import { accountIssue, observationMatches, observationIssue } from "../src/accountObservation.ts";

const account = { revision: 7 };
const matched = { credential_revision: 7, identity_comparison: "MATCH" };
assert.ok(observationMatches(account, matched));
assert.equal(observationIssue(account, matched, "en"), null);
assert.ok(!observationMatches({ revision: 8 }, matched));
assert.ok(!observationMatches({ revision: null }, { ...matched, credential_revision: null }));
for (const lang of ["zh", "en"]) {
  const denied = observationIssue(account, { identity_comparison: "UNOBSERVED",
    last_error: "BINANCE_ACCESS_DENIED_2015" }, lang).join(" ");
  for (const detail of [/2015/, /IP/, /API/, lang === "zh" ? /读取权限/ : /read/]) assert.match(denied, detail);
  assert.doesNotMatch(denied, /BINANCE_|Polymarket/);
  const network = { identity_comparison: "UNKNOWN", last_error: "ACCOUNT_NETWORK_UNAVAILABLE" };
  assert.ok(!observationMatches(account, network));
  assert.match(observationIssue(account, network, lang)[1], lang === "zh" ? /代理/ : /proxy/);
  assert.match(observationIssue(account, { ...matched, identity_comparison: "MISMATCH" }, lang)[0], lang === "zh" ? /不匹配/ : /mismatch/);
  assert.match(observationIssue({ revision: 8 }, matched, lang)[0], lang === "zh" ? /未核实/ : /unverified/);
  for (const code of ["CLOB_AUTH_REJECTED", "CLOB_AUTH_ACCESS_DENIED", "CLOB_AUTH_RATE_LIMITED",
      "CLOB_AUTH_RESPONSE_UNAVAILABLE", "CLOB_SIGNER_KEY_NOT_LISTED", "CLOB_SIGNER_API_KEY_ASSOCIATION_UNVERIFIED",
      "POLYMARKET_SIGNER_KEY_MISMATCH", "POLYMARKET_WALLET_AUTHORITY_UNVERIFIED"]) {
    const issue = observationIssue(account, {...matched, identity_comparison:"UNOBSERVED", last_error:code}, lang);
    assert.notEqual(issue[0], accountIssue("ACCOUNT_IDENTITY_UNVERIFIED", lang)[0]);
    assert.notEqual(issue[0], accountIssue("OTHER", lang)[0]);
    assert.doesNotMatch(issue.join(" "), /CLOB_|POLYMARKET_/);
  }
  assert.doesNotMatch(accountIssue({ code: "INTERNAL_CODE", detail: "sensitive" }, lang).join(" "), /INTERNAL_CODE|sensitive/);
}
