# ADR-0012 · Dynamic strategy cancellation and order ownership

## 2026-12-21 · Dynamic cancellations and profit evidence · Unreleased

Manual accounts have no static execution grant. Status could show an order as cancellable while both dispatch and wind-down then failed to obtain a deadline from a sole static grant.

[ADR-0015](0015-risk-journal.md) revises the candidate dispatch acknowledgement boundary. [ADR 0028](0028-cancellation-evidence.md) extends the private design to explicit refusals, fresh authorization and identity checks for superseded orders.

The owner can cancel an identified cash strategy order under its current contract, including after expiry, revocation or renewal of the same Grant. Cancellation reuses the service deadline, contract, allocation, grant generation, order revision and journal receipt. Automatic wind-down still requires a lease and approved exit terms. Group exit readiness checks the lease too.

Separate durable ownership from execution eligibility. A fabricated static grant or reactivated lease would conflate cancellation with placement. This adds no lock or journal type.

A cancel request preserves reservations and confers no trading authority. Fills can arrive until the venue confirms cancellation. STOP, identity conflicts and pending ownership changes still apply. Replacement contracts, cancellation across restart and disposal of positions filled after expiry remain open.

Each market covered personal cancellation while active, expired, revoked and renewed, plus automatic cancellation. The simulated writer received each original order ID once and nothing before acknowledgement. Personal redelivery did not send again. Stale revisions, wrong contracts and wrong principals failed. Group readiness stayed false without a lease. Automatic cancellation waited for both journal acknowledgements.

[Core](../../native/myrmeon-core/src/capital.rs) · [Runtime](../../native/myrmeon-runtime/src/service/operator.rs) · [Tests](../../native/myrmeon-runtime/src/service/operator_sim_tests.rs)

## Cancellation after Grant renewal (unreleased)

Renewal previously stranded resting orders. The core retains the original Grant generation. The runtime checks the order, execution ID, allocation and current contract. Cancellation waits for renewal acknowledgement. The owner can then cancel the original order without restoring automated cancellation or trading rights. Spot and prediction simulations replayed the renewal journal, restored the core from a checkpoint, matched both semantic digests and cancelled once. Full process restart and contract replacement remain unverified.

`cargo test --locked -p myrmeon-runtime --lib --features polymarket-native,capital-controlled-fixtures desk_owner_cancel -- --test-threads=1` (run in native).
