"""The scenarios. Each runs on a fresh emulator and drives it with
python-fido2's WebAuthn client; every ceremony that succeeds is verified by
Fido2Server (register_complete checks the packed self-attestation too).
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

from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric import ec

from fido2 import cbor
from fido2.attestation import PackedAttestation
from fido2.client import (
    AssertionSelection,
    ClientError,
    DefaultClientDataCollector,
    Fido2Client,
    UserInteraction,
)
from fido2.cose import ES256
from fido2.ctap import CtapError
from fido2.ctap2 import Ctap2
from fido2.server import Fido2Server, reject_cross_origin
from fido2.webauthn import (
    Aaguid,
    AttestationObject,
    AttestedCredentialData,
    AuthenticationResponse,
    AuthenticatorAssertionResponse,
    AuthenticatorAttestationResponse,
    PublicKeyCredentialRpEntity,
    PublicKeyCredentialType,
    PublicKeyCredentialUserEntity,
    RegistrationResponse,
)

from emulator import OUTPUT, ROOT, SHOTS, TIMEOUT, Emulator, build

PIN = "1234"
AAGUID = uuid.UUID("4fba3e7d-23ee-477f-b63e-3ebdd4bf1128")

SCENARIOS = []


def scenario(name, pin=None):
    def register(function):
        SCENARIOS.append((name, (function, pin)))
        return function

    return register


class Keepalives(UserInteraction):
    def __init__(self):
        self.count = 0

    def prompt_up(self):
        self.count += 1


def verify_attestation(attestation_object, client_data_hash):
    assert attestation_object.fmt == "packed", attestation_object.fmt
    PackedAttestation().verify(
        attestation_object.att_stmt, attestation_object.auth_data, client_data_hash
    )


class BuiltinUvClient:
    """What a platform does for a CTAP 2.0 key with built-in UV: send the uv
    option, with no PIN protocol. Built on python-fido2's CTAP2 layer because
    its Fido2Client cannot (see the fido2client-builtin-uv scenario). Same
    shape as the parts of Fido2Client that Site uses.
    """

    def __init__(self, device, collector, interaction):
        self.ctap2 = Ctap2(device)
        self.collector = collector
        self.interaction = interaction

    def _on_keepalive(self, status):
        self.interaction.prompt_up()

    def _options(self, user_verification, rk=False):
        options = {}
        if rk:
            options["rk"] = True
        if user_verification == "required":
            options["uv"] = True
        return options or None

    def make_credential(self, public_key, event=None):
        client_data, rp_id = self.collector.collect_client_data(public_key)
        selection = public_key.authenticator_selection
        response = self.ctap2.make_credential(
            client_data.hash,
            {"id": rp_id, "name": public_key.rp.name},
            {
                "id": public_key.user.id,
                "name": public_key.user.name,
                "displayName": public_key.user.display_name,
            },
            [{"type": str(p.type), "alg": p.alg} for p in public_key.pub_key_cred_params],
            options=self._options(
                selection and selection.user_verification,
                bool(selection and selection.resident_key == "required"),
            ),
            event=event,
            on_keepalive=self._on_keepalive,
        )
        attestation = AttestationObject.create(
            response.fmt, response.auth_data, response.att_stmt
        )
        return RegistrationResponse(
            raw_id=response.auth_data.credential_data.credential_id,
            response=AuthenticatorAttestationResponse(
                client_data=client_data, attestation_object=attestation
            ),
            type=PublicKeyCredentialType.PUBLIC_KEY,
        )

    def get_assertion(self, public_key, event=None):
        client_data, rp_id = self.collector.collect_client_data(public_key)
        allow = public_key.allow_credentials
        # Follows numberOfCredentials with getNextAssertion.
        assertions = self.ctap2.get_assertions(
            rp_id,
            client_data.hash,
            [{"type": str(c.type), "id": c.id} for c in allow] if allow else None,
            options=self._options(public_key.user_verification),
            event=event,
            on_keepalive=self._on_keepalive,
        )
        return AssertionSelection(client_data, assertions)


class Site:
    """A relying party and the WebAuthn client visiting it through `device`."""

    def __init__(self, rp_id, device=None, client=Fido2Client):
        self.client_type = client
        self.rp_id = rp_id
        self.server = Fido2Server(
            PublicKeyCredentialRpEntity(id=rp_id, name=rp_id),
            attestation="direct",
            verify_attestation=verify_attestation,
            verify_top_origin=reject_cross_origin,
        )
        self.interaction = Keepalives()
        self.client = None
        if device:
            self.use(device)

    def use(self, device):
        self.client = self.client_type(
            device, DefaultClientDataCollector(f"https://{self.rp_id}"), self.interaction
        )
        return self

    # "discouraged" unless a scenario says otherwise: python-fido2 refuses
    # "preferred" itself when the authenticator has no PIN set.
    def registration(self, name, uv="discouraged", resident="discouraged", exclude=None,
                     user_id=None, display=None):
        options, state = self.server.register_begin(
            PublicKeyCredentialUserEntity(
                id=user_id or name.encode(), name=name, display_name=display or name.title()
            ),
            credentials=exclude,
            user_verification=uv,
            resident_key_requirement=resident,
        )

        def run(event=None):
            response = self.client.make_credential(options.public_key, event)
            return self.server.register_complete(state, response)

        return run

    def authentication(self, known, allow=True, uv="discouraged"):
        """`known` is what the site has on record; `allow` names it to the key."""
        options, state = self.server.authenticate_begin(
            known if allow else None, user_verification=uv
        )

        def run(event=None):
            selection = self.client.get_assertion(options.public_key, event)
            response = selection.get_response(0)
            self.server.authenticate_complete(state, known, response)
            return response

        return run


class Ceremony:
    """A client call that blocks on the user, running on the side."""

    def __init__(self, call):
        self.result = self.error = None

        def run():
            try:
                self.result = call()
            except BaseException as error:
                self.error = error

        self.thread = threading.Thread(target=run, daemon=True)
        self.thread.start()

    def join(self, timeout=TIMEOUT):
        self.thread.join(timeout)
        assert not self.thread.is_alive(), "the client call did not return"
        if self.error:
            raise self.error
        return self.result


def prompted(emu, call, label):
    """Starts `call`, waits for its prompt and photographs it."""
    ceremony = Ceremony(call)
    end = time.monotonic() + TIMEOUT
    while (pending := emu.state()["pending"]) is None:
        if not ceremony.thread.is_alive():
            ceremony.join()
            raise AssertionError(f"{label}: the request finished without a prompt")
        assert time.monotonic() < end, f"{label}: no prompt"
        time.sleep(0.02)
    emu.shot_changed(label)
    return ceremony, pending


def approved(emu, call, label, kind, **answer):
    ceremony, pending = prompted(emu, call, label)
    assert pending["kind"] == kind, f"{label}: {pending}"
    emu.answer("approve", **answer)
    result = ceremony.join()
    emu.shot_home(f"{label}-done")
    return result


def ctap_error(call, client_code, ctap_code):
    try:
        call()
    except CtapError as error:  # from BuiltinUvClient, which has no ClientError
        assert error.code == ctap_code, f"CTAP error {error!r}"
        return error
    except ClientError as error:
        assert error.code == client_code, f"client error {error!r}"
        assert isinstance(error.cause, CtapError), f"no CTAP cause: {error!r}"
        assert error.cause.code == ctap_code, f"CTAP error {error.cause!r}"
        return error
    raise AssertionError(f"expected CTAP error {ctap_code!r}, the call succeeded")


def stored(auth_data):
    """What the relying party keeps of a registration."""
    return auth_data.credential_data


def user_handle(response):
    return response.response.user_handle


# USB


@scenario("usb-register-authenticate")
def usb_register_authenticate(emu):
    device = emu.hid_device()
    assert device.ping(bytes(range(256)) * 3) == bytes(range(256)) * 3
    info = Ctap2(device).info
    assert info.versions == ["FIDO_2_0"], info.versions
    assert info.options == {"rk": True, "up": True, "uv": False, "plat": False}, info.options
    assert info.aaguid == Aaguid(AAGUID.bytes)
    assert emu.state()["usb_mounted"] is True

    site = Site("usb.example", device)
    auth_data = approved(emu, site.registration("alice"), "register", "Register")
    assert auth_data.is_user_present() and not auth_data.is_user_verified()
    credential = stored(auth_data)
    assert len(credential.credential_id) == 16
    assert emu.state()["device_credentials"] == 1

    assertion = approved(emu, site.authentication([credential]), "sign-in", "SignIn")
    assert assertion.raw_id == credential.credential_id
    assert assertion.response.authenticator_data.counter == 0
    assert site.interaction.count > 0, "no UPNEEDED keepalive reached the client"
    device.close()


@scenario("usb-discoverable-usernameless")
def usb_discoverable(emu):
    site = Site("discoverable.example", emu.hid_device())
    credential = stored(
        approved(emu, site.registration("alice", resident="required"), "register", "Register")
    )
    assertion = approved(
        emu, site.authentication([credential], allow=False), "sign-in", "SignIn"
    )
    assert user_handle(assertion) == b"alice"
    assert assertion.raw_id == credential.credential_id


@scenario("usb-two-accounts-picker")
def usb_two_accounts(emu):
    site = Site("two.example", emu.hid_device())
    known = [
        stored(approved(
            emu, site.registration(name, resident="required"), f"register-{name}", "Register"
        ))
        for name in ("alice", "bob")
    ]

    def sign_in(label, **answer):
        call = site.authentication(known, allow=False)
        ceremony, pending = prompted(emu, call, label)
        assert pending["kind"] == "SignInPick", pending
        names = [a["user_name"] for a in pending["accounts"]]
        emu.answer("approve", **answer)
        response = ceremony.join()
        emu.shot_home(f"{label}-done")
        return names, user_handle(response)

    assert sign_in("newest-default") == (["bob", "alice"], b"bob")
    assert sign_in("pick-second", account=1) == (["bob", "alice"], b"alice")
    assert sign_in("last-used-default") == (["alice", "bob"], b"alice")


@scenario("usb-exclude-list")
def usb_exclude_list(emu):
    site = Site("exclude.example", emu.hid_device())
    credential = stored(approved(emu, site.registration("alice"), "register", "Register"))
    ceremony, pending = prompted(
        emu, site.registration("alice", exclude=[credential]), "excluded"
    )
    assert pending["kind"] == "ExcludedMatch", pending
    emu.answer()
    ctap_error(ceremony.join, ClientError.ERR.DEVICE_INELIGIBLE, CtapError.ERR.CREDENTIAL_EXCLUDED)
    assert emu.state()["device_credentials"] == 1

    # A list naming only someone else's credential does not stand in the way.
    other = AttestedCredentialData.create(
        credential.aaguid, os.urandom(16), credential.public_key
    )
    approved(emu, site.registration("bob", exclude=[other]), "not-excluded", "Register")
    assert emu.state()["device_credentials"] == 2


@scenario("usb-replace-existing")
def usb_replace(emu):
    site = Site("replace.example", emu.hid_device())
    old = stored(approved(
        emu, site.registration("alice", resident="required"), "register", "Register"
    ))
    new = stored(approved(
        emu, site.registration("alice", resident="required"), "replace",
        "RegisterReplacesExisting",
    ))
    assert new.credential_id != old.credential_id
    assert emu.state()["device_credentials"] == 1
    ctap_error(
        site.authentication([old]), ClientError.ERR.DEVICE_INELIGIBLE,
        CtapError.ERR.NO_CREDENTIALS,
    )


@scenario("usb-unknown-credential")
def usb_unknown(emu):
    site = Site("nobody.example", emu.hid_device())
    for allow in (False, True):
        unknown = AttestedCredentialData.create(
            Aaguid(AAGUID.bytes), os.urandom(16), ES256.from_cryptography_key(
                ec.generate_private_key(ec.SECP256R1()).public_key()
            ),
        )
        ctap_error(
            site.authentication([unknown], allow=allow),
            ClientError.ERR.DEVICE_INELIGIBLE, CtapError.ERR.NO_CREDENTIALS,
        )
        assert emu.state()["pending"] is None


@scenario("usb-deny")
def usb_deny(emu):
    site = Site("deny.example", emu.hid_device())
    ceremony, _ = prompted(emu, site.registration("alice"), "register")
    emu.answer("deny")
    ctap_error(ceremony.join, ClientError.ERR.BAD_REQUEST, CtapError.ERR.OPERATION_DENIED)
    emu.shot_home("register-denied")
    assert emu.state()["device_credentials"] == 0

    credential = stored(approved(emu, site.registration("alice"), "register-2", "Register"))
    ceremony, _ = prompted(emu, site.authentication([credential]), "sign-in")
    emu.answer("deny")
    ctap_error(ceremony.join, ClientError.ERR.BAD_REQUEST, CtapError.ERR.OPERATION_DENIED)
    emu.shot_home("sign-in-denied")


@scenario("usb-timeout")
def usb_timeout(emu):
    site = Site("timeout.example", emu.hid_device())
    start = time.monotonic()
    ceremony, _ = prompted(emu, site.registration("alice"), "register")
    ctap_error(
        lambda: ceremony.join(45), ClientError.ERR.TIMEOUT, CtapError.ERR.USER_ACTION_TIMEOUT
    )
    elapsed = time.monotonic() - start
    assert 29 <= elapsed <= 35, f"timed out after {elapsed:.1f} s"
    emu.shot_home("expired")
    state = emu.state()
    assert state["pending"] is None and state["device_credentials"] == 0


@scenario("usb-cancel")
def usb_cancel(emu):
    site = Site("cancel.example", emu.hid_device())
    event = threading.Event()
    register = site.registration("alice")
    ceremony, _ = prompted(emu, lambda: register(event), "register")
    event.set()
    ctap_error(ceremony.join, ClientError.ERR.TIMEOUT, CtapError.ERR.KEEPALIVE_CANCEL)
    emu.shot_home("cancelled")
    state = emu.state()
    assert state["pending"] is None and state["device_credentials"] == 0
    # The channel is usable again.
    approved(emu, site.registration("alice"), "register-again", "Register")


@scenario("usb-uv-pin", pin=PIN)
def usb_uv(emu):
    device = emu.hid_device()
    assert Ctap2(device).info.options["uv"] is True
    site = Site("uv.example", device, BuiltinUvClient)

    ceremony, pending = prompted(
        emu, site.registration("alice", uv="required", resident="required"), "register-pin"
    )
    assert pending["needs_pin"] is True, pending
    status, _ = emu.decide()
    assert status == 409, "approved without the PIN"
    status, _ = emu.decide(pin="0000")
    assert status == 409, "approved with a wrong PIN"
    assert emu.state()["pending"] is not None
    emu.answer(pin=PIN)
    auth_data = ceremony.join()
    emu.shot_home("register-done")
    assert auth_data.is_user_verified(), "UV flag not set on registration"
    credential = stored(auth_data)

    # Inside the unlock window no PIN is asked for, and UV still holds.
    ceremony, pending = prompted(
        emu, site.authentication([credential], allow=False, uv="required"), "sign-in-unlocked"
    )
    assert pending["needs_pin"] is False, pending
    emu.answer()
    response = ceremony.join()
    assert response.response.authenticator_data.is_user_verified()

    # Not asked for, not claimed.
    response = approved(
        emu, site.authentication([credential], uv="discouraged"), "sign-in-no-uv", "SignIn"
    )
    assert not response.response.authenticator_data.is_user_verified()


@scenario("fido2client-builtin-uv", pin=PIN)
def fido2client_builtin_uv(emu):
    """A limitation of the client library, pinned here so it stays visible:
    with a PIN set (uv=true) and no pinUvAuthProtocols, python-fido2 2.3.0's
    Fido2Client builds a ClientPin it has no protocol for. Every registration
    and every sign-in that requires UV fails before reaching the key. Sign-in
    without UV works."""
    device = emu.hid_device()
    site = Site("library.example", device)
    for uv in ("discouraged", "required"):
        try:
            site.registration("alice", uv=uv)()
        except ValueError as error:
            assert "PIN/UV protocols" in str(error), error
        else:
            raise AssertionError("Fido2Client now handles built-in UV: use it for usb-uv-pin")
    assert emu.state()["pending"] is None

    key = Site("library.example", device, BuiltinUvClient)
    ceremony, _ = prompted(emu, key.registration("alice"), "register")
    emu.answer()
    credential = stored(ceremony.join())
    emu.shot_home("register-done")
    site.use(device)
    approved(emu, site.authentication([credential]), "sign-in-no-uv", "SignIn")


@scenario("usb-uv-without-pin")
def usb_uv_without_pin(emu):
    device = emu.hid_device()
    site = Site("nopin.example", device)
    try:
        site.registration("alice", uv="required")()
        raise AssertionError("registered with uv required and no PIN")
    except ClientError as error:
        assert error.code == ClientError.ERR.CONFIGURATION_UNSUPPORTED, error
    try:
        Ctap2(device).make_credential(
            b"\0" * 32, {"id": "nopin.example"}, {"id": b"a", "name": "a"},
            [{"type": "public-key", "alg": -7}], options={"uv": True},
        )
        raise AssertionError("the authenticator accepted uv with no PIN")
    except CtapError as error:
        assert error.code == CtapError.ERR.UNSUPPORTED_OPTION, error
    assert emu.state()["pending"] is None


@scenario("usb-storage-full")
def usb_storage_full(emu):
    site = Site("full.example", emu.hid_device())
    for index in range(50):
        call = site.registration(f"user{index:02}", resident="required")
        ceremony = Ceremony(call)
        emu.wait_state(lambda s: s["pending"], f"prompt {index}")
        emu.answer()
        ceremony.join()
    assert emu.state()["device_credentials"] == 50
    emu.wait_state(lambda s: s["pending"] is None, "no prompt")

    ceremony, pending = prompted(emu, site.registration("one-too-many"), "full")
    assert pending["kind"] == "StorageFull", pending
    emu.answer()
    ctap_error(
        ceremony.join, ClientError.ERR.CONFIGURATION_UNSUPPORTED, CtapError.ERR.KEY_STORE_FULL
    )
    # Replacing an account needs no new slot.
    approved(
        emu, site.registration("user07", resident="required"), "replace-when-full",
        "RegisterReplacesExisting",
    )
    assert emu.state()["device_credentials"] == 50


@scenario("usb-zero-length-pinauth-probe")
def usb_probe(emu):
    """python-fido2's Fido2Client.selection() on a FIDO_2_0 key is a
    makeCredential with an empty pinUvAuthParam. CTAP says: collect a touch,
    answer PIN_NOT_SET or PIN_INVALID, create nothing."""
    site = Site("probe.example", emu.hid_device())
    ceremony, pending = prompted(emu, site.client.selection, "probe")
    print(f"    probe prompt: kind={pending['kind']} rp_id={pending['rp_id']!r}")
    emu.answer()
    ceremony.join()
    state = emu.state()
    assert state["device_credentials"] == 0, (
        f"the touch probe stored {state['device_credentials']} credential(s) for "
        f"{pending['rp_id']!r} after a '{pending['kind']}' prompt"
    )


# NFC


def tap(emu, site, make_call):
    """One tap: field on, a fresh client (SELECT and getInfo), the call, off."""
    device = emu.nfc_device()
    try:
        return make_call(site.use(device))()
    finally:
        device.close()


def start_nfc_mode(emu, pin=PIN):
    """NFC mode as the device's PIN screen starts it (a test build only)."""
    emu.post("/api/nfc/mode", json.dumps({"pin": pin}).encode())
    emu.wait_state(lambda s: s["nfc_mode"], "NFC mode")


