"""Headless Grant switch and extension checks using the funding scope fixture.

Run with Python Playwright, Chrome, Node and installed desktop dependencies.
Only synthetic in-memory view, status and preview requests are permitted.
"""
import argparse
import json
import subprocess
from datetime import datetime, timezone
from pathlib import Path
from uuid import UUID

from playwright.sync_api import expect, sync_playwright

from check_funding_scope import BUILD, DESKTOP, ENTRY

NOW = datetime(2027, 3, 12, 17, tzinfo=timezone.utc)
NOW_MS = int(NOW.timestamp() * 1000)
DAY = 86_400_000
# Cross the New York spring clock change and preserve subsecond precision.
CURRENT = NOW_MS + DAY + 321
OFF = {"mode": "OFF"}
TASK = "800.00000001"

FIXTURE = """
({account, patch}) => {
  const ipc = window.__TAURI_INTERNALS__;
  const invoke = ipc.invoke;
  ipc.invoke = async (name, args) => {
    if (!["funding_view","funding_status","funding_preview"].includes(name)) {
      unexpected.push(name);
      throw Error(name);
    }
    const result = await invoke(name, args);
    if (name === "funding_view") return {...result, manual_free:"1000", ...patch};
    if (name === "funding_preview") {
      const {input} = args.request;
      const display = v => v?.mode === "OFF" ? "OFF" : v;
      const grant = patch.grant;
      result.changes = input.action === "authorize" ? {
        max_principal:display(input.max_principal), expires_at_ms:display(input.expires_at_ms),
        strategies:result.changes.strategies,
        task_limits:JSON.stringify({[input.task_id]:{max_principal:input.task_limit,
          allow_additional_principal:input.allow_additional_principal}})
      } : {
        operation:"EXTEND_GRANT", grant_id:grant.grant_id, grant_generation:grant.grant_generation,
        previous_expires_at_ms:String(grant.expires_at_ms), expires_at_ms:input.expires_at_ms
      };
    }
    return result;
  };
  mount(account);
}
"""


