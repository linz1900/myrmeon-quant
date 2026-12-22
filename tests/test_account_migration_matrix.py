"""Offline breaking-upgrade checks. No legacy build, private data or service.

Run python -B tests/test_account_migration_matrix.py after fetching locked
dependencies. Each Rust filter must execute at least one test. Replays are
performed by the production decoder and kernel, including each durable cut.
"""
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]


def check(target, *filters):
    result = subprocess.run(
        ["cargo", "test", "--locked", "--offline", *target, "--", *filters],
        cwd=ROOT / "native", stdout=subprocess.PIPE, text=True,
    )
    print(result.stdout, flush=True)
    result.check_returncode()
    executed = [line for line in result.stdout.splitlines() if re.fullmatch(r"test .* \.\.\. ok", line)]
    for name in filters:
        if not any(name in line for line in executed):
            raise AssertionError(f"No passing test for {name}")


def main():
    subprocess.run([sys.executable, "-B", str(ROOT / "tests/migration_preflight.py")], check=True)
    check(["-p", "myrmeon-runtime", "--lib", "--features", "polymarket-native,capital-controlled-fixtures"],
          "account_format_", "w3_legacy_events_rejected", "round9_final_economic_checkpoint_file",
          "desk_boundary_requires_ack", "desk_grant_clock_rollback", "utc_account_return_",
          "manual_flow_counts_")
    check(["-p", "myrmeon-core", "--test", "capital_management"],
          "observed_expiry_survives_clock_reversal", "grant_expiry_needs_no_later_posting",
          "live_allocation_and_exit_recover_at_every_durable_boundary",
          "unknown_order_and_revoke_preserve_old_generation")


if __name__ == "__main__":
    main()