def one_tap(emu, site, make_call, label, operation, account=None):
    """A tap outside NFC mode is refused and nothing is asked; then the same
    call in NFC mode is carried out by that one tap, with the PIN counted as
    verified, and the device says what it did."""
    ctap_error(
        lambda: tap(emu, site, make_call),
        ClientError.ERR.BAD_REQUEST, CtapError.ERR.OPERATION_DENIED,
    )
    state = emu.state()
    assert state["pending"] is None, state
    assert state["nfc_last"]["kind"] == "needs_nfc_mode", state
    emu.shot_changed(f"{label}-refused")
    start_nfc_mode(emu)
    time.sleep(0.2)
    emu.shot(f"{label}-mode")
    result = tap(emu, site, make_call)
    state = emu.state()
    assert state["nfc_mode"] is False, "one operation per NFC mode"
    last = state["nfc_last"]
    assert last["kind"] == "done" and last["outcome"] == "Succeeded", last
    assert last["operation"] == operation and last["rp_id"] == site.rp_id, last
    if account is not None:
        assert last["account"] == account, last
    time.sleep(0.9)
    emu.shot(f"{label}-result")
    emu.post("/api/input", b'"Back"')
    return result


def verified(result):
    # A registration is its authenticator data, a sign-in a response around it.
    auth_data = getattr(result, "response", None)
    auth_data = auth_data.authenticator_data if auth_data else result
    assert auth_data.is_user_verified(), "the PIN was verified, so UV is claimed"


