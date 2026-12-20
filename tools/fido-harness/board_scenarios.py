"""The non-NFC scenarios against the real board.

The board cannot report its state or its screen, so a prompt is detected by the
UPNEEDED keepalive and "nothing was stored" by asking for any passkey of that
site, which finds discoverable ones only: every registration that must not be
stored asks for a resident key. Relying party ids carry a per-run suffix, as device passkeys stay in the
`fido-test` namespace between runs.
"""

import json
import os
import subprocess
import sys
import threading
import time
import traceback
import uuid
from http.client import HTTPConnection

from fido2.client import ClientError, DefaultClientDataCollector, Fido2Client
from fido2.ctap import CtapError
from fido2.ctap2 import Ctap2
from fido2.webauthn import Aaguid, AttestedCredentialData

from board import Board
from emulator import OUTPUT, ROOT, TIMEOUT
from scenarios import (
    AAGUID,
    BuiltinUvClient,
    Ceremony,
    Keepalives,
    Site,
    ctap_error,
    stored,
    user_handle,
    vault_item,
    vault_passkey,
)

RUN = os.urandom(3).hex()
SCENARIOS = []
# Not part of a plain run.
ON_REQUEST = {
    "usb-storage-full": "only when named: needs an empty store",
    "production-ignores-decision": "only when named: needs a build without fido-test-approve",
}

SKIPPED = {
    "usb-uv-pin": "a device PIN can only be set on the device",
    "fido2client-builtin-uv": "a device PIN can only be set on the device",
    "settings-security": "needs button input and a device PIN",
    "usb-pending-blocks-nfc": "NFC",
    "nfc-mode": "NFC",
    "nfc-mode-uv-required": "NFC",
    "nfc-mode-replaces-and-reports": "NFC",
    "nfc-mode-probes-do-not-consume": "NFC",
    "nfc-mode-ends": "NFC",
    "nfc-extra-button": "NFC",
    "nfc-mode-needs-a-pin": "NFC",
    "vault-passkey-nfc": "NFC",
}


def scenario(name):
    def register(function):
        SCENARIOS.append((name, function))
        return function

    return register


class Prompted(Keepalives):
    def __init__(self):
        super().__init__()
        self.up = threading.Event()

    def prompt_up(self):
        super().prompt_up()
        self.up.set()


def site(name, device, client=Fido2Client):
    made = Site(f"{name}-{RUN}.example", client=client)
    made.interaction = Prompted()
    return made.use(device)


def prompted(where, call, label):
    """Starts `call` and waits for the board to say it wants the user."""
    where.interaction.up.clear()
    ceremony = Ceremony(call)
    end = time.monotonic() + TIMEOUT
    while not where.interaction.up.wait(0.02):
        if not ceremony.thread.is_alive():
            ceremony.join()
            raise AssertionError(f"{label}: the request finished without a prompt")
        assert time.monotonic() < end, f"{label}: no prompt"
    return ceremony


def approved(board, where, call, label, **answer):
    ceremony = prompted(where, call, label)
    board.answer("approve", **answer)
    return ceremony.join()


def no_credentials(call):
    """The key holds nothing for this request and does not prompt."""
    ctap_error(call, ClientError.ERR.DEVICE_INELIGIBLE, CtapError.ERR.NO_CREDENTIALS)


def nothing_stored(where):
    """No discoverable passkey for the site. It cannot see a non-resident one,
    so the registration it vouches for has to be `resident="required"`."""
    probe = stored_nowhere()
    no_credentials(where.authentication([probe], allow=False))


def stored_nowhere():
    return vault_passkey("unused.example")[1]


@scenario("usb-register-authenticate")
def register_authenticate(board):
    device = board.hid_device()
    assert device.ping(bytes(range(256)) * 3) == bytes(range(256)) * 3
    info = Ctap2(device).info
    assert info.versions == ["FIDO_2_0"], info.versions
    assert info.options == {"rk": True, "up": True, "uv": False, "plat": False}, info.options
    assert info.aaguid == Aaguid(AAGUID.bytes)

    where = site("usb", device)
    auth_data = approved(board, where, where.registration("alice"), "register")
    assert auth_data.is_user_present() and not auth_data.is_user_verified()
    credential = stored(auth_data)
    assert len(credential.credential_id) == 16
    assertion = approved(board, where, where.authentication([credential]), "sign-in")
    assert assertion.raw_id == credential.credential_id
    assert assertion.response.authenticator_data.counter == 0


@scenario("usb-discoverable-usernameless")
def discoverable(board):
    where = site("discoverable", board.hid_device())
    credential = stored(approved(
        board, where, where.registration("alice", resident="required"), "register"
    ))
    assertion = approved(
        board, where, where.authentication([credential], allow=False), "sign-in"
    )
    assert user_handle(assertion) == b"alice"
    assert assertion.raw_id == credential.credential_id


@scenario("usb-two-accounts-picker")
def two_accounts(board):
    where = site("two", board.hid_device())
    known = [
        stored(approved(
            board, where, where.registration(name, resident="required"), f"register-{name}"
        ))
        for name in ("alice", "bob")
    ]

    def sign_in(**answer):
        call = where.authentication(known, allow=False)
        return user_handle(approved(board, where, call, "pick", **answer))

    # The order of the list is not visible from here, only what each pick gives.
    assert sign_in() == b"bob", "the newest is not the default"
    assert sign_in(account=1) == b"alice"
    assert sign_in() == b"alice", "the last used is not the default"


@scenario("usb-exclude-list")
def exclude_list(board):
    where = site("exclude", board.hid_device())
    credential = stored(approved(board, where, where.registration("alice"), "register"))
    ceremony = prompted(where, where.registration("alice", exclude=[credential]), "excluded")
    board.answer()
    ctap_error(ceremony.join, ClientError.ERR.DEVICE_INELIGIBLE, CtapError.ERR.CREDENTIAL_EXCLUDED)
    other = AttestedCredentialData.create(credential.aaguid, os.urandom(16), credential.public_key)
    approved(board, where, where.registration("bob", exclude=[other]), "not-excluded")


@scenario("usb-replace-existing")
def replace(board):
    where = site("replace", board.hid_device())
    old = stored(approved(
        board, where, where.registration("alice", resident="required"), "register"
    ))
    new = stored(approved(
        board, where, where.registration("alice", resident="required"), "replace"
    ))
    assert new.credential_id != old.credential_id
    no_credentials(where.authentication([old]))
    approved(board, where, where.authentication([new]), "sign-in")


@scenario("usb-unknown-credential")
def unknown(board):
    where = site("nobody", board.hid_device())
    for allow in (False, True):
        no_credentials(where.authentication([stored_nowhere()], allow=allow))


@scenario("usb-deny")
def deny(board):
    where = site("deny", board.hid_device())
    register = where.registration("alice", resident="required")
    ceremony = prompted(where, register, "register")
    board.answer("deny")
    ctap_error(ceremony.join, ClientError.ERR.BAD_REQUEST, CtapError.ERR.OPERATION_DENIED)
    nothing_stored(where)
    credential = stored(approved(
        board, where, where.registration("alice", resident="required"), "register-2"
    ))
    # Usernameless, as in nothing_stored(): a prompt here shows that the lookup
    # does find a passkey once one is stored.
    ceremony = prompted(where, where.authentication([credential], allow=False), "sign-in")
    board.answer("deny")
    ctap_error(ceremony.join, ClientError.ERR.BAD_REQUEST, CtapError.ERR.OPERATION_DENIED)


@scenario("usb-timeout")
def timeout(board):
    where = site("timeout", board.hid_device())
    start = time.monotonic()
    register = where.registration("alice", resident="required")
    ceremony = prompted(where, register, "register")
    ctap_error(
        lambda: ceremony.join(45), ClientError.ERR.TIMEOUT, CtapError.ERR.USER_ACTION_TIMEOUT
    )
    elapsed = time.monotonic() - start
    print(f"    timed out after {elapsed:.1f} s")
    assert 29 <= elapsed <= 35, elapsed
    applied, said = board.decide()
    assert not applied and "no such prompt" in said, said
    nothing_stored(where)


