"""Observe a shared PAPER position while the target's simulated fill is still in delivery."""
import argparse
from hashlib import sha256
from pathlib import Path
import shutil

from check_managed_paper_pause import PEERS, PROTOCOL, artifact, deploy, observe_paused_owner
from check_prepared_paper_once import marker, peers, until
from check_shared_paper_resume import scoped
from check_shared_pause_boundary import fixture, prepare
from check_strategy_paper import EXE, read, save
from clean_paper_restore import strategy
from paper_inflight_journal import inspect_prefix
from paper_pause_witness import _chain, prepare_witness


def stop_worker(lane, control, row, *, fee_confirmation=False, pending_sibling=False):
    from paper_fee_confirmation import purchases
    costs = purchases(fee_confirmation)
    name = row["strategy_id"]
    config, = lane.rglob(row["validation_digest"] + "/worker.json")
    state = config.with_name("private-state.json")
    target = name == "example-paper"
    if pending_sibling:
        assert name == "second-paper" and fee_confirmation and (lane / "fixture-sibling-pending").is_file()
    settled = "0" if target or pending_sibling else "1"
    expected = dict(cash_free=costs.target if target else costs.sibling, base_free=settled,
                    position=settled, projected_position="1")

    def observed():
        try:
            account = read(state)["account"]
        except (FileNotFoundError, PermissionError):
            return None
        return all(account[k] == v for k, v in expected.items())

    until(observed, "Worker sees own position and available cash for " + name)
    command = "stop-" + name
    ack = control("stop", None, "--strategy", name, "--command-id", command, "--reason", "inflight-check")
    assert ack["status"] == "STOPPED" and ack["durable_ack"] and ack["strategy_stopped"], ack
    bound = scoped(control, name)

    def finished():
        current = strategy(bound)
        if current["worker_pid"] is None and current.get("clean_completion"):
            return current
        if current["worker_pid"] is None and current.get("final_stop_states"):
            raise AssertionError(current["final_stop_states"])

    completed = until(finished, "scoped STOP and Worker exit for " + name)
    assert completed["stage"] == "STOPPED" and completed["scoped_stop_command_id"] == command
    assert not completed.get("pause") and not completed.get("resume_attempt")
    proof = config.with_name("final-stop-proof.json")
    evidence = read(proof)
    assert evidence["strategy"] == name and evidence["clean_close"]
    assert evidence["owner_session"] == row["worker_session"]
    assert sha256(state.read_bytes()).hexdigest() == evidence["checkpoint_file_digest"]
    assert observed(), read(state)["account"]
    print("PASS sealed Worker view", name, expected, flush=True)
    return {p: p.read_bytes() for p in (proof, state)}


def paired_status(lane, control, identities, *, delivered, restarted=False):
    status = control()
    assert status["fills"] == (2 if delivered else 1), status["fills"]
    assert set(status["stopped_strategies"]) == set(identities)
    if restarted:
        assert status["gateway_stopped"] and status["stopped"] and status["economic_restore_complete"]
        assert status["gateway_sent"] == 0 and status["send_control"] == "AWAITING_SEND_GRANT"
    else:
        assert status["gateway_sent"] == 2
    assert status["open_orders"] == int(not delivered), status["open_orders"]
    book = status["responsibilities"]
    assert book["reserved"] == ([] if delivered else [dict(asset="USDT", amount="101")]), book["reserved"]
    assert book["positions"] == [dict(asset="BTC", quantity="2" if delivered else "1")], book["positions"]
    def balance(free, reserved="0"):
        return dict(free=free, reserved=reserved, due="0")

    expected = {
        "second-paper": dict(BTC=balance("1"), USDT=balance("99")),
        "example-paper": dict(BTC=balance("1" if delivered else "0"),
                              USDT=balance("199", "0" if delivered else "101")),
    }
    assert status["fixture_books"] == expected, status["fixture_books"]
    assert not list(lane.rglob("resume-*"))
    assert len(list(lane.rglob("worker.json"))) == len(identities)
    for name, original in identities.items():
        row = strategy(scoped(control, name))
        assert row["stage"] == "STOPPED" and not row["active"] and not row["worker_pid"]
        assert row["stopped"] and not row["worker_ready"] and row["clean_completion"]
        for key in ("install_id", "validation_digest", "scoped_stop_command_id", "final_stop_proof_digest"):
            assert original[key] and row[key] == original[key], key
        assert not row.get("pause") and not row.get("resume_attempt")
    return status