@scenario("nfc-mode", pin=PIN)
def nfc_mode(emu):
    site = Site("nfc.example", client=BuiltinUvClient)
    long_name = "n" * 64
    register = lambda s: s.registration(
        long_name, resident="required", display="d" * 64, user_id=b"u" * 64
    )
    auth_data = one_tap(emu, site, register, "register", "Register", long_name)
    verified(auth_data)
    credential = stored(auth_data)
    assert any(c[0] == 0x90 for c, _ in emu.apdu_log), "no command chaining was exercised"
    assert any(r[-2] == 0x61 for _, r in emu.apdu_log), "no response chaining was exercised"
    emu.shot_home("register-done")
    assert emu.state()["device_credentials"] == 1

    for allow, label in ((True, "sign-in"), (False, "usernameless")):
        sign_in = lambda s: s.authentication([credential], allow=allow)
        response = one_tap(emu, site, sign_in, label, "SignIn", long_name)
        assert response.raw_id == credential.credential_id
        verified(response)
        emu.shot_home(f"{label}-done")


@scenario("nfc-mode-several-accounts", pin=PIN)
def nfc_mode_accounts(emu):
    # python-fido2 sees numberOfCredentials and fetches the rest, as a phone
    # does before showing its account chooser.
    site = Site("accounts.example", client=BuiltinUvClient)
    known = []
    for name in ("alice", "bob", "carol"):
        register = lambda s: s.registration(name, resident="required")
        known.append(stored(one_tap(emu, site, register, name, "Register", name)))
    ids = [c.credential_id for c in reversed(known)]

    def choose(index):
        options, state = site.server.authenticate_begin(None, user_verification="discouraged")
        start_nfc_mode(emu)
        time.sleep(0.2)
        device = emu.nfc_device()
        try:
            selection = site.use(device).client.get_assertion(options.public_key)
            offered = selection.get_assertions()
            assert [a.credential["id"] for a in offered] == ids, offered
            assert [a.user["name"] for a in offered] == ["carol", "bob", "alice"]
            assert offered[0].number_of_credentials == 3
            response = selection.get_response(index)
            site.server.authenticate_complete(state, known, response)
        finally:
            device.close()
        last = emu.state()["nfc_last"]
        assert last["client_chooses"] is True and last["account"] is None, last

    choose(2)
    time.sleep(0.9)
    emu.shot("result")
    emu.post("/api/input", b'"Back"')
    # What the client picked is not known to the device: the order stays.
    choose(0)


