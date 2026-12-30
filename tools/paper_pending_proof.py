"""Exercise a pending live readback before the first shared PAPER placement."""
import argparse
import hashlib
import json
from pathlib import Path
import shutil

from check_prepared_paper_once import marker, until
from check_strategy_paper import EXE, cli, read
from paper_pause_witness import _canonical


def arm(lane, verified):
    assert not (lane / "pending-held.json").exists()
    assert not (lane / "fixture-release-pending").exists()
    with (lane / "fixture-pending-hold").open("x", encoding="ascii") as destination:
        destination.write(str(verified["prefix"] + 1))


def pending_floor(lane, path, active, committed):
    """Bind the held verifier result to both the actual file and the supervisor slot."""
    opening = active["resume_verified"]
    held = marker(lane, "pending-held")
    assert held["owner_session"] == active["worker_session"] and held["strategy"] == active["strategy_id"]
    assert held["checkpoint_generation"] == committed["checkpoint_generation"] > opening["checkpoint_generation"]
    assert held["payload_seal"] == committed["checkpoint_digest"]
    assert held["input_cursor"] == committed["resume"]["input_cursor"]
    assert held["file_digest"] == hashlib.sha256(path.read_bytes()).hexdigest()

    def pending():
        status = read(lane / "service-status.json")
        for owner in status["worker_durability"]["installations"]:
            if (owner["strategy"] == active["strategy_id"] and owner["service_epoch"] == 3
                    and owner["owner_session"] == active["worker_session"]):
                slot = owner["pending_verification"]
                if slot and slot["checkpoint_generation"] == held["checkpoint_generation"]:
                    assert slot["input_cursor"] == held["input_cursor"] and not slot["clean_close"]
                    assert slot["attempts"] == 0
                    assert owner["verified"] == dict(generation=opening["checkpoint_generation"],
                                                    input_cursor=opening["input_cursor"],
                                                    accepted_cursor=opening["accepted_cursor"],
                                                    file_digest=opening["file_digest"])
                    return owner["verified"], slot

    head, slot = until(pending, "pending live readback with original verified handoff")
    if (lane.parent / "pending-match").is_file():
        image = path.read_bytes()
        assert hashlib.sha256(image).hexdigest() == held["file_digest"]
        with (lane / "announced-image").open("xb") as saved:
            saved.write(image)
    print("PASS Service verified", head, "pending", slot, "accepted", committed["accepted_cursor"],
          "seal", held["payload_seal"], flush=True)


def substitute(lane, active, restored_image, idle_state, case):
    """Present the exact announced file, an older handoff or a different seal at the announced generation."""
    opening = active["resume_verified"]
    assert not (lane / "fixture-release-pending").exists()
    assert hashlib.sha256(restored_image).hexdigest() == opening["file_digest"]
    if case == "idle-matching":
        image = (lane / "announced-image").read_bytes()
        assert json.loads(image) == idle_state
        assert hashlib.sha256(image).hexdigest() == read(lane / "pending-held.json")["file_digest"]
        print("PASS exact announced image", idle_state["checkpoint_generation"], idle_state["checkpoint_digest"], flush=True)
        return image
    state = json.loads(restored_image)
    assert state["checkpoint_generation"] == opening["checkpoint_generation"] < idle_state["checkpoint_generation"]
    assert state["accepted_cursor"] == opening["accepted_cursor"] < idle_state["accepted_cursor"]
    if case == "idle-resealed":
        state["checkpoint_generation"] = idle_state["checkpoint_generation"]
        del state["checkpoint_digest"]
        state["checkpoint_digest"] = cli["_desk_digest"](state)
        restored_image = _canonical(state)
    assert state["checkpoint_digest"] != idle_state["checkpoint_digest"]
    print("PASS replacement generation", state["checkpoint_generation"], "seal", state["checkpoint_digest"],
          "accepted", state["accepted_cursor"], "input", state["resume"]["input_cursor"], flush=True)
    return restored_image


def main():
    from check_shared_paper_settled import check
    from check_shared_pause_boundary import fixture

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--pg-bin", type=Path, required=True)
    parser.add_argument("--test-owner", type=Path, required=True)
    parser.add_argument("--case", choices=("announced", "resealed", "matching"), required=True)
    args = parser.parse_args()
    if not __debug__:
        parser.error("This test requires Python assertions")
    with fixture(args) as (root, db):
        owner = root / ("fixture-service" + EXE)
        shutil.copyfile(args.test_owner, owner)
        worker = args.bin_dir.resolve() / ("myrmeon-strategy-worker" + EXE)
        shutil.copyfile(worker, root / worker.name)
        policy = dict(builtin_snapshot=True, partial=True, interleaved=True, repeat_reports=True,
                      fee_confirmation=True, fee_dispute=None, first_fee=True)
        case = "idle-" + args.case
        if args.case == "matching":
            # Keep the full approved-sale oracle, including both stopped replacements.
            (root / "pending-match").touch(exist_ok=False)
            case = "approved"
        check(root, db, owner, loss=False, batch=True, overlap=True, fill_policy=policy, after_no_order=case)
        if args.case == "matching":
            assert (root / "prepared" / "fixture-release-pending").is_file()


if __name__ == "__main__":
    main()
