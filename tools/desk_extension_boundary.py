"""Loopback Journal cut for the controlled desk's late extension and cold restart."""

import json
import select
import socket
import struct
import threading


def _frame(peer):
    def read_exact(size):
        data = bytearray()
        while len(data) < size:
            chunk = peer.recv(size - len(data))
            if not chunk:
                raise EOFError
            data.extend(chunk)
        return data

    header = read_exact(4)
    size, = struct.unpack(">I", header)
    if not 0 < size <= 16 * 1024 * 1024:  # myrmeon_platform::ipc::MAX_FRAME_BYTES
        raise ValueError("invalid Journal frame length")
    body = read_exact(size)
    return header + body, json.loads(body)


class ExtensionBoundary:
    """Pass wire bytes unchanged except at two boundaries of one synthetic command."""

    def __init__(self, *, hold_proof=False):
        self.hold_proof = hold_proof
        self.proof = None
        self.ack_held = threading.Event()
        self.expiry_held = threading.Event()
        self.extension = self.expiry = None
        self._stream = None
        self._release = threading.Event()
        self._retired = threading.Event()
        self._closed = threading.Event()
        self._lock = threading.Lock()
        self._connections = set()
        self._listener = None

    def route(self, service):
        """Install once before launch. Keep only the original loopback endpoint."""
        if self._listener is not None or self._closed.is_set():
            raise RuntimeError("Journal boundary already used")
        host, port = service["journal"]["addr"].split(":")
        if host != "127.0.0.1" or not 0 < int(port) <= 65535:
            raise ValueError("expected a loopback Journal")
        self._upstream = (host, int(port))
        self._listener = socket.socket()
        self._listener.bind(("127.0.0.1", 0))
        self._listener.listen()
        self._listener.settimeout(0.2)
        service["journal"]["addr"] = "127.0.0.1:%d" % self._listener.getsockname()[1]
        self._acceptor = threading.Thread(target=self._accept, daemon=True)
        self._acceptor.start()

    def _accept(self):
        while not self._closed.is_set():
            try:
                client, _ = self._listener.accept()
            except socket.timeout:
                continue
            except OSError:
                return
            threading.Thread(target=self._relay, args=(client,), daemon=True).start()

    def _relay(self, client):
        with client, socket.socket() as journal:
            with self._lock:
                if self._closed.is_set():
                    return
                self._connections.update((client, journal))
            try:
                journal.settimeout(2)
                journal.connect(self._upstream)
                journal.settimeout(None)
                while not self._closed.is_set():
                    readable, _, _ = select.select([client, journal], [], [])
                    for peer in readable:
                        raw, message = _frame(peer)
                        if peer is client:
                            if message.get("type") == "JOURNAL_APPEND" and self._hold_expiry(message):
                                # Never send the stranded batch, including on teardown.
                                self._retired.wait()
                                return
                            journal.sendall(raw)
                        else:
                            if message.get("type") == "JOURNAL_ACK" and self._matches(message["ack"]):
                                self.ack_held.set()
                                self._release.wait()
                                if self._retired.is_set():
                                    return
                            client.sendall(raw)
            except (OSError, EOFError, ValueError):
                # The controlled owner and Journal are killed at the boundary.
                return
            finally:
                with self._lock:
                    self._connections.difference_update((client, journal))

    def _hold_expiry(self, batch):
        stream = batch["stream_id"], batch["epoch"]
        with self._lock:
            for event in batch["events"]:
                payload = event["payload"]
                if (self.extension is None and payload.get("schema") == "myrmeon-grant-extension/3"
                        and payload["command"]["command_id"] == "late-extension"):
                    self._stream = stream
                    self.extension = event
                if (stream == self._stream and payload.get("schema") == "myrmeon-grant-extension-confirmed/1"
                        and payload.get("extension_event_id") == self.extension["event_id"]):
                    self.proof = event
                if (stream == self._stream and payload.get("schema") == "myrmeon-grant-expired/1"
                        and payload.get("unconfirmed_extension") == "late-extension"):
                    if self.expiry is None:
                        self.expiry = event
                        self.expiry_held.set()
                    return True
        return False

    def _matches(self, ack):
        with self._lock:
            target = self.proof if self.hold_proof else self.extension
            return (target is not None and self._stream == (ack["stream_id"], ack["epoch"])
                    and ack["durable_prefix"] == target["sequence"]
                    and ack["verified_digest"] == target["event_id"])

    def forward_ack(self):
        """Release every copy of the extension ACK, including retries."""
        self._release.set()

    def recover(self):
        """Discard held old-epoch frames. Fresh epochs keep using the listener."""
        self._retired.set()
        self._release.set()

    def close(self):
        self._closed.set()
        self.recover()
        if self._listener is not None:
            self._listener.close()
            self._acceptor.join()
        with self._lock:
            for peer in self._connections:
                try:
                    peer.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass
