"""The headless emulator and python-fido2's two ways into it.

Every emulator runs in its own temporary directory and on free ports, so it
never touches ./data or a running emulator.
"""

import hashlib
import http.client
import json
import os
import queue
import shutil
import socket
import subprocess
import tempfile
import threading
import time
import zlib
from pathlib import Path

from fido2 import cbor
from fido2.hid import CtapHidDevice
from fido2.hid.base import CtapHidConnection, HidDescriptor
from fido2.pcsc import CtapPcscDevice

ROOT = Path(__file__).resolve().parents[2]
OUTPUT = ROOT / "target" / "fido-harness"
SHOTS = OUTPUT / "shots"
TIMEOUT = 10.0


def build():
    """Builds the desktop binary and returns its path."""
    version = subprocess.check_output(["rustc", "-vV"], cwd=ROOT, text=True)
    host = next(line.split()[1] for line in version.splitlines() if line.startswith("host:"))
    subprocess.check_call(
        ["cargo", "build", "-q", "-p", "emulator", "--bin", "desktop", "--target", host], cwd=ROOT
    )
    target = Path(os.environ.get("CARGO_TARGET_DIR") or ROOT / "target")
    return ROOT / target / host / "debug" / "desktop"


def _without_none(value):
    """fido2's CBOR encoder has no null; an absent field reads as None."""
    if isinstance(value, dict):
        return {k: _without_none(v) for k, v in value.items() if v is not None}
    if isinstance(value, list):
        return [_without_none(v) for v in value]
    return value


def pin_record(pin):
    """data/fido.json holding a set PIN, in fido_core::pin's storage format.

    The emulator has no way to set a PIN from outside: that is the device's own
    UI. `Emulator.start` checks that the record was understood.
    """
    salt = os.urandom(16)
    record = {
        "salt": list(salt),
        "hash": list(hashlib.sha256(salt + pin.encode()).digest()),
        "retries_left": 8,
        "cooldown_stage": 0,
        "locked": False,
    }
    return {"pin": list(cbor.encode({"version": 1, "data": record}))}


def _title_bar(png):
    """The filtered scanlines of the top 16 rows. A PNG row's filtered bytes
    depend only on it and the rows above, so equal tops give equal bytes."""
    data, at = b"", 8
    while at < len(png):
        length = int.from_bytes(png[at:at + 4], "big")
        kind = png[at + 4:at + 8]
        if kind == b"IHDR":
            width = int.from_bytes(png[at + 8:at + 12], "big")
            channels = {2: 3, 6: 4}[png[at + 17]]
        elif kind == b"IDAT":
            data += png[at + 8:at + 8 + length]
        at += 12 + length
    return zlib.decompress(data)[: 16 * (1 + width * channels)]