@scenario("usb-cancel")
def cancel(board):
    where = site("cancel", board.hid_device())
    event = threading.Event()
    register = where.registration("alice", resident="required")
    ceremony = prompted(where, lambda: register(event), "register")
    event.set()
    ctap_error(ceremony.join, ClientError.ERR.TIMEOUT, CtapError.ERR.KEEPALIVE_CANCEL)
    applied, said = board.decide()
    assert not applied and "no such prompt" in said, said
    nothing_stored(where)
    approved(board, where, where.registration("alice"), "register-again")


@scenario("usb-uv-without-pin")
def uv_without_pin(board):
    device = board.hid_device()
    where = site("nopin", device)
    try:
        where.registration("alice", uv="required", resident="required")()
        raise AssertionError("registered with uv required and no PIN")
    except ClientError as error:
        assert error.code == ClientError.ERR.CONFIGURATION_UNSUPPORTED, error
    try:
        Ctap2(device).make_credential(
            b"\0" * 32, {"id": where.rp_id}, {"id": b"a", "name": "a"},
            [{"type": "public-key", "alg": -7}], options={"uv": True, "rk": True},
        )
        raise AssertionError("the authenticator accepted uv with no PIN")
    except CtapError as error:
        assert error.code == CtapError.ERR.UNSUPPORTED_OPTION, error
    nothing_stored(where)


@scenario("usb-zero-length-pinauth-probe")
def probe(board):
    """What python-fido2's selection() sends to a FIDO_2_0 key (it reports no
    keepalive itself, so the request is made here)."""
    device = board.hid_device()
    where = site("probe", device)

    def touch():
        try:
            Ctap2(device).make_credential(
                b"\0" * 32, {"id": where.rp_id, "name": where.rp_id},
                {"id": b"dummy", "name": "dummy"},
                [{"type": "public-key", "alg": -7}], pin_uv_param=b"",
                # Not in selection()'s request: makes a wrongly stored
                # passkey visible to nothing_stored().
                options={"rk": True},
                on_keepalive=lambda status: where.interaction.prompt_up(),
            )
        except CtapError as error:
            return error.code
        raise AssertionError("the probe made a credential")

    ceremony = prompted(where, touch, "probe")
    board.answer()
    code = ceremony.join()
    assert code == CtapError.ERR.PIN_NOT_SET, code
    nothing_stored(where)


@scenario("approver-refusals")
def refusals(board):
    """The test approver is no way around the consent path."""
    applied, said = board.decide()
    assert not applied and "no such prompt" in said, said
    where = site("refusals", board.hid_device())
    known = [
        stored(approved(
            board, where, where.registration(name, resident="required"), f"register-{name}"
        ))
        for name in ("alice", "bob")
    ]
    ceremony = prompted(where, where.authentication(known, allow=False), "pick")
    for refused in ({"account": 7}, {"pin": "1234"}):
        applied, said = board.decide(**refused)
        print(f"    {refused}: {said}")
        assert not applied and "refused" in said, said
    assert ceremony.thread.is_alive(), "a refused decision ended the request"
    board.answer()
    ceremony.join()


@scenario("usb-storage-full")
def storage_full(board):
    """Needs an empty `fido-test` namespace."""
    where = site("full", board.hid_device())
    for index in range(50):
        approved(
            board, where, where.registration(f"user{index:02}", resident="required"),
            f"register {index}",
        )
    ceremony = prompted(where, where.registration("one-too-many"), "full")
    board.answer()
    ctap_error(
        ceremony.join, ClientError.ERR.CONFIGURATION_UNSUPPORTED, CtapError.ERR.KEY_STORE_FULL
    )
    approved(
        board, where, where.registration("user07", resident="required"), "replace-when-full"
    )


