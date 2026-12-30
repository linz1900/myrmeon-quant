"""Run with a locally built myrmeon-control binary. Only our loopback fixture receives IPC."""
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import json
import socket
import subprocess
import sys
import unittest

from test_account_stop import ACCOUNT_STOP, AccountStop, cli


class ControlWire(AccountStop):
    def native(self, name, *args, timeout):
        if args == ("credentials", "status"):
            return {"accounts": [self.row]}
        self.assertEqual(args[:3], ("--config", str(self.lane / "control.json"), "--action"))
        self.assertIn(args[3], ("status", "stop"))
        self.assertEqual(cli.document(self.lane / "control.json"), self.control)
        command = [self.executable, *args]
        with ThreadPoolExecutor(max_workers=1) as pool:
            run = pool.submit(subprocess.run, command, timeout=timeout, capture_output=True)
            conn, _ = self.peer.accept()
            with conn, conn.makefile("rb") as stream:
                def read():
                    length = int.from_bytes(stream.read(4), "big")
                    self.assertTrue(0 < length < 16384)
                    return json.loads(stream.read(length))

                def write(data):
                    raw = json.dumps(data).encode()
                    conn.sendall(len(raw).to_bytes(4, "big") + raw)

                hello = read()
                self.assertEqual(hello["role"], "CONTROL")
                self.assertEqual(hello["token"], self.control["token"])
                self.assertEqual(hello["boot_namespace"], "boot")
                write({"type": "WELCOME"})
                frame = read()
                self.assertEqual(frame["control_token"], self.control["control_token"])
                self.assertNotIn("strategy", frame)
                action = frame["command"]["action"]
                if args[3] == "status":
                    self.assertEqual(action["action"], "STATUS")
                    write(self.status)
                else:
                    self.assertEqual(action, dict(action="STOP", scope="binance-PAIR", reason=ACCOUNT_STOP))
                    self.assertEqual(frame["command"]["command_id"], self.command)
                    self.assertEqual(frame["command"]["mode"], "LIVE")
                    for field in ("account_id", "risk_domain", "writer_epoch", "writer_instance_id", "boot_namespace"):
                        self.assertEqual(frame[field], self.status[field])
                    write(self.ack)
                    self.dispatched.append(command)
            result = run.result()
        self.assertEqual(result.returncode, 0, result.stderr)
        return json.loads(result.stdout)

    def test_control_wire(self):
        self.peer = self.enterContext(socket.socket())
        self.peer.bind(("127.0.0.1", 0))
        self.peer.settimeout(5)
        self.peer.listen()
        endpoint = "127.0.0.1:" + str(self.peer.getsockname()[1])
        self.svc["bind"] = self.control["control_addr"] = endpoint
        self.row["registered_lane_sha256"] = self.row["approved_lane_sha256"] = cli._desk_digest(self.svc)
        (self.lane / "service.json").write_text(json.dumps(self.svc))
        (self.lane / "control.json").write_text(json.dumps(self.control))
        (self.lane / "boot").write_text("boot")
        receipt = self.stop(self.params())
        self.assertTrue(receipt["evidence"]["local_revoked"])
        self.assertFalse(receipt["evidence"]["journal_persisted"])
        self.assertEqual(len(self.dispatched), 1)
        # Pinning must reject a replaced document and added strategy before IPC.
        cmd = self.dispatched[0]
        for args in ([*cmd, "--strategy", "wrong"], cmd):
            if args is cmd:
                (self.lane / "control.json").write_text(json.dumps(dict(self.control, token="changed")))
            denied = subprocess.run(args, timeout=5, capture_output=True)
            self.assertNotEqual(denied.returncode, 0)
            self.assertIn(b"ACCOUNT_STOP_BINDING", denied.stderr)
        self.peer.settimeout(.1)
        with self.assertRaises(TimeoutError):
            self.peer.accept()


if __name__ == "__main__":
    ControlWire.executable = str(Path(sys.argv[1]).resolve(strict=True))
    result = unittest.TextTestRunner(verbosity=2).run(ControlWire("test_control_wire"))
    sys.exit(0 if result.wasSuccessful() else 1)