@scenario("nfc-mode-uv-required", pin=PIN)
def nfc_mode_uv(emu):
    site = Site("nfc-uv.example", client=BuiltinUvClient)
    register = lambda s: s.registration("alice", uv="required", resident="required")
    auth_data = one_tap(emu, site, register, "register", "Register", "alice")
    verified(auth_data)
    sign_in = lambda s: s.authentication([stored(auth_data)], uv="required")
    response = one_tap(emu, site, sign_in, "sign-in", "SignIn", "alice")
    verified(response)


@scenario("nfc-mode-replaces-and-reports", pin=PIN)
def nfc_mode_replaces(emu):
    site = Site("replace.example", client=BuiltinUvClient)
    register = lambda s: s.registration("alice", resident="required")
    one_tap(emu, site, register, "first", "Register", "alice")
    emu.shot_home("first-done")
    one_tap(emu, site, register, "second", "ReplacePasskey", "alice")
    emu.shot_home("second-done")
    assert emu.state()["device_credentials"] == 1


@scenario("nfc-mode-probes-do-not-consume", pin=PIN)
def nfc_mode_probes(emu):
    emu.post("/api/nfc/field", b"on")
    select = bytes.fromhex("00a4040008a0000006472f000100")
    assert emu.post("/api/nfc/apdu", select).endswith(b"\x90\x00")
    start_nfc_mode(emu)
    get_info = bytes.fromhex("80108000010400")
    assert emu.post("/api/nfc/apdu", get_info)[0] == 0x00
    # authenticatorSelection is answered in the mode and leaves it.
    selection = bytes.fromhex("8010800001" "0b" "00")
    assert emu.post("/api/nfc/apdu", selection)[:1] == b"\x00"
    assert emu.state()["nfc_mode"] is True
    emu.post("/api/nfc/field", b"off")
    # Nor does losing the field.
    assert emu.state()["nfc_mode"] is True
    time.sleep(0.2)
    emu.shot("mode")


