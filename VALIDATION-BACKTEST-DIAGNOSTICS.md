# Backtest diagnostics · development validation

Windows x64, 2027-01-01. Source changes after 2.5.1. The tagged release and existing installation have no new diagnostic tool.

## Observed results

- The 2.5.1 development checkout ran 347 MCP tests. 345 passed. Two portfolio tests skipped because the retained synthetic input directories were absent. The [new suite](mcp/tests/test_backtest_diagnostics.py) covers ten scenarios. The full command from `mcp/` was `python -X utf8 -B -m unittest discover -v -s tests -p "test_*.py"`.
- The 2.5.1 development Replay build passed two Rust binary tests. Eleven synthetic CLI comparisons with the previous binary covered successful completion, a limit abort, quality refusal, malformed JSON, argument errors, callback failure and unchanged alternative entry points. Exit codes and default stderr matched. Enabled configured cases emitted two bounded records. Variable wall times and generation timestamps were excluded from cross-run comparisons.
- The isolated 2.5.1 stdio server advertised 80 public tools. An Agent research client enabled eleven narrow reads. It rejected an unlisted ID, listed the queued task, observed launch and saw `FAILED`, `REPLAY_FAILED`, exit `1` and `INVALID_JSON`. A repeated read preserved the exact task file. The client refreshed the list before reading terminal details.

## Reproduction and limits

Use a disposable data root, initialized research documents, test principal, research grant, ledger and audit path. Create a synthetic queued task directly in the test ledger with the matching hashes of a malformed JSON configuration and the development Replay executable. Start the source MCP server over stdio and attach the research client. Query the trace before and after the test owner calls `step_queue`. Wait for the child and call `finish` under the ledger transaction. Compare repeated reads and the task bytes. No user grant or installed workspace is needed.

This exercised the source transport, task owner and a real 2.5.1 development Replay binary on synthetic input. The test bypassed the submission path and installation selection. It did not qualify a native build for a different branch, run the full Rust suite, validate a desktop session or installer, call a paid model, use real trading data or publish a release.