class Emulator:
    def __init__(self, binary, name, pin=None):
        self.name = name
        self._dir = Path(tempfile.mkdtemp(prefix="bhk-fido-harness-"))
        if pin:
            (self._dir / "data").mkdir()
            (self._dir / "data" / "fido.json").write_text(json.dumps(pin_record(pin)))
        self._binary = binary
        self._pin = pin
        self._log_mode = "w"
        self._spawn()

    def _spawn(self):
        self._child = subprocess.Popen(
            [str(self._binary), "--headless", "--fido-test-approve",
             "--http-addr", "127.0.0.1:0", "--ctaphid-addr", "127.0.0.1:0"],
            cwd=self._dir, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
        )
        try:
            self._start(self._pin)
        except BaseException:
            self.stop()
            raise

    def restart(self):
        """A reboot: a new process over the same ./data. Ports change, so
        devices have to be opened again."""
        self.post("/api/shutdown")
        self._child.wait(timeout=TIMEOUT)
        self._log_mode = "a"
        self._spawn()

    def _start(self, pin):
        lines = queue.Queue()
        log = (OUTPUT / f"{self.name}.log").open(self._log_mode)

        def drain():
            with log:
                for line in self._child.stdout:
                    log.write(line)
                    lines.put(line.strip())

        threading.Thread(target=drain, daemon=True).start()
        http_addr = ctaphid_addr = None
        while not (http_addr and ctaphid_addr):
            line = lines.get(timeout=TIMEOUT)
            if line.startswith("HTTP server running on http://"):
                http_addr = line.removeprefix("HTTP server running on http://")
            if line.startswith("CTAPHID listening on "):
                ctaphid_addr = line.removeprefix("CTAPHID listening on ")
        self.http_addr = http_addr
        self.ctaphid_addr = ctaphid_addr
        self.apdu_log = []
        self.home = self._wait(lambda: self._png(), "the first frame")
        assert self.state()["pin_set"] == bool(pin), "the seeded PIN record was not understood"

    def stop(self):
        if self._child.poll() is None:
            try:
                self.post("/api/shutdown")
                self._child.wait(timeout=3)
            except Exception:
                self._child.kill()
                self._child.wait()
        shutil.rmtree(self._dir, ignore_errors=True)

    # HTTP

    def request(self, method, path, body=b""):
        host, port = self.http_addr.rsplit(":", 1)
        connection = http.client.HTTPConnection(host, int(port), timeout=TIMEOUT)
        try:
            connection.request(method, path, body=body)
            response = connection.getresponse()
            return response.status, response.read()
        finally:
            connection.close()

    def post(self, path, body=b""):
        status, data = self.request("POST", path, body)
        assert status == 200, f"POST {path}: {status} {data!r}"
        return data

    def state(self):
        status, data = self.request("GET", "/api/fido/state")
        assert status == 200, f"state: {status} {data!r}"
        return json.loads(data)

    def decide(self, decision="approve", **fields):
        """The raw answer, for callers that expect a refusal."""
        body = json.dumps({"decision": decision, **fields}).encode()
        return self.request("POST", "/api/fido/decision", body)

    def answer(self, decision="approve", **fields):
        status, data = self.decide(decision, **fields)
        assert status == 200, f"decision {decision}: {status} {data!r}"

    def sync(self, credentials):
        self.post("/api/sync", cbor.encode({"credentials": _without_none(credentials)}))

    # Screen

    def _wait(self, probe, what):
        end = time.monotonic() + TIMEOUT
        while time.monotonic() < end:
            value = probe()
            if value:
                return value
            time.sleep(0.02)
        raise AssertionError(f"timed out waiting for {what}")

    def _png(self):
        status, data = self.request("GET", "/api/screenshot")
        return data if status == 200 else None

    def wait_state(self, accept, what):
        return self._wait(lambda: (s := self.state()) and accept(s) and s, what)

    def shot(self, label, png=None):
        (SHOTS / f"{self.name}-{label}.png").write_bytes(png or self._png())

    def shot_changed(self, label, previous=None):
        """Waits for a screen other than `previous` (default: home), saves it."""
        previous = previous or self.home
        png = self._wait(lambda: (p := self._png()) != previous and p, f"screen {label}")
        self.shot(label, png)
        return png

    def shot_home(self, label):
        """Waits for Home, saves it and takes it as the new `home`: its counts
        change with the passkeys, so only the title bar is compared."""
        title = _title_bar(self.home)
        self.home = self._wait(
            lambda: (p := self._png()) and _title_bar(p) == title and p,
            f"the home screen after {label}",
        )
        self.shot(label, self.home)

    # Transports

    def hid_device(self):
        """A CtapHidDevice; connecting is plugging in USB."""
        descriptor = HidDescriptor(self.ctaphid_addr, 0x303A, 0, 64, 64, "emulator", None)
        return CtapHidDevice(descriptor, TcpHidConnection(self.ctaphid_addr))

    def nfc_device(self):
        """A CtapPcscDevice: one tap, from here until close()."""
        return CtapPcscDevice(NfcConnection(self), "emulator")


class TcpHidConnection(CtapHidConnection):
    def __init__(self, address):
        host, port = address.rsplit(":", 1)
        # Above the 30 s prompt timeout; keepalives arrive every 100 ms.
        self._socket = socket.create_connection((host, int(port)), timeout=TIMEOUT)

    def read_packet(self):
        data = b""
        while len(data) < 64:
            chunk = self._socket.recv(64 - len(data))
            if not chunk:
                raise ConnectionError("the emulator closed the CTAPHID connection")
            data += chunk
        return data

    def write_packet(self, data):
        self._socket.sendall(data)

    def close(self):
        self._socket.close()


class NfcConnection:
    """The part of pyscard's CardConnection that CtapPcscDevice uses."""

    def __init__(self, emulator):
        self._emulator = emulator

    def connect(self):
        self._emulator.post("/api/nfc/field", b"on")

    def disconnect(self):
        self._emulator.post("/api/nfc/field", b"off")

    def transmit(self, apdu, protocol=None):
        response = self._emulator.post("/api/nfc/apdu", bytes(apdu))
        self._emulator.apdu_log.append((bytes(apdu), response))
        return list(response[:-2]), response[-2], response[-1]

    def getATR(self):
        return []