@scenario("nfc-mode-ends", pin=PIN)
def nfc_mode_ends(emu):
    start_nfc_mode(emu)
    emu.post("/api/nfc/mode", b'{"end":true}')
    assert emu.state()["nfc_mode"] is False
    # The device's own screen ends it too: Back, once input is accepted.
    start_nfc_mode(emu)
    time.sleep(0.9)
    emu.post("/api/input", b'"Back"')
    emu.wait_state(lambda s: not s["nfc_mode"], "Back to end NFC mode")
    emu.shot_home("ended")
    # And so does the extra button, which is Back on every screen but Home.
    start_nfc_mode(emu)
    time.sleep(0.9)
    emu.post("/api/nfc/key")
    emu.wait_state(lambda s: not s["nfc_mode"], "the extra button to end NFC mode")
    emu.shot_home("ended-by-key")


@scenario("nfc-extra-button", pin=PIN)
def nfc_extra_button(emu):
    # On Home it asks for the PIN, and Back (or the button again) leaves.
    emu.post("/api/nfc/key")
    emu.shot_changed("pin")
    assert emu.state()["nfc_mode"] is False
    time.sleep(0.9)
    emu.post("/api/nfc/key")
    emu.shot_home("cancelled")
    # Anywhere else it is Back: into the vault list and out again.
    time.sleep(0.9)
    emu.post("/api/input", b'"Activate"')
    emu.shot_changed("vault")
    emu.post("/api/nfc/key")
    emu.shot_home("back")


