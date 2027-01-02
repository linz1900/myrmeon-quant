# ADR-0236 · Verified external report pages

Accepted in development. Experiment summaries describe results and identify the report, but they cannot establish what the author wrote about execution costs or caveats. Arbitrary path reads would expose unrelated files. Embedding prose in every experiment response would increase transfer costs and unnecessarily disclose private evidence.

The [experiment handler](../../mcp/myrmeon_mcp_experiments.py) accepts an experiment ID and pagination only. Each page checks the registered experiment identity and owner, resolves the registered Markdown reference under the report root, and decodes only the bytes whose SHA-256 matched. Reads are bounded by the existing 256 KiB report cap. Rechecking the entire report on each page costs extra local reads but detects edits between calls without a cache, migration or new lifecycle. Missing, changed, oversized or invalid UTF-8 content returns no prose. The tool does not recover the ledger or start a runner.

The discovery marker `_meta["myrmeon/result"] = "research-report/1"` identifies the [page format](../../mcp/README.md#reading-an-external-research-report). The research audience and closed-world read hints describe eligibility and effects, not permission. Existing capability checks, client sharing rules and principal isolation still apply. Treat the text as private, untrusted data. A matching digest establishes content identity, not accuracy or safety.

See [regression checks](../../TESTING.md#external-report-pages). Revisit buffering and pagination if the registration cap or encoding changes. Do not extend this protocol to arbitrary attachments or native Backtest results.
