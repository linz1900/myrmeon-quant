# Cross-account returns for archived simulations

In **Strategies → Backtests → External simulation**, open the experiment details and select a verified `.portfolio.json` evidence file. Its index selects the scope. The report shows the portfolio, venues, venue-qualified accounts, strategies and individual books. The same strategy identifier across accounts is one strategy group.

The view reads a completed research experiment belonging to the current principal. It does not open a trading service, connect to a venue, change a ledger or grant access to an account. A file digest establishes which bytes were registered. It cannot certify an external producer's completeness, claimed owner or exchange provenance. Only combine independent accounts from one simulation over the same time interval. Never combine alternative runs or an account total with its strategy allocations.

## Using existing local PAPER output

Archive the existing synthetic `header.json` and final `head.json` from each registered local covered PAPER simulation under `research-reports`. Use the original bytes. Do not include credentials, a live installation, a registry or an approval file. No running lane is queried. For example, put this manifest at evidence index 0, its header at 1 and its head at 2.

```json
{
  "schema": "myrmeon-portfolio-sources/1",
  "currency": "USD",
  "covered": [{"header": 1, "head": 2}]
}
```

The header must identify a registered `local-covered-stream/2` PAPER account. The recorded program versions 1, 2 and 3 are supported. Use the first visible event and the final report's exact nanosecond cutoff as the experiment's UTC window. The opening snapshot precedes the first event. The closing snapshot includes all events through the end. Partial prefixes are rejected. A finished tape with pending obligations remains reportable. The calculation checks the bound header and event digest, the included ledger, opening allocation coverage, economic balances and charged fees. This offline view does not replay the program or prove the complete registry of aliases.

Each account's opening strategy allocations sum to its original funds. At closing, add free and reserved units, subtract settlement debt, subtract pending payables and add pending receivables. These quantities must equal the native portfolio lines. Holds and transfer reservations add no extra wealth. Gross posted trading P&L can exclude entry fees. The lot table shows the remaining cost and entry fee, with a dash for a missing final charge. Open FIFO P&L before fees uses eligible native displayed bids only. Pending deliveries stay separate. Native covered sessions have no external deposits or inter-account cash transfers after their initial allocation.

For a simulation starting with USD 400, ending with USD 404.915 and showing USD 0.085 already paid in trading fees, net gain is USD 4.915 and the period return is 1.22875%. The posted sale result of USD 4.955 omits the USD 0.04 entry fee. Subtracting all fees from either figure would give the wrong answer.

## Multiple accounts and historical exchange rates

For an external simulator with posted cash movements, register its original account statements and a manifest together. Each statement must contain all disjoint strategy books of one account. Amounts are signed decimal strings with at most eight fractional digits. Include posted costs in closing economic balances and separately disclose the fee amounts. Supply explicit zero balances when a book is empty. Omitted or null balances, flows or fees signal missing facts. Empty arrays for flows and fees mean no such movements occurred. Use a unique identifier for every posting across all selected accounts.

Here is a complete example for the UTC window from `2026-03-06T15:00:00Z` through `2026-03-11T14:00:00Z`. Register the following three JSON files in the order shown. Indexes are zero-based. The optional `covered` and `statements` arrays can coexist for disjoint accounts. Explicit historical marks price one asset directly or inversely against the reporting currency. No multi-hop conversion or implicit peg is applied.

### scope.portfolio.json

```json
{
  "schema": "myrmeon-portfolio-sources/1",
  "currency": "USD",
  "statements": [1, 2],
  "marks": [
    {"base":"EUR","quote":"USD","rate":"2","source":"sim-open","observed_ns":"1772809200000000000","available_ns":"1772809200000000000","max_age_ns":"0"},
    {"base":"EUR","quote":"USD","rate":"3","source":"sim-mid","observed_ns":"1773023400000000000","available_ns":"1773023400000000000","max_age_ns":"0"},
    {"base":"USD","quote":"EUR","rate":"0.2","source":"sim-close","observed_ns":"1773237600000000000","available_ns":"1773237600000000000","max_age_ns":"0"}
  ]
}
```

### east.json

```json
{
  "schema":"myrmeon-posted-books/1",
  "venue":"east", "account":"wallet",
  "start_ns":"1772809200000000000", "end_ns":"1773237600000000000",
  "books":[{
    "strategy":"shared",
    "opening":[{"asset":"USD","amount":"100"}],
    "closing":[{"asset":"USD","amount":"90"}],
    "flows":[
      {"id":"east-leg","kind":"INTERNAL","transfer_id":"move","asset":"USD","amount":"-20","at_ns":"1773023400000000000"},
      {"id":"deposit","kind":"EXTERNAL","asset":"USD","amount":"20","at_ns":"1773023400000000000"},
      {"id":"withdraw","kind":"EXTERNAL","asset":"USD","amount":"-10","at_ns":"1773023400000000000"}
    ],
    "fees":[]
  }]
}
```