@scenario("nfc-mode-needs-a-pin")
def nfc_mode_needs_a_pin(emu):
    emu.post("/api/nfc/key")
    emu.shot_changed("no-pin")
    assert emu.state()["nfc_mode"] is False
    status, _ = emu.request("POST", "/api/nfc/mode", b'{"pin":"1234"}')
    assert status == 409, "NFC mode started without a PIN"
    time.sleep(0.9)
    emu.post("/api/input", b'"Back"')
    emu.shot_home("closed")
    # A tap that needs the user is refused, with nothing to approve.
    site = Site("nopin.example", client=BuiltinUvClient)
    ctap_error(
        lambda: tap(emu, site, lambda s: s.registration("alice", resident="required")),
        ClientError.ERR.BAD_REQUEST, CtapError.ERR.OPERATION_DENIED,
    )
    assert emu.state()["pending"] is None


@scenario("usb-pending-blocks-nfc")
def busy(emu):
    usb = Site("busy.example", emu.hid_device())
    ceremony, _ = prompted(emu, usb.registration("alice"), "usb-pending")
    emu.post("/api/nfc/field", b"on")
    select = bytes.fromhex("00a4040008a000000647 2f000100".replace(" ", ""))
    assert emu.post("/api/nfc/apdu", select).endswith(b"\x90\x00")
    get_info = bytes.fromhex("80108000010400")
    assert emu.post("/api/nfc/apdu", get_info) == b"\x06\x90\x00", "not told CHANNEL_BUSY"
    emu.post("/api/nfc/field", b"off")
    emu.answer()
    ceremony.join()
    assert emu.state()["device_credentials"] == 1


# Vault passkeys


def vault_passkey(rp_id, counter=0, id_len=16):
    """A passkey as the companion pushes it, and the public half."""
    key = ec.generate_private_key(ec.SECP256R1())
    passkey = {
        "credential_id": os.urandom(id_len),
        "rp_id": rp_id,
        "user_handle": b"vault-user",
        "user_name": "vault@example.com",
        "user_display_name": "Vault User",
        "rp_name": rp_id,
        "private_key": key.private_bytes(
            serialization.Encoding.DER,
            serialization.PrivateFormat.PKCS8,
            serialization.NoEncryption(),
        ),
        "discoverable": True,
        "counter": counter,
        "creation_date": 1_700_000_000,
    }
    public = AttestedCredentialData.create(
        Aaguid(AAGUID.bytes), passkey["credential_id"],
        ES256.from_cryptography_key(key.public_key()),
    )
    return passkey, public


def vault_item(passkeys):
    return {
        "id": uuid.UUID(int=1).bytes,
        "name": "Vault site",
        "username": "vault@example.com",
        "password": "hunter2",
        "passkeys": passkeys,
    }


def sync(emu, passkeys):
    emu.sync([vault_item(passkeys)])
    emu.wait_state(lambda s: s["vault_credentials"] == len(passkeys), "the vault passkeys")
    # The list behind the prompt changed: this is the new idle screen.
    time.sleep(0.3)
    emu.home = emu._png()
    emu.shot("synced")


@scenario("vault-passkey-usb")
def vault_usb(emu):
    passkey, public = vault_passkey("vault.example", id_len=32)
    sync(emu, [passkey])
    site = Site("vault.example", emu.hid_device())
    for allow, label in ((True, "sign-in"), (False, "usernameless")):
        ceremony, pending = prompted(emu, site.authentication([public], allow=allow), label)
        assert pending["kind"] == "SignIn", pending
        assert pending["accounts"][0]["source"] == "vault", pending
        emu.answer()
        response = ceremony.join()
        assert response.raw_id == passkey["credential_id"]
        if not allow:
            assert user_handle(response) == b"vault-user"
        assert response.response.authenticator_data.counter == 0


@scenario("vault-passkey-counter")
def vault_counter(emu):
    passkey, public = vault_passkey("counter.example", counter=5)
    sync(emu, [passkey])
    site = Site("counter.example", emu.hid_device())
    counters = [
        approved(emu, site.authentication([public]), f"sign-in-{n}", "SignIn")
        .response.authenticator_data.counter
        for n in (1, 2)
    ]
    assert counters == [6, 7], counters


