# ADR 0108 · Native partial fills across a managed PAPER pause

28 December 2026 · Accepted for a private controlled test · Extends [ADR 0105](0105-paused-python-event-delivery.md).

## Problem

Two identical purchases at a single price can represent different trades on the same order. A comparison that counts orders, checks only the last report or reconstructs a net balance can lose a fill without detecting a difference in the final account. The first resumed decision can then be wrong even if cash is right.

## Decision

Use an additional, explicitly selected test profile for the original two-IOC pause. Keep the original pause, original installation, stopped sibling, two approvals and single-Spot restrictions. The new profile requires the reviewed Python callback and a threshold of three. A different profile continues to check the earlier two-whole-order case with either threshold.

1. The [controlled simulator](../../native/myrmeon-runtime/src/venue.rs) requests a one-shot split of the best remaining ask in the [matching view](../../native/myrmeon-core/src/simulation.rs). Each execution goes through ordinary depth consumption, counterparty accounting, native ID generation and tape publication. One book and one counterparty ledger remain authoritative. The split is local to the test. Historical data is unchanged.
2. The [test Service](../../native/myrmeon-runtime/src/service/paper_recovery_cuts.rs) holds the reports, forwards the two ACKs and pauses before delivery. Release the first partial alone so the [parent](../../tools/check_shared_paper_settled.py) can measure both open orders and their holds. Release the second trade and first terminal, then select a durable head. Release the other order's fill while the parent holds an independent read-only PostgreSQL cursor. The Service closes the live interval against all three rows in the frozen read.
3. The test-only [settlement witness](../../native/myrmeon-runtime/src/recovery/paper_settlement_partial.rs) uses `myrmeon-paper-settlement/3`. It binds two ordered lists of fill event IDs and one terminal per order. A disposable replay starts from the original prefix, derives the expected simulator reports from the ACKs and the fixed experiment, and compares complete generated events and the subsequent account observation. The [overlap](../../native/myrmeon-runtime/src/paper_overlap.rs) uses `myrmeon-paper-overlap/2` and requires a separate pin on the independently observed interval. Earlier schemas keep their original cardinalities. No alternative interpretation is attempted after a failed partial proof.
4. The original [subscription](../../native/myrmeon-runtime/src/paper_observer.rs) and staged [Worker](../../native/myrmeon-runtime/src/worker/paused_fills.rs) agree on `myrmeon-paper-fills/2`. Check the exact projected order boundaries, three distinct native trades and the original callback state before evaluating any new quote. Compare the entire changed engine against a separate prediction and retain the independent input, receipt and accepted-decision positions. A successful comparison never supplies permission to send. Use the existing gateway, fresh book, review and first-write checks.

The additional [redelivery experiment](../../native/myrmeon-runtime/src/service/paper_repeated.rs) repeats exact reports captured from this installation. It inserts them before the second partial reaches the owner. The test Service records the result after applying each message. The parent compares the report digests, event ID, financial revision and ledger hash against the first posting. A repeated report from a stopped sibling cannot establish behavior for a new sibling fill.

[ADR 0109](0109-paused-fee-confirmation.md) extends this experiment with a separately enrolled fee-bearing profile and fresh account statements.

## Alternatives and limits

Splitting a stored report would bypass the matcher, trade tape and native identities. Inferring the shape from an observed row count would allow an incomplete interval to select the older contract. General variable-length recovery would also require rules for incomplete cumulative quantities, cancellations, other owners, late fees, contradictory evidence and visibility across restarts. Keep this exact shape behind the test owner and both controlled features while that work remains open.

The simulator helper uses the Core client-range fixture feature. Its caller also requires capital-controlled fixtures, a loopback zero-fee Spot setup and the initial test markers. The ordinary Service cannot issue this proof. Neither placement on an external venue nor any product format migration is authorized. The synthetic trades already exist before PAUSE. The timing test concerns delivery and posting, with the second order committed during the database read. See [measurements](../../../plans/2.5.0/evidence/engine/partial.md) and the [procedure](../../TESTING.md#native-partial-fills-on-a-paused-worker).
