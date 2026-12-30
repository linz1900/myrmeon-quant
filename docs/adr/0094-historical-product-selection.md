# ADR 0094 · Select the historical product before posting

28 December 2026 · Accepted for the existing 2.1 contract

## Context and decision

The previous constructor checked settlement units directly in [Core](../../native/myrmeon-core/src/core.rs). Restore separately matched names to historical ticket maps. Inferring native behavior from a matching symbol or broadening an alias would change which historical evidence can be applied.

[LegacyProfile](../../native/myrmeon-core/src/legacy_profile.rs) resolves the explicit product, historical venue and asset constraints and exact native map once at construction. Preserve the public validation function and original fee and risk error order. Use the resolution for inventory selection, native claim and Spot evidence eligibility and ticket restoration. Keep mode checks at use time. Only exact historical names select their respective map. An opaque venue can keep its historical unit interpretation without acquiring a native binding. Profile selection issues no authorization.

Before posting a fill, require the detached order and staged order to agree with the selected product. Match the closed product enum explicitly. Spot and funded claims reuse their existing inventory path with separate claim controls. Perpetuals retain their own margin posting. Adding a new product to this enum now requires a posting decision. The [separate local covered model](0093-local-covered-delivery.md) cannot enter via an unrecognized historical type.

## Compatibility

Recompute the selection from the original configuration on restore. Serializing a second field would create conflicting sources of truth and require a new writer format. Keep the original event, checkpoint, strategy, grant and identifier encodings. This change leaves historical adapter parsing, native transport and product-specific matching rules in place. It does not establish a general provider registry or enable a new venue.

[Before and after evidence](../../../plans/2.5.0/evidence/engine/delivery.md#historical-checks) includes [binding controls](../../native/myrmeon-core/tests/profile_compat.rs), two pinned economic paths and the historical no-marker redemption case. Revisit when a provider needs another ticket format, a product outside the 2.1 enum, or a migrated checkpoint.