### west.json

```json
{
  "schema":"myrmeon-posted-books/1",
  "venue":"west", "account":"wallet",
  "start_ns":"1772809200000000000", "end_ns":"1773237600000000000",
  "books":[{
    "strategy":"shared",
    "opening":[{"asset":"EUR","amount":"25"}],
    "closing":[{"asset":"EUR","amount":"17"}],
    "flows":[
      {"id":"west-leg","kind":"INTERNAL","transfer_id":"move","asset":"USD","amount":"20","at_ns":"1773023400000000000"}
    ],
    "fees":[{"id":"fee","asset":"EUR","amount":"1","at_ns":"1773023400000000000"}]
  }]
}
```

## Registering and reading the example

Compute SHA-256 over each file's exact bytes, including the Markdown report. Follow the [experiment registration procedure](research-workflow.md#independent-experiments) and substitute actual file digests for the placeholders below. The two statement files are the source records. A preview verifies the inputs. To save that experiment, repeat the registration without `preview`.

```json
{
  "preview":true,
  "hypothesis":"Does the portfolio have a positive gain after posted fees?",
  "market":"local", "contract":"two simulated wallets", "direction":"both",
  "status":"COMPLETE", "parameter_version":"1", "parameters":{},
  "window":{"start_utc":"2026-03-06T15:00:00Z","end_utc":"2026-03-11T14:00:00Z"},
  "sources":[{"id":"east.json","sha256":"<east digest>"},{"id":"west.json","sha256":"<west digest>"}],
  "execution":"posted simulation", "fees":"included", "slippage":"included",
  "latency":"historical", "initial_capital":"100 USD and 25 EUR", "metrics":{},
  "report":{"id":"review.md","sha256":"<report digest>"},
  "evidence":[
    {"id":"scope.portfolio.json","sha256":"<manifest digest>"},
    {"id":"east.json","sha256":"<east digest>"},
    {"id":"west.json","sha256":"<west digest>"}
  ],
  "task_ids":[], "sample_size":2, "result":"15 USD net gain"
}
```

Use the resulting identifier with `read_research_experiment` or open the same row in the desktop.

```json
{"experiment_id":"<returned experiment ID>","portfolio":{"evidence":0}}
```

The response schema is `myrmeon-portfolio-returns/1`. Selecting the whole experiment or an archived ledger page remains a separate read. The portfolio reader accepts at most 32 MiB of referenced JSON, 64 distinct books, 4,096 unique external postings and 2,048 returned valuation marks. It checks references and rehashes the very bytes being parsed.

## Reading the result

- Portfolio opening value is USD 150. Closing value is USD 175. The paired USD 20 is a withdrawal from the east account and a contribution to the west account. It cancels within the portfolio and the shared strategy. No FX conversion of an eliminated pair is needed.
- Portfolio net outside contributions are USD 10. Net gain is closing value minus opening value minus net outside contributions, or USD 15. The disclosed EUR 1 fee was worth USD 3 at its posting time and is already included.
- Modified Dietz divides net gain by opening value plus each signed contribution weighted by the fraction of the interval remaining after its posting. The denominator is USD 155. The result is 9.67741935%. A nonpositive denominator leaves the percentage unavailable. Each scope recalculates its own numerator and denominator.
- A matched transfer needs exactly two different books, one transfer ID, equal and opposite amounts, the same asset and the same economic timestamp. Use separate posting IDs for the two legs. Record transfer fees separately. An incomplete or conflicting pair withholds affected flow totals and returns. An identical posting ID with identical contents counts once. Conflicting reuse rejects the input.
- The latest observed eligible quote must have been available by the cutoff. Ties use the later availability time. A conflict at that point, a stale or missing price, or a future-only series leaves the relevant amount unavailable. Read the reason, native amounts, priced subtotal and used marks together. Each nonzero amount is converted at its own timestamp with signed floor to eight decimals. Corrections use only the change from the last confirmed fee and the correction's own rate.
- Missing or unpriced costs withhold the affected return. An unknown fee cannot be treated as zero. External posted statements carry no independently verified lot or realized trading attribution. Their account-level economic return does not supply those fields.