# Vault passkeys (RAM only on this build)


@scenario("vault-passkey-usb")
def vault_usb(board):
    where = site("vault", board.hid_device())
    passkey, public = vault_passkey(where.rp_id, id_len=32)
    board.sync([vault_item([passkey])])
    for allow in (True, False):
        response = approved(
            board, where, where.authentication([public], allow=allow), "sign-in"
        )
        assert response.raw_id == passkey["credential_id"]
        if not allow:
            assert user_handle(response) == b"vault-user"
        assert response.response.authenticator_data.counter == 0


@scenario("vault-passkey-counter")
def vault_counter(board):
    where = site("counter", board.hid_device())
    passkey, public = vault_passkey(where.rp_id, counter=5)
    board.sync([vault_item([passkey])])
    counters = [
        approved(board, where, where.authentication([public]), "sign-in")
        .response.authenticator_data.counter
        for _ in (1, 2)
    ]
    assert counters == [6, 7], counters


@scenario("vault-resync-removes-only-vault")
def vault_resync(board):
    device = board.hid_device()
    own = site("device", device)
    own_credential = stored(approved(
        board, own, own.registration("alice", resident="required"), "register"
    ))
    vault = site("vault-resync", device)
    passkey, public = vault_passkey(vault.rp_id)
    board.sync([vault_item([passkey])])
    approved(board, vault, vault.authentication([public]), "vault-sign-in")
    board.sync([])
    for allow in (True, False):
        no_credentials(vault.authentication([public], allow=allow))
    approved(board, own, own.authentication([own_credential]), "device-sign-in")


@scenario("isolation")
def isolation(board):
    """The emulator's isolation scenario without "Clear all items" (button
    input). Restarts also show that a pushed vault was never persisted."""
    device = board.hid_device()
    own = site("iso-device", device)
    vault = site("iso-vault", device)
    passkey, public = vault_passkey(vault.rp_id)
    three = [vault_item([passkey])] + [
        {"id": uuid.UUID(int=n).bytes, "name": f"Other {n}", "username": "u", "password": "p"}
        for n in (2, 3)
    ]
    own_credential = stored(approved(
        board, own, own.registration("alice", resident="required"), "register"
    ))

    def check(step, in_vault):
        device = board.hid_device()
        own.use(device)
        vault.use(device)
        for allow in (True, False):
            response = approved(
                board, own, own.authentication([own_credential], allow=allow), step
            )
            assert response.raw_id == own_credential.credential_id, step
            if in_vault:
                response = approved(
                    board, vault, vault.authentication([public], allow=allow), step
                )
                assert response.raw_id == passkey["credential_id"], step
            else:
                no_credentials(vault.authentication([public], allow=allow))
        print(f"    ok: {step} (vault passkey {'present' if in_vault else 'absent'})")

    check("1-created", False)
    board.sync(three)
    check("2-synced", True)
    board.sync([])
    check("3-emptied", False)
    board.sync(three)
    board.reboot()
    check("4-restarted-after-push", False)


@scenario("timings")
def timings(board):
    """Key generation and signature times, from the device's log."""
    where = site("timings", board.hid_device())

    def timed(call):
        ceremony = prompted(where, call, "timed")
        board.approve_and_read_log()
        return ceremony.join()

    before = len(board.timings)
    for name in ("a", "b", "c"):
        credential = stored(timed(where.registration(name)))
        timed(where.authentication([credential]))
    assert len(board.timings) - before == 6, board.timings[before:]


