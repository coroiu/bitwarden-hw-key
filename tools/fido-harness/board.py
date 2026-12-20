"""The real board: CTAPHID over USB, and device-link over its CDC port.

`devctl` answers the prompts and reboots the board. The CDC port is read
directly only for the vault push and the device's log lines, never while
`devctl` has it open. The firmware must be built with `fido-test-approve` (the
production check is the one exception, and it approves nothing).
"""

import os
import re
import select
import struct
import subprocess
import time
import tty
import zlib

from fido2 import cbor
from fido2.hid import CtapHidDevice

from emulator import OUTPUT, ROOT, TIMEOUT, _without_none

VID = 0x303A
SYNC_BEGIN, SYNC_CHUNK, SYNC_END = 0x01, 0x02, 0x03
FIDO_TEST_DECISION = 0x08
SYNC_ACK, SYNC_NACK, LOG = 0x81, 0x82, 0x84
MAGIC = b"\xb1\x7c"
TIMING = re.compile(r"(?:fido|nfc): \S+ key=\d+ ms sign=\d+ ms")


def _frame(kind, payload, more=False):
    body = struct.pack("<BBI", kind, int(more), len(payload)) + payload
    return MAGIC + body + struct.pack("<I", zlib.crc32(body))


class Board:
    def __init__(self, devctl=None):
        self.devctl = devctl or self._build_devctl()
        self.log_path = OUTPUT / "board.log"
        self.log_path.write_text("")
        self.timings = []
        self._devices = []
        self.port = self._find_port()
        self.info = self.ping()

    @staticmethod
    def _build_devctl():
        version = subprocess.check_output(["rustc", "-vV"], cwd=ROOT, text=True)
        host = next(line.split()[1] for line in version.splitlines() if line.startswith("host:"))
        subprocess.check_call(
            ["cargo", "build", "-q", "-p", "devctl", "--target", host], cwd=ROOT
        )
        target = os.environ.get("CARGO_TARGET_DIR") or ROOT / "target"
        return ROOT / target / host / "debug" / "devctl"

    # devctl

    def _devctl(self, *args):
        done = subprocess.run(
            [str(self.devctl), *args], capture_output=True, text=True, timeout=60
        )
        return done.returncode, (done.stdout + done.stderr).strip()

    def _find_port(self):
        status, out = self._devctl("ports")
        ports = [line.split()[0] for line in out.splitlines() if line.startswith("/dev/")]
        assert status == 0 and len(ports) == 1, f"expected one board: {out!r}"
        return ports[0]

    def ping(self):
        status, out = self._devctl("--port", self.port, "ping")
        assert status == 0, f"ping: {out}"
        return dict(
            (key, value.strip())
            for key, _, value in (line.partition(":") for line in out.splitlines())
        )

    @property
    def features(self):
        return self.info.get("features", "").split(",")

    def require_test_build(self):
        assert "fido-test-approve" in self.features, (
            f"not a fido-test-approve build (features: {self.features}); refusing"
        )
        assert self.info.get("usb_mode") == "composite", self.info

    def decide(self, decision="approve", account=None, pin=None):
        """(applied, what devctl said)."""
        args = ["--port", self.port, "fido-decision", decision]
        if account is not None:
            args += ["--account", str(account)]
        if pin is not None:
            args += ["--pin", pin]
        status, out = self._devctl(*args)
        self.drain()
        return status == 0, out

    def answer(self, decision="approve", **fields):
        applied, out = self.decide(decision, **fields)
        assert applied, f"decision {decision}: {out}"

    def approve_and_read_log(self, seconds=1.5):
        """Approves over our own CDC handle, to see the log lines that follow.
        `devctl` stops reading at the outcome, before the timing line."""
        decision = {"Approve": {}}
        fd = self._open()
        try:
            os.write(fd, _frame(FIDO_TEST_DECISION, cbor.encode(decision)))
            for _ in self._frames(fd, seconds):
                pass
        finally:
            os.close(fd)

    def reboot(self):
        """A restart of the app; every HID device has to be opened again."""
        self.close_devices()
        status, out = self._devctl("--port", self.port, "reboot", "normal")
        assert status == 0, f"reboot: {out}"
        time.sleep(4)
        end = time.monotonic() + 40
        while True:
            try:
                self.port = self._find_port()
                self.info = self.ping()
                if self.info.get("usb_mode") == "composite" and self._hid_descriptors():
                    return
            except AssertionError:
                pass
            assert time.monotonic() < end, f"the board did not come back: {self.info}"
            time.sleep(1)

    # CDC

    def _open(self):
        fd = os.open(self.port, os.O_RDWR | os.O_NOCTTY | os.O_NONBLOCK)
        tty.setraw(fd)
        return fd

    def _frames(self, fd, seconds):
        """Frames read for up to `seconds`; log lines are recorded on the way."""
        data = b""
        end = time.monotonic() + seconds
        while (left := end - time.monotonic()) > 0:
            if not select.select([fd], [], [], left)[0]:
                return
            data += os.read(fd, 4096)
            while (at := data.find(MAGIC)) >= 0 and len(data) >= at + 8:
                kind, _, length = struct.unpack_from("<BBI", data, at + 2)
                if length > 8192:
                    data = data[at + 2:]
                    continue
                if len(data) < at + 12 + length:
                    break
                body = data[at + 2:at + 8 + length]
                (crc,) = struct.unpack_from("<I", data, at + 8 + length)
                if crc != zlib.crc32(body):
                    data = data[at + 2:]
                    continue
                data = data[at + 12 + length:]
                payload = body[6:]
                if kind == LOG:
                    self._log(payload.decode(errors="replace"))
                yield kind, payload

    def _log(self, line):
        with self.log_path.open("a") as log:
            log.write(line.rstrip() + "\n")
        if found := TIMING.search(line):
            self.timings.append(found.group(0))

    def drain(self, seconds=0.3):
        fd = self._open()
        try:
            for _ in self._frames(fd, seconds):
                pass
        finally:
            os.close(fd)

    def sync(self, items):
        """Pushes `items` as the whole vault. Test builds only: they hold it in
        RAM and never write the vault partition."""
        self.info = self.ping()
        self.require_test_build()
        blob = cbor.encode({"credentials": _without_none(items)})
        chunks = [blob[i:i + 1024] for i in range(0, len(blob), 1024)]
        wire = _frame(SYNC_BEGIN, cbor.encode({"total_bytes": len(blob), "item_count": len(items)}))
        for index, chunk in enumerate(chunks):
            wire += _frame(SYNC_CHUNK, chunk, more=index + 1 < len(chunks))
        wire += _frame(SYNC_END, cbor.encode({"crc32_of_whole_blob": zlib.crc32(blob)}))
        fd = self._open()
        try:
            while wire:
                select.select([], [fd], [], TIMEOUT)
                wire = wire[os.write(fd, wire[:512]):]
            for kind, payload in self._frames(fd, TIMEOUT):
                assert kind != SYNC_NACK, f"sync refused: {cbor.decode(payload)}"
                if kind == SYNC_ACK:
                    ack = cbor.decode(payload)
                    assert ack["synced"] == len(items), ack
                    break
            else:
                raise AssertionError("no SyncAck")
        finally:
            os.close(fd)
        # The run loop hands the passkeys to the authenticator a frame later.
        time.sleep(0.5)

    # USB HID

    @staticmethod
    def _hid_descriptors():
        return [d for d in CtapHidDevice.list_devices() if d.descriptor.vid == VID]

    def hid_device(self):
        """One at a time: two open handles would read each other's reports."""
        self.close_devices()
        end = time.monotonic() + TIMEOUT
        while not (found := self._hid_descriptors()):
            assert time.monotonic() < end, "no FIDO HID device"
            time.sleep(0.5)
        assert len(found) == 1, found
        self._devices.append(found[0])
        return found[0]

    def close_devices(self):
        for device in self._devices:
            try:
                device.close()
            except OSError:
                pass
        self._devices = []
