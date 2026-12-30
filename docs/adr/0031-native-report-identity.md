# ADR 0031 · Native report identity at finalization

Adopted for private 2.5.0 development. Applies to native Backtest reports.

A bounded result summary cannot identify every byte a client later reads. The [task ledger](../../mcp/myrmeon_mcp_ledger.py) pins the SHA-256 digest, length and index digest of one report snapshot at first terminal finalization, including recovery. Repeated completion and cache rebuilding cannot replace that proof. The summary retains its existing meaning.

The [reader](../../mcp/myrmeon_mcp_reports.py) verifies the entire report on every page. A rebuilt index must match the terminal record. The [client](../../ui/backtest_client.py) binds task, report, field and cursor throughout assembly. Legacy tasks without original proof remain visible as unverified. A newly computed value cannot establish which file was present at completion.

This choice costs a sequential read for each page. Finalization and cold index construction use memory proportional to report size. The proof assumes the terminal record is trusted and cannot detect substitution before the first observation. See [evidence and limits](../../../plans/2.5.0/evidence/phase7/report-proof.md). Revisit before applying the design to external reports or adopting a different large-file access method.
