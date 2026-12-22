import assert from "node:assert/strict";
import { accountIssue, observationMatches, observationIssue } from "../src/accountObservation.ts";

const account = { revision: 7 };
const matched = { credential_revision: 7, identity_comparison: "MATCH" };
assert.ok(observationMatches(account, matched));
assert.equal(observationIssue(account, matched, "en"), null);
assert.ok(!observationMatches({ revision: 8 }, matched));
assert.ok(!observationMatches({ revision: null }, { ...matched, credential_revision: null }));
for (const lang of ["zh", "en"]) {
  const network = { identity_comparison: "UNKNOWN", last_error: "ACCOUNT_NETWORK_UNAVAILABLE" };
  assert.ok(!observationMatches(account, network));
  assert.match(observationIssue(account, network, lang)[1], lang === "zh" ? /代理/ : /proxy/);
  assert.match(observationIssue(account, { ...matched, identity_comparison: "MISMATCH" }, lang)[0], lang === "zh" ? /不匹配/ : /mismatch/);
  assert.match(observationIssue({ revision: 8 }, matched, lang)[0], lang === "zh" ? /未核实/ : /unverified/);
  assert.doesNotMatch(accountIssue({ code: "INTERNAL_CODE", detail: "sensitive" }, lang).join(" "), /INTERNAL_CODE|sensitive/);
}