@scenario("vault-passkey-nfc", pin=PIN)
def vault_nfc(emu):
    passkey, public = vault_passkey("vault-nfc.example")
    sync(emu, [passkey])
    site = Site("vault-nfc.example", client=BuiltinUvClient)
    response = one_tap(
        emu, site, lambda s: s.authentication([public]), "sign-in", "SignIn", "vault@example.com"
    )
    assert response.raw_id == passkey["credential_id"]


@scenario("vault-resync-removes-only-vault")
def vault_resync(emu):
    device = emu.hid_device()
    own = Site("device.example", device)
    own_credential = stored(approved(
        emu, own.registration("alice", resident="required"), "register", "Register"
    ))
    passkey, public = vault_passkey("vault.example")
    sync(emu, [passkey])
    vault = Site("vault.example", device)
    approved(emu, vault.authentication([public]), "vault-sign-in", "SignIn")

    sync(emu, [])
    for allow in (True, False):
        ctap_error(
            vault.authentication([public], allow=allow),
            ClientError.ERR.DEVICE_INELIGIBLE, CtapError.ERR.NO_CREDENTIALS,
        )
    approved(emu, own.authentication([own_credential]), "device-sign-in", "SignIn")
    assert emu.state()["device_credentials"] == 1


# Device passkeys against everything that can happen to the vault


def push(emu, items):
    passkeys = sum(len(item.get("passkeys", [])) for item in items)
    emu.sync(items)

    def arrived():
        status, data = emu.request("GET", "/api/status")
        assert status == 200, f"status: {status} {data!r}"
        return json.loads(data)["credential_count"] == len(items)

    emu._wait(arrived, "the pushed items")
    emu.wait_state(lambda s: s["vault_credentials"] == passkeys, "the vault passkeys")
    time.sleep(0.3)
    emu.home = emu._png()


def press(emu, label, *intents):
    """Sends each intent once the screen has reacted to the one before."""
    png = emu._png()
    for intent in intents:
        previous = png
        emu.post("/api/input", json.dumps(intent).encode())
        png = emu._wait(
            lambda: (p := emu._png()) != previous and p, f"a new screen: {label}, {intent}"
        )
        time.sleep(0.1)
    emu.shot(label)
    return png


def back_home(emu, depth):
    """Out of `depth` screens, then back up to Home's first row."""
    press(emu, "back-home", *["Back"] * depth, "Prev", "Prev", "Prev")


# The device ignores input for 750 ms after a request screen goes away
# (INPUT_DELAY in core/src/fido_request_view.rs). This is that plus a margin.
INPUT_GUARD_SECONDS = 0.9


def open_clear_all(emu, label):
    time.sleep(INPUT_GUARD_SECONDS)
    press(emu, f"{label}-settings", "Next", "Next", "Next", "Activate")
    return press(emu, f"{label}-clear-confirm", "Next", "Activate")


@scenario("isolation")
def isolation(emu):
    """A passkey made on the device outlives anything done to the vault; a
    vault passkey is usable only while the pushed vault has it."""
    passkey, public = vault_passkey("vault.example")
    three = [vault_item([passkey])] + [
        {"id": uuid.UUID(int=n).bytes, "name": f"Other {n}", "username": "u", "password": "p"}
        for n in (2, 3)
    ]
    own = Site("device.example")
    vault = Site("vault.example")

    def check(step, in_vault):
        device = emu.hid_device()
        own.use(device)
        vault.use(device)
        for allow, how in ((True, "allow-list"), (False, "usernameless")):
            response = approved(
                emu, own.authentication([own_credential], allow=allow),
                f"{step}-device-{how}", "SignIn",
            )
            assert response.raw_id == own_credential.credential_id, step
            if in_vault:
                response = approved(
                    emu, vault.authentication([public], allow=allow),
                    f"{step}-vault-{how}", "SignIn",
                )
                assert response.raw_id == passkey["credential_id"], step
            else:
                ctap_error(
                    vault.authentication([public], allow=allow),
                    ClientError.ERR.DEVICE_INELIGIBLE, CtapError.ERR.NO_CREDENTIALS,
                )
        state = emu.state()
        assert state["device_credentials"] == 1, f"{step}: {state}"
        assert state["vault_credentials"] == int(in_vault), f"{step}: {state}"
        device.close()
        print(f"    ok: {step} (vault passkey {'present' if in_vault else 'absent'})")

    # 1. A passkey of the device's own.
    device = emu.hid_device()
    own_credential = stored(approved(
        emu, own.use(device).registration("alice", resident="required"),
        "register", "Register",
    ))
    device.close()
    check("1-created", in_vault=False)

    # 2. and 3. Sync, then sync an emptied vault.
    push(emu, three)
    check("2-synced", in_vault=True)
    push(emu, [])
    check("3-emptied", in_vault=False)

    # 4. Clear all items. An empty vault only offers "Back".
    empty = open_clear_all(emu, "4a-empty")
    back_home(emu, 2)
    assert emu._png() == emu.home, "not back on the home screen"
    check("4a-cleared-while-empty", in_vault=False)

    # With items there is something to clear.
    push(emu, three)
    full = open_clear_all(emu, "4b-full")
    assert full != empty, "a vault with 3 items was offered nothing to clear"
    press(emu, "4b-cleared", "Next", "Activate")
    # Cleared, the confirm screen under it, Settings.
    back_home(emu, 3)
    time.sleep(0.5)
    emu.home = emu._png()
    emu.shot("4b-home-after-clear")
    emu.wait_state(lambda s: s["vault_credentials"] == 0, "no vault passkeys after Clear all")
    check("4b-cleared", in_vault=False)
    # The sync source and its saved copy are cleared too.
    emu.restart()
    check("4b-restarted", in_vault=False)
    push(emu, [])
    check("4c-emptied", in_vault=False)

    # 5. Restarts: with the vault empty, then with it full.
    emu.restart()
    check("5a-restarted-empty", in_vault=False)
    push(emu, three)
    emu.restart()
    check("5b-restarted-full", in_vault=True)
    push(emu, [])
    check("5c-emptied", in_vault=False)
    emu.restart()
    check("5d-restarted-empty", in_vault=False)


