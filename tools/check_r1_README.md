# R1 isolated acceptance tooling (W4)

Everything here is test-only and loopback-only: a fresh temporary profile directory,
a fresh isolated PostgreSQL cluster from `<pg-bin>`, synthetic
credentials/accounts, and a numeric-loopback Polymarket peer. No real network,
profile, credential or order data is read. Never point these at an installed app or
a production database.

## Isolated personal recovery

Build the native test binaries with `polymarket-native,capital-controlled-fixtures`.
These probes create a disposable PostgreSQL cluster and synthetic credentials.
They use the real CLI, Supervisor, Service, Journal and Reader. The LIVE-only
approval projection is a fixture. Run with Python assertions enabled.

```
python tools/check_desk_funding.py <test-bin> <pg-bin>
python tools/check_desk_funding.py <test-bin> <pg-bin> --scenario late-renewal
python tools/check_desk_funding.py <test-bin> <pg-bin> --scenario expiry
python tools/check_personal_resume.py <test-bin> <pg-bin>
python tools/check_personal_resume.py <test-bin> <pg-bin> --fault late-stop
python tools/check_personal_resume.py <test-bin> <pg-bin> --fault changed-reader
python tools/check_owner_claims.py <personal-bin> <pg-bin> --personal --reader-resume-check
```

The SPOT test directory includes Replay. A single failed open-orders read during
restart forces the Service to block before starting the Reader. The negative
cases change the reviewed Reader configuration before resume or issue a durable
STOP just before the final status check. The prediction test uses a personal-only
directory without Replay or Worker and checks an already-started Reader.
Both directories require Control, Supervisor, Trading Service, Journal and Reader.
The peer must observe zero order submissions throughout recovery.

The funding probe uses the same SPOT directory. It checks the native grant
review against a synthetic 10,000 USDT desk, a 3,000 grant, a 2,000 task limit
and an 800 posting. It also checks a top-up, a return, a second allocation,
renewal, two maintenance restarts and revocation. The owner reconstructs the
review digest when it receives CONFIRM_PRINCIPAL. Inserting a second posting
between preview and confirmation must invalidate the original preview. Direct
unreviewed postings, a wrong settlement asset or account, an oversized task,
and a missing source must all be refused.

For the controlled Spot desk only, the probe then reviews a one-time
`EXIT_PRINCIPAL` through the private `capital exit-principal` command. The approval
binds the original grant, generation, allocation, amount and current financial
revision for up to 60 seconds. The grant must have expired or been revoked.
STOP, protection and unresolved obligations still block a new exit. No other
cash or destination can be specified. The fixture checks that returning 2,000
restores the original desk to 10,000 without enabling further funding. It
rechecks the receipt after a third maintenance restart. An offline review
acknowledgement alone cannot establish that money moved. A lost reply requires
a receipt lookup using the original command. The same review cannot post twice.
The late-renewal case records a review while the owner is stopped, revokes
the installed grant, restarts and delivers the old review twice. Both attempts
must fail without posting. The expiry case waits for the original grant to
expire naturally, then checks that an ordinary return fails and a separately
reviewed exit succeeds once. These tests never enable a Live account or
start a strategy Worker.

The second maintenance window allows a durable read while STOP prevents a
reviewed renewal from taking effect. The probe also checks that the offline
owner cannot supply the evidence needed to record another approval. After
expiry and recovery the probe explicitly requests replacement by referencing
the original command ID and expiry. Only an uninstalled, expired single-account
renewal can be replaced this way. The grant, credential, generation and terms
must match. Both the old command proof and its retirement link are retained.
The probe expects diagnostic errors for attempted substitutions. No strategy
is activated and no orders are sent.

## Safe flags

`tools/check_owner_claims.py` (legacy personal GTC flow; default behaviour unchanged):

- `--no-whole-account` — for the isolated personal fixture only: recovery config is
  reduced to `{pg}`; `account_witness`, `account_witness_sha256` and `venue_tape`
  are omitted; `peer-state`/`peer-tape` must not exist before or during the run;
  durable per-order evidence and the current account-watch observation are kept.
- `--expect-blocker EXTERNAL_ACCOUNT_WITNESS_REQUIRED` — record the expected old-code
  rejection (baseline only) and stop; it never advances to recovery.
- `--keep-dir DIR` — keep the temporary run directory for raw evidence (otherwise it
  is deleted). It must not contain `test/` yet.

`tools/check_r1_acceptance.py` (fault injection + evidence export):

```
python -u tools/check_r1_acceptance.py \
  --bins <candidate-personal-bins> --pg-bin <pg-bin> \
  --root <fresh-empty-root> --evidence-dir <fresh-evidence-dir> \
  --cases C1C2,C3,C4,A1
```

Cases: `C1C2` (kill with peer post recorded/no durable fill or terminal -> late
fill evidence -> duplicate report + restart -> resume + distinct new order),
`C3` (open order recovery then cancel-fill race with two distinct fills 4 and 6),
`C4` (user emergency STOP + restart + explicit resume refused; one real 3 s control
query timeout at the `operator_live` bridge projection), `A1` (headless first GTC
place/cancel; 7 fields only, `visible_without_receipt` stays unverified).

`tools/export_r1_evidence.py` builds `build-manifest.json`, the 9-row
`observations.json`, copies proof/raw, and writes `coverage.json`/`uncovered.md` plus
the authoritative `checks/compare.py` output. It never copies `expect` into
`observed`: a field is counted only when its measured value compares equal.

B1–B3 are unit-only: run

```
cargo test --release --locked -p myrmeon-runtime \
  --features capital-controlled-fixtures,polymarket-native,interval \
  --lib account_watch::tests -- --nocapture
```