def check(root, db, owner, loss):
    lane, control, spec = prepare(root, True)
    target, sibling = spec["strategy_id"], "second-paper"
    print("MODE", "loss" if loss else "delivery", flush=True)
    (lane / "fixture-cut").write_text("shared-inflight", encoding="ascii")
    tape = lane / "venue-tape.jsonl"
    saved = {}
    with peers(lane, PEERS, owner) as running:
        initial = control()
        writers = {initial["writer_instance_id"]}
        generation = initial["auth_generation"]

        def start(name, second):
            with artifact(root, dict(spec, strategy_id=name)) as composed:
                return deploy(root, lane, scoped(control, name), composed, generation, sibling=second)

        other = start(sibling, False)
        until(lambda: control()["fills"] == 1, "first Worker purchase")
        saved.update(stop_worker(lane, control, other))
        assert control()["fills"] == 1
        (lane / "fixture-arm").touch()
        try:
            row = start(target, True)
            held = marker(lane, "fill-held")
            original = tape.read_bytes()
            buys = [trade for trade, _ in _chain(original)]
            assert len(buys) == 2
            assert all(held[key] == buys[1][key] for key in held), (held, buys)
            status = control()
            assert status["gateway_sent"] == 2 and status["fills"] == 1 and status["open_orders"]
            cmd = "pause-inflight"
            req = dict(schema="myrmeon-paper-pause/2", control_protocol=PROTOCOL,
                       lifecycle_command_id=cmd, expected_auth_generation=generation,
                       service_epoch=1, strategy_id=target, install_id=row["install_id"],
                       manifest_digest=row["manifest_digest"], program_digest=row["program_digest"],
                       validation_digest=row["validation_digest"])
            refused = control("pause-strategy", req, "--strategy", target, "--command-id", cmd,
                              "--expected-generation", str(generation))
            assert refused["status"] == "REJECTED" and refused["reason"] == "SHARED_PAPER_OPEN_OBLIGATION", refused
            assert strategy(scoped(control, target))["active"]
            saved.update(stop_worker(lane, control, row))
            identities = {name: strategy(scoped(control, name)) for name in (target, sibling)}
            prior = paired_status(lane, control, identities, delivered=False)
            anchor = inspect_prefix(db, original, settled_epoch=None, through_epoch=1)
            assert anchor["target"] == held["client_order_id"]
            print("PASS terminal held at scoped STOP", anchor["marks"], held,
                  "reservations", prior["responsibilities"]["reserved"], flush=True)
            if loss:
                process = running["service"]
                assert process.poll() is None and not (lane / "fixture-release").exists()
                process.terminate()
                code = process.wait(timeout=10)
                assert code != 0
                print("PASS terminated held owner", process.pid, code, flush=True)
            else:
                (lane / "fixture-release").touch()
                until(lambda: control()["fills"] == 2, "delivery after scoped STOP")
                paired_status(lane, control, identities, delivered=True)
        finally:
            if running["service"].poll() is None:
                (lane / "fixture-release").touch(exist_ok=True)
    epoch_one = inspect_prefix(db, original, settled_epoch=None if loss else 1, through_epoch=1)
    assert epoch_one["events"][:len(anchor["events"])] == anchor["events"]
    previous = epoch_one
    cutoff = 0
    for epoch in (2, 3):
        config, statement = prepare_witness(lane, previous_cutoff=cutoff, expected_buys=2)
        cutoff = statement["cutoff_ns"]
        path = lane / f"service-{epoch}.json"
        save(path, config)
        (lane / "fixture-arm").unlink(missing_ok=True)
        (lane / "fixture-cut").write_text(f"shared-restored-{epoch}", encoding="ascii")
        with peers(lane, PEERS, owner, service_config=path):
            status = paired_status(lane, control, identities, delivered=True, restarted=True)
            assert status["restore_epoch"] == epoch and status["writer_instance_id"] not in writers
            writers.add(status["writer_instance_id"])
            observe_paused_owner(lane, statement, status)
            report = read(lane / "service-status.recovery.json")
            assert report["terminal_witnesses"] == 2
            assert report["paper_terminal_coverage"] is (not (loss and epoch == 2)), report["paper_terminal_coverage"]
            until(lambda: control()["last_cut_sequence"] > status["last_cut_sequence"], "fresh stopped input")
            after = paired_status(lane, control, identities, delivered=True, restarted=True)
            print("PASS restored books", epoch, after["fixture_books"],
                  "terminal coverage", report["paper_terminal_coverage"], flush=True)
        current = inspect_prefix(db, original, settled_epoch=2 if loss else 1, through_epoch=epoch)
        assert current["events"][:len(previous["events"])] == previous["events"]
        assert current["marks"][:-1] == previous["marks"]
        assert all(path.read_bytes() == contents for path, contents in saved.items())
        assert original == tape.read_bytes()
        print("PASS stopped owner", epoch, current["marks"], "no new send or candidate observed", flush=True)
        previous = current


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--pg-bin", type=Path, required=True)
    parser.add_argument("--test-owner", type=Path, required=True)
    parser.add_argument("--loss", action="store_true", help="Terminate the owner before delivering the held fill")
    args = parser.parse_args()
    if not __debug__:
        parser.error("This test requires Python assertions")
    with fixture(args) as (root, db):
        owner = root / ("fixture-service" + EXE)
        shutil.copyfile(args.test_owner, owner)
        worker = args.bin_dir.resolve() / ("myrmeon-strategy-worker" + EXE)
        shutil.copyfile(worker, root / worker.name)
        check(root, db, owner, args.loss)
