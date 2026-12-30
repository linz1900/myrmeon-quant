# ADR 0112 · One built-in account refresh across a shared pause

28 December 2026 · Accepted for a disposable test owner · [Previous callback decision](0111-rust-paper-callback.md) · [Worker gate](../../../plans/2.5.0/M-ENGINE.md#shared-worker-and-the-first-fresh-decision)

## Context

A built-in indicator consumes ordered market data. Its position can change while the Worker is paused. Replaying the last bid to refresh the account would advance the indicator twice. Delivering fill callbacks to an unsubscribed Worker would change its program contract. The owner still has to prove the entire economic suffix, including the other strategy's trades.

## Decision

- Keep the controlled seven-row settlement proof and the genuine pause and review gates. The [test owner](../../native/myrmeon-runtime/src/paper_observer.rs) selects the snapshot case separately from both observer policies. Select the same profile for a valid statement and for a disputed one. The profile cannot grant a lease.
- Require a single unnumbered [catch-up frame](../../native/myrmeon-runtime/src/paper_overlap.rs) containing the authoritative account and a request for a verified checkpoint. Reject numbered inputs, an observation payload, an invalid account or a second refresh. Bind its account digest to the verified Worker image before handoff.
- Check the original program, market history, indicator bytes, accepted decision, pending and receipt digests, and input boundary. Allow the new owner binding and verified account to change. Demand fresh market data for a decision. An accepted no-order is a separate decision, with its own input and receipt. Verify publication before a subsequent signal.
- [Compare](../../tools/compare_paper_callbacks.py) each restored run with an uninterrupted run of its own program and decision sequence. Then compare only the common orders, ledger effects, signals with market depth and final account across programs. The two external programs additionally agree on callback history and manifest. The built-in case has separate opening books and EMA state, with no callback memory.

## Consequences

[ADR 0113](0113-paper-first-fee.md) adds the first-charge Core experiment. The Worker comparisons here still use an already posted fee.

The unchanged accumulator during recovery and its next output test two different properties. The next sale requires both the actual position and the expected EMA. All numerical and identity pins describe one local Spot fixture. No default Service, Worker protocol, saved strategy format, authority, market capability or fee recognition rule changes. A late confirmation still describes a charge already posted at execution. See [procedure](../../TESTING.md#compare-the-three-managed-workers) and [observations](../../../plans/2.5.0/evidence/engine/builtin.md).