@scenario("test-rp-round-trip")
def test_rp(board):
    database = OUTPUT / "test-rp.json"
    database.unlink(missing_ok=True)
    server = subprocess.Popen(
        [sys.executable, str(ROOT / "tools" / "fido-test-rp" / "server.py"),
         "--port", "0", "--db", str(database)],
        stdout=subprocess.PIPE, text=True,
    )
    try:
        port = int(server.stdout.readline().strip().rsplit(":", 1)[1])

        def api(path, body):
            connection = HTTPConnection("127.0.0.1", port, timeout=TIMEOUT)
            connection.request(
                "POST", path, json.dumps(body), {"Content-Type": "application/json"}
            )
            response = connection.getresponse()
            data = json.loads(response.read())
            assert response.status == 200, f"{path}: {response.status} {data}"
            return data

        interaction = Prompted()
        client = Fido2Client(
            board.hid_device(), DefaultClientDataCollector(f"http://localhost:{port}"),
            interaction,
        )

        class Where:
            pass

        Where.interaction = interaction
        username = f"alice-{RUN}"
        begun = api("/register/begin", {"username": username, "uv": "discouraged"})
        credential = approved(
            board, Where, lambda: client.make_credential(begun["options"]["publicKey"]),
            "register",
        )
        api("/register/complete", {"session": begun["session"], "credential": dict(credential)})

        begun = api("/auth/begin", {"username": username, "uv": "discouraged"})
        assertion = approved(
            board, Where,
            lambda: client.get_assertion(begun["options"]["publicKey"]).get_response(0),
            "sign-in",
        )
        done = api("/auth/complete", {"session": begun["session"], "credential": dict(assertion)})
        assert done["username"] == username, done
    finally:
        server.terminate()
        server.wait(timeout=5)


@scenario("production-ignores-decision")
def production(board):
    """On a build without fido-test-approve (which uses the real store): the
    decision is ignored and the prompt stays up until the host cancels."""
    where = site("production", board.hid_device())
    event = threading.Event()
    register = where.registration("alice")
    ceremony = prompted(where, lambda: register(event), "register")
    for decision in ("approve", "deny"):
        applied, said = board.decide(decision)
        print(f"    {decision}: {said}")
        assert not applied and "ignored in this build" in said, said
    time.sleep(3)
    assert ceremony.thread.is_alive(), f"the prompt went away: {ceremony.error!r}"
    event.set()
    ctap_error(ceremony.join, ClientError.ERR.TIMEOUT, CtapError.ERR.KEEPALIVE_CANCEL)


def run(names, devctl=None):
    known = dict(SCENARIOS)
    unknown = [n for n in names or [] if n not in known and n not in SKIPPED]
    if unknown:
        print(f"unknown scenario(s): {', '.join(unknown)}")
        return 2
    skipped = {n: why for n, why in SKIPPED.items() if not names or n in names}
    if not names:
        skipped.update(ON_REQUEST)
    for name, why in skipped.items():
        print(f"SKIP {name}: {why}")
    selected = names or [name for name, _ in SCENARIOS if name not in ON_REQUEST]
    selected = [name for name in selected if name not in SKIPPED]
    if not selected:
        print(f"scenarios passed: 0/0, skipped {len(skipped)}: nothing ran")
        return 1
    OUTPUT.mkdir(parents=True, exist_ok=True)
    board = Board(devctl)
    print(
        f"board: build {board.info['build_id']}, features {board.info['features']}, "
        f"usb {board.info['usb_mode']}, run {RUN}"
    )

    passed = 0
    for name in selected:
        if name == "production-ignores-decision":
            assert "fido-test-approve" not in board.features, "needs a production build"
        else:
            board.require_test_build()
        print(f"{name} ...", flush=True)
        start = time.monotonic()
        seen = len(board.timings)
        try:
            known[name](board)
            passed += 1
            print(f"  PASS ({time.monotonic() - start:.1f} s)")
        except Exception:
            print(f"  FAIL ({time.monotonic() - start:.1f} s)")
            print("".join("    " + line for line in traceback.format_exc().splitlines(True)))
            board.decide("deny")
        finally:
            board.drain()
            for line in board.timings[seen:]:
                print(f"    timing: {line}")
            board.close_devices()
    print(f"scenarios passed: {passed}/{len(selected)}, skipped {len(skipped)}")
    print(f"device log: {board.log_path}")
    return 0 if passed == len(selected) else 1
