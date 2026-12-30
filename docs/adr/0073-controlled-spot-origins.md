# ADR 0073 · Recover historical Spot ownership with an empty order prefix

Accepted for private controlled fixtures on 27 December 2026. Extends [unranged quarantine](0047-mixed-spot-quarantine.md). [Delayed placement attribution](0072-controlled-spot-attribution.md) still requires an existing local reservation.

## Decision

When no local order survives, the existing account observation remains the sole source of held resources. After the first verified empty-prefix observation, a newer complete cut may include historical evidence in the same Journal event. The controlled responsibility view labels each native obligation once. The underlying account quarantine, ledger and executable order index stay unchanged.

The original writer must have exported an independently retained [origin](../../native/myrmeon-core/src/spot_origins.rs) after installing the direct placement acknowledgement. It binds writer epoch, domain, run, timeline, account UID, logical order, attempt, authorization generation, terms and native identity. The export requires the original personal request or an approved decision with historical contract, generation, allocation, Task and book. A matching alias alone proves nothing.

A second source must supply a [statement](../../native/myrmeon-core/src/spot_statement.rs) covering every configured symbol from ID zero through the inclusive cut. Require exact open rows, ordered native identities, consistent execution quantities, gross amounts and quote fees. Reject omissions, replacements and insertions behind a prior cut. A controlled execution explicitly marked with pending commission may finalize that field once. A confirmed zero is final.

An ordinary refresh keeps earlier evidence for continuity. Until a new statement validates the current cut, the view shows external responsibility. Replay checks prior claims and statement continuity. A checkpoint validates the retained evidence against its own head and depends on the independently verified Journal prefix for earlier transitions.

## Trust boundary

The caller must obtain both expected digests independently. A digest supplied by the source under test cannot establish completeness. The optional signed-loopback comparison in [Runtime](../../native/myrmeon-runtime/src/service/independent_spot.rs) checks exact pages before publishing known orders for a closed fixture interval. Its archive and the flat Core statement are separate test inputs. Neither proves a real venue's retention policy.

No production importer, new lease, placement, cancellation, callback, balance release or historical posting follows. Missing archives keep the exposure restricted. A fully automatic restore needs an independently authenticated archive, durable fill and fee accounting, and a separate authorization decision.