and pass the log via `--b-cargo-log`. Only the emitted `R1_OBSERVED` fields are
recorded; system-level expected fields absent from those pure `ResourceView` tests
are listed as uncovered.

## Controlled peer options (`tools/polymarket_native_peer.py`, all opt-in)

- `collateral_units` — starting pUSD 6-dp units (default 20_000_000; A1 uses 100_000_000).
- `external-deposit.json` — simulated external deposit `{deposit_units}` added to
  venue total/free only; never written to the Journal opening or PnL (A2 design).
- `wire_amounts` — allowed exact `[makerAmount, takerAmount]` wire pairs (A group).
- `initial_fill_shares` — first partial fill at accept while the GTC stays LIVE (C3).
- `cancel_fill` — on DELETE, add the remaining quantity at original price as a
  distinct second fill/transaction (legacy cancel-fill and C3).
- `block_ack` — hold the ACK of the first accepted order only (C1); `ack-release`
  releases it manually if ever needed.
- `fail-order-queries` — `/data/order/*`, `/data/trades` and (unless
  `missing_from_open_list` is set) the open-order list endpoints return 503 (C1
  targeted-query outage/all-503 mode). With `missing_from_open_list`, the list read
  succeeds with an empty `{"data":[],"next_cursor":"LTE="}` page.
- `peer-evidence.json` — one-shot late evidence `{fills:[{shares,principal,fee}],canceled}`
  applied to the resting order on the next data read (C2).
- `duplicate_fill_rows` — each fill row appears twice in `/data/trades` (C2 dedupe).
- `external_order_fixture` — serve LIVE resting fixture rows from
  `external-orders.json` alongside local LIVE orders. Legacy single page:
  `{"data":[...],"next_cursor":"LTE="}`. Multi-page wallet form:
  `{"pages":[{"data":[...],"next_cursor":"c1"},{"data":[...],"next_cursor":"LTE="}]}`
  (page 0 has no cursor; later pages are requested by the previous `next_cursor`;
  an explicit per-page `"cursor"` overrides that key). Rows for unregistered
  `asset_id`s pass through unchanged so unknown-market BUY/SELL can be exercised.
- `/data/wallet-open-orders` — the paginated wallet-wide open-order read used by
  the watch (`?cursor=` URL query, `next_cursor`; terminal `LTE=` or empty). First
  page = local LIVE rows + fixture page 0; later pages = their fixture rows.
  `/data/orders` returns the same local + fixture rows flattened as one terminal
  `LTE=` page for legacy callers.

## External open-order cases

- `EXTERNAL` — existing known-asset external-lock scenario; now reconstructs
  completed reads from the wallet endpoint pages (or legacy `/data/orders`).
- `EXTERNAL_UNKNOWN` — standalone: a two-page wallet read where page 1 is an
  unregistered BUY (`999000111`, 20-4 @ 0.50) and page 2 an unregistered SELL
  (`999000222`, 5-3 @ 0.40). Asserts pUSD hold 8, unknown raw-token hold 2, fee
  bound 0.04, pUSD ceiling 11.96, registered outcomes unaffected, and the exact
  two-page `cursor`/`LTE=` read evidence.
- `EXTERNAL_CURSOR` — standalone: wallet pages repeat `next_cursor: "dup-cursor"`;
  the native paginator must stop after the repeated cursor page (two requests per
  attempt) and the watch must remain untrusted (no terminal page, no order effects).
- Run either standalone with `--cases EXTERNAL_UNKNOWN` or `--cases EXTERNAL_CURSOR`
  in a new root/evidence directory; they are excluded from the nine-case export.

## Fixture invariants / limits

- `--no-whole-account` config is exactly `{pg}`; no witness files; the native
  collector must return `account=None`, `account_witness_configured=false`,
  `account_witness_digest=null` and `witness_differences` containing
  `EXTERNAL_ACCOUNT_WITNESS_REQUIRED`.
- C1 kill barrier: peer POST recorded + durable Journal contains ORDER_INSTALLED
  and writer handoff; zero FILL_APPLIED and zero ORDER_TERMINAL at kill. Raw facts
  are queried from the isolated Journal, not inferred.
- C2/C3 verify unique native trade ids, exact fill quantities/fees, original order
  ids and no reposts against `peer.jsonl`.
- A1 uses fee_upper_bps=2500, price 0.8: qty 10 -> worst 10, qty 80 -> 80,
  qty 101 -> 101, qty 30 -> 30 (exact synthetic values).
- A2 is BLOCKED: the fixed 30 pUSD strategy allocation caps owner_free/ceilings at
  30; the expected 40 personal ceiling and worst-80 GTC cannot be funded. No A2
  scenario is run; `proof/A2.json` is an honest blocked assessment.
- UI-only fields are not fabricated: C1 `ui_shows_unknown` and A1
  `visible_without_receipt` remain unverified (headless ACCOUNT_ACTIVITY is only a
  service-side proxy recorded in proof). C4 `timeout_status_unknown` is verified at
  the real `operator_live.accounts()` bridge projection with a real 3 s timeout to a
  local black-hole socket; no desktop click is claimed.

## P1 M3 additions

`tools/check_p1_loopback.py` reuses this tooling's `Fixture`, `Journal`, `Evidence`,
isolated PG and loopback peer for the P1 M3 minimum: R1 resource-case derivation,
T07a offline C3 consumer replay and the focused P/prewake early-REST probe. The peer
gains opt-in `p1` WSS/control/fill-visibility support; legacy fixtures without a
`p1` block are unchanged. See `tools/check_p1_README.md` for the command line,
outputs, status vocabulary, H1 loopback contract and honest pending items.
