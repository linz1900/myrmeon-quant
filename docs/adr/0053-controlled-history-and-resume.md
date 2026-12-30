# ADR 0053 · Bind the exchange read and resumed decision to their own evidence

Accepted for controlled development on 27 December 2026. This extends [ADR 0051](0051-independent-spot-sale.md) and [ADR 0052](0052-paused-worker-commit.md) without enabling either path on live accounts.

## Exchange history

An internally consistent trade list can be incomplete. A second observation can also supersede an old one without changing the Core head. The [controlled native reader](../../native/myrmeon-runtime/src/binance/watch/independent_spot.rs) reads both wallet boundaries, all open orders and a complete trade page for each authorized symbol over loopback TLS. The peer verifies each signed request. The fixture additionally attests counts and a common cut. This is a test protocol, with no assumed equivalent on an actual exchange.

A new acquisition invalidates the previous proof and any outstanding handoff before I/O. Failed reads leave the owner without a current proof. Only an exact match to the latest successful cut can proceed. The [Service](../../native/myrmeon-runtime/src/service/independent_spot.rs) retains the full value for this bounded case. A version 2 acceptance retains the count evidence for deterministic replay. Older version 1 records keep their earlier meaning. Replay never restores dispatch authority.

## Recovery and the first book

The [process fixture](../../native/myrmeon-runtime/src/service/rv5_paused_fills/process.rs) starts the Trading Service owner loop in separate test processes. Only the bootstrap prefix is seeded. A synthetic peer independently tracks delivered reports and supplies a read-only recovery cut. The ordinary Service consumes subsequent venue reports, restores its economic state and writes its own Journal. Keep sending stopped throughout. The test hooks cannot be selected by a normal executable.

Bind the first decision to the account projection from the verified economic head, the original owner and the exact Worker checkpoint. A strategy-specific callback cursor can lag behind the account. Require the first book to follow the logical time of the entire verified prefix, including unrelated events. Compare the first [Worker engine draft](../../native/myrmeon-runtime/src/worker/paused_decision.rs) and resulting state with uninterrupted execution. One input is consumed. No decision is accepted by the Service and no executable proposal is issued.

## Limits and reconsideration

The bounded reader is synchronous and unsuitable for the ordinary trading loop. Before production use, require a venue-supported completeness argument, independent freshness through first write, and asynchronous reads outside the owner loop. The test owner handles small checkpoint files, fixed identities and deterministic callbacks. A real live handoff still needs an authorized pause image, current lease, validated market source, approval and duplicate-safe acceptance. See the [validation record](../../VALIDATION-2.5.0.md#signed-history-and-service-restarts).
