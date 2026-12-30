# ADR-0066 · Independent Grant principal and time limits

**Adopted in private development · 27 December 2026 · Controlled Spot only**

## Decision

A private operator can explicitly disable the aggregate principal ceiling, the Grant deadline or both for a new allocated-capital desk. The two controls start enabled. Each field contains its ordinary finite value or exactly `{"mode":"OFF"}`. Missing, invalid or unverified terms do not establish permission. An absent display value is never a reason to assume OFF. Zero, very large numeric placeholders and implicit defaults would change the meaning of historical approvals.

Only Core also models the same decision on an equivalent synthetic PAPER desk. The connected implementation is limited to the private LIVE_CONTROLLED loopback Spot owner. Generic PAPER has no matching desk authority. Personal LIVE, other products, delegated callers and multi-lane switched batches remain excluded. Mode changes are outside ordinary renewal, extension and transfer. A finite Grant deadline may be extended with unchanged authority under [ADR-0039](0039-grant-confirmation-replay.md). A disabled deadline cannot be extended.

## Accounting and review

Every Task retains a positive finite principal limit. With the aggregate ceiling disabled, usable account headroom is the account cap less committed principal, bounded again by eligible free cash, Task headroom and applicable risk controls. A shared balance cannot be counted once per Task. Reviews bind allocated principal when the aggregate limit is off. A disabled Grant deadline does not change a contract deadline, STOP, revocation, the desktop confirmation window or return and disposal requirements.

The native owner catalogue stores the exact authorization independently of posting. It cannot activate the Grant during recovery. A previously stored, unposted open-term authorization has no independent catalogue expiry. Explicit resubmission still requires the matching current owner and admission checks. General deployment would require a separate decision about ageing these approvals. [ADR-0067](0067-controlled-grant-renewal.md) adds a separate controlled watcher for finite deadlines.

## Storage and compatibility

Finite authorizations retain their existing canonical encoding and digests. A switched authorization uses `myrmeon-capital-authorization/2`. Its `myrmeon-capital-state/6` snapshot retains the original command to verify the terms against the receipt and subsequent extension or revocation evidence. Finite snapshots retain their existing format. Older readers cannot safely interpret switched authority. Do not open a switched lane with an older binary. The new encoding is local development work and does not authorize upgrading a real lane.

## Evidence and limits

See [Core cases](../../native/myrmeon-core/tests/capital_management/desk/grant_switches.rs), [bridge cases](../../desktop/bridge/tests/test_funding_bridge.py) and the [controlled scenario](../../tools/check_desk_switches.py). The [phase evidence](../../../plans/2.5.0/evidence/phase4/authority.md) distinguishes executed tests from pending checks. Revisit this decision before admitting other account types, enabling automatic renewal or migrating a reader that lacks these formats.