def check(page, screenshots):
    files = json.loads(subprocess.check_output(["node", "-e", BUILD], cwd=DESKTOP, input=ENTRY.encode()))
    errors = []
    page.on("pageerror", lambda error: errors.append(str(error)))
    page.set_default_timeout(5000)
    page.route("**/*", lambda route: route.fulfill(
        content_type="text/html", body='<div id="root"></div>')
        if route.request.url == "https://fixture.invalid/" else route.abort())
    page.clock.set_fixed_time(NOW)
    dialog = page.get_by_role("dialog")

    def button(name):
        return page.get_by_role("button", name=name, exact=True)

    def mount(account="controlled", **patch):
        page.goto("https://fixture.invalid/")
        page.add_style_tag(content=files[".css"])
        page.add_script_tag(content=files[".js"])
        page.evaluate(FIXTURE, dict(account=account, patch=patch))
        expect(page.locator(".fund-head").first).to_contain_text(account + " · USDT")

    def capture(name):
        assert dialog.evaluate("d=>d.scrollWidth<=d.clientWidth+1 && d.scrollHeight<=d.clientHeight+1")
        if screenshots:
            dialog.screenshot(path=screenshots / name)

    def verify(*inputs):
        expected = [dict(name="funding_preview", account_id="controlled", environment="live", input=data)
                    for data in inputs]
        previews = page.evaluate("calls.filter(c=>c.name==='funding_preview')")
        assert previews == expected, previews
        assert not page.evaluate("unexpected") and not errors, errors

    for account, patch in (("personal", {}), ("controlled", {}), ("controlled", {"grant_switches_available": False})):
        mount(account, **patch)
        button("Set up strategy funding").click()
        expect(dialog.locator('[name="days"]')).to_be_visible()
        expect(dialog.get_by_role("switch")).to_have_count(0)
        verify()
    print("PASS personal and controlled without verified capability have no switches")

    mount(grant_switches_available=True)
    cap = dialog.get_by_role("switch", name="Limit total grant principal")
    term = dialog.get_by_role("switch", name="Set a grant deadline")
    days = dialog.locator('[name="days"]')
    amount = dialog.locator('[name="amount"]')
    previews = []
    for cap_off, term_off in ((False, False), (True, False), (False, True), (True, True)):
        button("Set up strategy funding").click()
        expect(dialog).to_contain_text("Controlled live")
        expect(cap).to_be_checked()
        expect(term).to_be_checked()
        amount.fill(TASK)
        days.fill("7")
        if cap_off:
            cap.uncheck()
        if term_off:
            term.uncheck()
            expect(days).to_have_count(0)
            term.check()
            expect(days).to_have_value("7")
            term.uncheck()
        else:
            expect(days).to_have_value("7")
        expect(cap).to_be_checked(checked=not cap_off)
        expect(term).to_be_checked(checked=not term_off)
        expect(amount).to_have_value(TASK)
        if cap_off and term_off:
            capture("grant-switches.png")
            amount.fill("")
            button("Review impact").click()
            verify(*previews)
            amount.fill(TASK)
        button("Review impact").click()
        expect(dialog.locator("button.primary")).to_be_enabled()
        expect(dialog.locator("dl").first).to_contain_text(TASK)
        for text, present in (("Total cap off", cap_off), ("No grant deadline", term_off)):
            expect(dialog.get_by_text(text, exact=True)).to_have_count(int(present))
        grant_id = page.evaluate("calls.filter(c=>c.name==='funding_preview').at(-1).input.grant_id")
        assert UUID(grant_id).version == 4
        previews.append(dict(action="authorize", grant_id=grant_id, task_id="desktop", task_limit=TASK,
                             max_principal=OFF if cap_off else TASK, expires_at_ms=OFF if term_off else str(NOW_MS + 7 * DAY),
                             strategy_ids=["alpha"], allow_additional_principal=False, allow_rotation=False))
        verify(*previews)
        button("Cancel").click()
    print("PASS four independent Grant modes, preserved values, required finite Task and exact preview requests")

    def existing(**terms):
        grant = dict(grant_id="grant", grant_generation="7", revoked=False, expired=False,
                     principal_limit="900", remaining="750", committed="150", extension_available=True)
        # Keep renew advertised even for missing deadlines to exercise the UI guard.
        mount(grant={**grant, **terms}, allowed_actions=["renew"], strategies=["alpha"], tasks=["desktop"],
              allocatable="650.00000001")
        page.get_by_text("Limits and grant", exact=True).click()

    existing(expires_at_ms=CURRENT)
    previews = []
    for hours in (24, 48):
        button("Budget and expiry").click()
        choices = dialog.get_by_role("combobox", name="Grant deadline")
        expect(choices.locator("option")).to_have_count(3)
        choices.select_option(label=f"Add {hours} hours to the current deadline")
        target = str(CURRENT + hours * 3_600_000)
        expect(choices).to_have_value(target)
        expect(dialog.locator('[name="deadline"]')).to_be_disabled()
        expect(amount).to_be_disabled()
        expect(dialog).to_contain_text("1:00:00 PM")
        if hours == 48:
            capture("grant-extension.png")
        button("Review impact").click()
        expect(button("Confirm extension")).to_be_enabled()
        expect(dialog).to_contain_text("Individual deadlines and STOP remain unchanged")
        previews.append(dict(action="renew", expires_at_ms=target))
        verify(*previews)
        button("Cancel").click()
    print("PASS +24h and +48h from exact current expiry across New York DST, deadline-only preview")

    existing(expires_at_ms=CURRENT, extension_available=False)
    button("Budget and expiry").click()
    expect(dialog.locator('[name="deadline"]')).to_be_visible()
    expect(dialog.get_by_role("combobox")).to_have_count(0)
    verify()
    for terms, label in (({"deadline_disabled": True}, "No grant deadline"), ({}, "—")):
        existing(**terms)
        expiry = page.locator(".fund-numbers div").filter(has=page.get_by_text("Grant expiry", exact=True))
        expect(expiry.locator("dd")).to_have_text(label)
        expect(button("Budget and expiry")).to_have_count(0)
        expect(button("Extend grant deadline")).to_have_count(0)
        verify()
    print("PASS no suggestions without capability, no renewal for disabled/unknown term, no confirms")


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Run without Python optimization to enable assertions")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--screenshots", type=Path)
    args = parser.parse_args()
    with sync_playwright() as pw:
        browser = pw.chromium.launch(channel="chrome", headless=True)
        try:
            check(browser.new_page(service_workers="block", locale="en-US", timezone_id="America/New_York",
                                   viewport={"width": 1200, "height": 1600}), args.screenshots)
        finally:
            browser.close()
