# ADR 0184 · Reuse registered Spot inputs in Custom backtests


Accepted 29 December 2026 for private development.

The Custom form previously showed three catalogs but populated its submission only through registration, validation or a segment workflow. The existing receipt contract requires an input checksum alongside the dataset ID and alias. Re-uploading data would create another record and could change its identity.

Expose the registered local SHA-256 as optional metadata in `list_datasets`. Do not hash catalog files or fetch an archive during discovery. Offer local Spot rows with a valid pin and alias. Take the exact reference from a single-source Spot version whose alias matches the selected input. Keep strategy labels, manifest digests and version chronology for display. A different source clears the previous strategy. Editing a draft invalidates its saved choice. Preserve the segment coverage workflow.

Only the existing explicit submit action reserves a command. The Service still checks the underlying source, exact strategy, target scope and replay rules. Registration alone grants no execution authority. Existing catalogs without pins remain readable. No control grant, activation, journal migration or approval step changes. See the [window comparison](../../../plans/2.5.0/evidence/engine/registered-window.md).
