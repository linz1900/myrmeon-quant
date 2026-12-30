# ADR 0187 · Separate an earlier PAPER pause from a stopped replacement

Accepted 29 December 2026. Extends [ADR 0181](0181-paper-risk-veto-replay.md) and [ADR 0179](0179-shared-paper-first-sessions.md).

## Problem

Losing either original connection before any bytes are written can leave a sale accepted, refused and fully released. The replacement needs to compare the ledger with the venue. Separately, the persisted `RESUMING_PAUSE` entry retains the old Worker proof. Returning its success flags in current status makes the interrupted candidate look clean.

## Decision

In [strategy status](../../native/myrmeon-runtime/src/service_lifecycle.rs), clear the current clean and cross-Service restore flags and return null current final proof and states while the registry holds `RESUMING_PAUSE`. Keep the historical pause, command, verified resume, receipt comparisons and registry bytes intact. A subsequent proven clean STOP retains its own proof. Clean restore already excludes a pending resume. Do not change admission or issue another review.

In the [test-only fee adapter](../../native/myrmeon-runtime/src/recovery/paper_first_adapter.rs), allow the Gateway's `StopClosed` digest under the existing single-sale unsent proof. Require the accepted sale, installed reservation, exact no-send attempt and full matching release with no writer progress or venue identity. Compare every other order with its venue terminal. A reason digest alone establishes neither the cause nor permission to execute. The process observer supplies the original connection evidence.

## Limits

The status change is shared Runtime code. The extra fee comparison requires `test` and `paper-fee-fixtures`. The ordinary financial replay rule, approval count, send gate and strategy state on disk are unchanged. Restoring books conveys no authority to run a Worker.