# The local test relying party (tools/fido-test-rp)


@scenario("test-rp-round-trip")
def test_rp(emu):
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

        client = Fido2Client(
            emu.hid_device(), DefaultClientDataCollector(f"http://localhost:{port}")
        )
        begun = api("/register/begin", {"username": "alice", "uv": "discouraged"})
        ceremony, _ = prompted(
            emu, lambda: client.make_credential(begun["options"]["publicKey"]), "register"
        )
        emu.answer()
        api("/register/complete", {"session": begun["session"], "credential": dict(ceremony.join())})
        emu.shot_home("register-done")

        begun = api("/auth/begin", {"username": "", "uv": "discouraged"})
        ceremony, _ = prompted(
            emu,
            lambda: client.get_assertion(begun["options"]["publicKey"]).get_response(0),
            "sign-in",
        )
        emu.answer()
        done = api(
            "/auth/complete", {"session": begun["session"], "credential": dict(ceremony.join())}
        )
        assert done["username"] == "alice", done
        assert len(json.loads(database.read_text())["users"]["alice"]["credentials"]) == 1
    finally:
        server.terminate()
        server.wait(timeout=5)


def run(names):
    known = dict(SCENARIOS)
    unknown = [n for n in names or [] if n not in known]
    if unknown:
        print(f"unknown scenario(s): {', '.join(unknown)}")
        return 2
    selected = names or [name for name, _ in SCENARIOS]
    SHOTS.mkdir(parents=True, exist_ok=True)
    for name in selected:
        for old in SHOTS.glob(f"{name}-*.png"):
            old.unlink()
    binary = build()

    passed = 0
    for name in selected:
        function, pin = known[name]
        print(f"{name} ...", flush=True)
        start = time.monotonic()
        emu = None
        try:
            emu = Emulator(binary, name, pin)
            emu.shot("home")
            function(emu)
            passed += 1
            print(f"  PASS ({time.monotonic() - start:.1f} s)")
        except Exception:
            print(f"  FAIL ({time.monotonic() - start:.1f} s)")
            print("".join("    " + line for line in traceback.format_exc().splitlines(True)))
            if emu:
                try:
                    emu.shot("failure")
                except Exception:
                    pass
        finally:
            if emu:
                emu.stop()
    print(f"scenarios passed: {passed}/{len(selected)}")
    return 0 if passed == len(selected) else 1


def hold_button(emu, seconds):
    """The select button's level; presses and long presses are /api/input."""
    emu.post("/api/button", b'"down"')
    time.sleep(seconds)
    emu.post("/api/button", b'"up"')


@scenario("settings-security", pin=PIN)
def settings_security(emu):
    """Settings, Security key: the NFC switch persists, and the reset takes a
    2 s hold and spares the vault."""
    device = emu.hid_device()
    # python-fido2's own client would want a PIN protocol once a PIN is set.
    site = Site("device.example", device, BuiltinUvClient)
    approved(emu, site.registration("alice", resident="required"), "register", "Register")
    device.close()
    passkey, _ = vault_passkey("vault.example")
    push(emu, [vault_item([passkey])])
    emu.wait_state(lambda s: s["vault_credentials"] == 1, "the vault passkey")

    def open_security(label):
        time.sleep(INPUT_GUARD_SECONDS)
        press(emu, f"{label}-settings", "Next", "Next", "Next", "Activate")
        press(emu, f"{label}-security", "Next", "Next", "Activate")

    open_security("1")
    press(emu, "2-nfc-off", "Next", "Activate")
    emu.wait_state(lambda s: not s["nfc_enabled"], "NFC switched off")
    emu.restart()
    assert not emu.state()["nfc_enabled"], "the NFC setting did not persist"

    open_security("3")
    press(emu, "4-reset-confirm", "Next", "Next", "Activate")
    time.sleep(0.3)
    hold_button(emu, 1.0)
    time.sleep(1.5)
    emu.shot("5-released-early")
    state = emu.state()
    assert state["pin_set"] and state["device_credentials"] == 1, state

    # Still on "Reset security key".
    press(emu, "6-reset-confirm", "Activate")
    time.sleep(0.3)
    hold_button(emu, 2.6)
    state = emu.wait_state(lambda s: not s["pin_set"], "the reset")
    assert state["device_credentials"] == 0, state
    assert state["vault_credentials"] == 1, state
    emu.shot("7-reset-done")
