# ADR 0193 · Read one LIVE Trading Records screen at a single durable head

Accepted 29 December 2026 for post-RC01 development. Applies to the lane view in [N8](../../../plans/2.5.0/COVERAGE.md#additional-findings).

## Context

Trading Records requested performance, assets, recent fills and its visible page independently. Each request could read and replay all durable epochs. An append between requests could also put two different financial revisions on one screen.

## Decision

`lanes.live_records` uses the existing read authorization. One `history-live-view` invocation reads one repeatable-read, read-only transaction and replays its verified epochs once. It projects the three initial pages and the selected page against the same order set. A matching first page appears once on the wire. The response contains at most four entries with a common limit from 1 through 100. The existing maximum replay event count still applies.

The bridge checks the selected service, book or strategy, journal stream, prefix, digest, financial revision and exact requested pages together. The screen rejects mismatched accounts and clears the group on read failure. Changes of lane identity reset the visible offset. Every new page or refresh acquires its own snapshot. A previous successful result carries no trading authority.

## Consequences

There is no shared mutable Core, new lock, extra approval or persistent snapshot. The initial cost of reading a long Journal remains. The single-page interface and contract-specific selectors stay available. The aggregate interface has no contract selector and does not merge manual and contract books. A missing required part makes the grouped screen unavailable. See the [verified scope](../../../plans/2.5.0/evidence/engine/live-records-view.md).
