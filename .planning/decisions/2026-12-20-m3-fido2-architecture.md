# M3 FIDO2 Architecture: Composite USB and NFC Passkeys

**Date**: 2026-12-20
**Status**: Accepted (hardware-dependent points are unproven, see [Not Yet Proven](#not-yet-proven))
**Bead**: `ai-bitwarden-hw-key-qqo.1` (epic `ai-bitwarden-hw-key-qqo`)
**Amended 2026-12-20**: the composite device gains a 4th interface, a boot-keyboard HID (ITF 3, EP 0x84), see [2026-12-20-usb-hid-keyboard.md](2026-12-20-usb-hid-keyboard.md). Interfaces 0-2 are unchanged.
**Supersedes in part**: [2026-08-17-phase2-usb-transport-jtag-first.md](2026-08-17-phase2-usb-transport-jtag-first.md)

## Context

M3 makes the device a FIDO2 authenticator. These points were fixed by Andreas:

- Two transports: USB FIDO HID and NFC FIDO (PN532). No BLE FIDO.
- User verification is an encoder press plus an on-device PIN.
- Passkey private keys are stored in plaintext, like the vault.
- Passkeys already in the Bitwarden vault must also work over USB and NFC. Write-back to the vault is out of scope.
- eFuses are never burned.
- USB becomes a composite CDC + FIDO HID device, and the composite work comes first. A serial command reboots the device into download mode.
- Unattended hardware tests use a compile-time feature, off by default, that lets serial commands approve.
- The only NFC test host is an Android phone (macOS does not support NFC security keys).

The 2026-08-17 transport ADR assumed that TinyUSB needs a one-time USB_PHY_SEL eFuse burn and that TinyUSB cannot be used from Rust (`esp-idf-sys#377`). New research says software can select the USB PHY (`usb_new_phy`), so no eFuse is needed. **This is not yet proven on hardware** (spike `ai-bitwarden-hw-key-qqo.7`).

### Not Yet Proven

Each of these is an exit criterion of a spike:

- The software PHY switch works on this board without an eFuse (`ai-bitwarden-hw-key-qqo.7`).
- The PHY selection survives `esp_restart`.
- Setting `RTC_CNTL_FORCE_DOWNLOAD_BOOT` and restarting reaches ROM download over USB-Serial-JTAG once the PHY is handed back.
- The PN532 per-command time budget (roughly 1 s is assumed).
- ~~Android tolerates the two-tap NFC flow.~~ It does not (qqo.52): see D7 and "NFC mode".
- Android accepts a FIDO_2_0 authenticator with built-in UV and no clientPin.
- NFC mode on a real Android phone and on the board (qqo.52): one tap completes a registration and a sign-in, the PIN-verified UV claim is accepted by sites, and GPIO6 reads as active low with the driver's debounce. Proven so far only in the emulator, host tests and the Python harness.
- The `p256` crate builds for xtensa and signs fast enough.

## Decision

### 1. Structure

- **`fido-core`** (new crate, platform-free, host-tested) holds the CTAP2 engine, CTAPHID framing (USB), the ISO7816 APDU layer (NFC), the device PIN state machine and the credential set. The engine commands are GetInfo, MakeCredential, GetAssertion, GetNextAssertion, Selection and Reset (always denied).
- **Transports** run on their own threads. Firmware has a TinyUSB HID task (through a C shim) and a PN532 task on I2C. The emulator carries CTAPHID over TCP `127.0.0.1:8081` and APDUs over HTTP `/api/nfc/apdu`.
- **`bhk-core`** gains `FidoLink` as the 8th `Platform` capability. The run loop polls prompts, shows interrupt screens, resolves decisions and pushes the vault passkey snapshot when the vault changes.
- **Credentials** come from two sources. Device-created passkeys live in their own NVS namespace (`fido`), which sync never touches. Vault-sourced passkeys ride inside the existing vault sync.

### 2. Key design decisions

| ID | Decision |
|----|----------|
| D1 | Write our own CTAP2 engine on `ciborium`. |
| D2 | CTAP 2.0 profile with built-in UV (the on-device PIN) and no clientPin. |
| D3 | Store every created credential on the device, with no key wrapping. Credential IDs are 16 random UUIDv4 bytes. Cap of 50 device credentials, including `rk=false` ones. |
| D4 | The signature counter is always 0 for device-created credentials. Vault credentials with a non-zero counter use max(vault counter, local overlay) + 1, persisted in a local overlay. |
| D5 | Attestation is "packed" self-attestation (signed with the credential key, no `x5c`). |
| D6 | Consent is non-blocking. The engine returns `Pending(prompt)` and the UI later calls `resolve(decision)`. One request at a time; others get busy. |
| D7 | NFC consent is **NFC mode** (amended 2026-12-20, qqo.52; replaces two-tap and held tap, which were unusable on Android): the user starts it on the device with the PIN, and one tap then performs one registration or sign-in with no further confirmation. |
| D8 | Composite USB with a runtime safe mode. The PHY switches as the last init step. |
| D9 | A device-link `Reboot` command with targets Normal, SafeUsb and Download. |
| D10 | Vault-sourced passkeys travel inside the existing vault sync. |
| D11 | Test approval goes through the real consent path. |
| D12 | A new host-only tool, `devctl`, in the root workspace. |

**getInfo (D2):**

- `versions`: `["FIDO_2_0"]`
- `options`: `rk: true`, `up: true`, `uv: true` when a PIN is set (otherwise `false`), `plat: false`
- A fixed AAGUID, `maxMsgSize` 1200, `transports` `["usb","nfc"]`, algorithm ES256
- `authenticatorClientPIN` returns `CTAP1_ERR_INVALID_COMMAND`.
- A host-sent `authenticatorReset` returns `CTAP2_ERR_NOT_ALLOWED`. Reset exists only on the device (Settings, 2 s hold).

**Composite USB (D8):** USB is CDC-ACM + FIDO HID, built on the raw `espressif/tinyusb` component with a small C shim. The shim functions are declared by hand in Rust, so bindgen never sees a TinyUSB header. The device-link protocol (sync, logs, InputInject, test approval, Reboot) moves to the CDC interface. Display, NVS and BLE initialize while the console is still on USB-Serial-JTAG, so early panics stay visible. Safe mode (USB-Serial-JTAG only, FIDO over USB off) is entered when any of these holds:

- the RTC no-init crash counter reaches 3;
- a SafeUsb reboot was requested;
- the host bus-reset the device but it was not mounted within 15 s.

Safe mode also leaves NFC out. After a crash loop (not a mere SafeUsb request) it additionally leaves BLE off and does not load the stored vault, which stays in storage.

The feature stays behind `usb-otg`, off by default, until the hardware tests pass.

**Reboot (D9):** for Download the device acknowledges, tears down TinyUSB, hands the PHY back to USB-Serial-JTAG, sets the force-download bit and restarts. The command is unauthenticated. This is no regression, since any host process can already reflash over USB-Serial-JTAG; it is noted for M4.

**Vault passkeys (D10):** `push_protocol::Credential` and core `VaultItem` gain `passkeys` (serde default, so old payloads and persisted blobs still load). They are replaced on every sync and cleared by "Clear all items". They are read-only on the device. web-companion decrypts them with `CipherView::get_fido2_credentials`. Only ECDSA P-256 is exported.

**Test approval (D11):** the firmware feature `fido-test-approve` (never in default) adds a `FidoTestDecision` message that calls the same `resolve()` the UI calls, with no PIN bypass. A test banner shows on every screen. Such a build never reads or writes the stored vault (a pushed one is RAM-only); `remote-verify` turns the feature on, so the same holds there (qqo.49). The emulator exposes `POST /api/fido/decision` when started with `--fido-test-approve`.

### 3. Consent behavior

**Both transports:**

- An `excludeList` match collects user presence, then returns `CTAP2_ERR_CREDENTIAL_EXCLUDED`.
- No matching credential returns `CTAP2_ERR_NO_CREDENTIALS` with no prompt.
- Full storage shows a screen, then returns `CTAP2_ERR_KEY_STORE_FULL`.
- The UV flag is set only when UV was requested and the PIN unlock was in effect. UV requested with no PIN set returns `CTAP2_ERR_UNSUPPORTED_OPTION`.
- With no `allowList` and several discoverable matches, the device shows an account picker (default is the most recently used). One press chooses and approves.

**USB:** keepalive `STATUS_UPNEEDED` every 100 ms while pending. CANCEL returns `CTAP2_ERR_KEEPALIVE_CANCEL`. The 30 s timeout returns `CTAP2_ERR_USER_ACTION_TIMEOUT`. A long-press returns `CTAP2_ERR_OPERATION_DENIED`. Silent `up=false` probes are answered with no prompt.

**NFC mode** (amended 2026-12-20, qqo.52; this replaces the two-tap design and the held-tap option, both removed):

Why two-tap failed: after the first tap the user has to take the phone away to press the device, and Android reads that as the end of the request; GMS treats 0x27 and 0x2F as final and never polls (`NFCCTAP_MSG` arrives with P1=00), so a held tap cannot work either. The request had to be started again, and could never reach the second tap.

*PIN cache amendment 2026-12-21 (1za, see section 4): points 1, 2 and 4 changed.*

1. The extra button (GPIO6, the T-Embed CC1101's `BOARD_USER_KEY`, checked against LilyGo `utilities.h`, `pinmap_cn.md` and `factory.cpp`: `INPUT_PULLUP`, active low, independent of the encoder) on the home menu wakes the screen and asks for the PIN, or, while the PIN is cached, starts NFC mode directly. With no PIN set it says so ("NFC mode needs a PIN") and offers nothing.
2. A correct PIN starts NFC mode: a 60 s countdown screen. The PIN counts as verified, so the response claims UV. The PIN check opens the unlock window like any other.
3. One tap then performs one registration or sign-in with no confirmation, and ends the mode whatever the outcome (success, already registered, storage full). The screen afterwards shows which site and account it was ("Passkey created", "Passkey replaced", "Signed in", "Already registered", "Passkey storage full").
4. NFC mode ends on: the button again, long-press, the timeout, screen sleep, NFC switched off, or factory reset. Screen sleep ends NFC mode but not the PIN cache.
5. A tap that needs the user while not in NFC mode is refused at once (0x27, nothing is left to approve) and the screen says to press the extra button on the home menu.
6. These do not consume the mode: SELECT, getInfo, `authenticatorSelection`, the zero-length `pinUvAuthParam` touch probe, and `up=false` pre-flight requests (Android sends the pre-flight, unprompted and with UP=0, before the real getAssertion). A request that finds no credential does not either. Losing the field does not end the mode.
7. USB is unchanged: a prompt on screen, press approves, long-press denies. A USB prompt in flight makes NFC answer CHANNEL_BUSY.
8. Several accounts for one site (amended 2026-12-21, neh; this replaces "the most recently used is signed in with"): **the phone shows its own account chooser**, as CTAP 2.0 has it for a key without a picker (sections 5.2 and 5.3). Without an `allowList`, the first response carries `numberOfCredentials` and `authenticatorGetNextAssertion` returns the others, most recently used first (the spec says newest created first; recency is kept from before). All have the same `clientDataHash`, UP and UV, and `userSelected` is false. An `allowList` still decides the account and gets one response without `numberOfCredentials`.
   - It is part of the one operation the PIN approved. What is left is dropped after the last account, 30 s without a call (optional over NFC in the spec, enforced), any other CTAP command on either transport, a new `SELECT` (so any field loss), NFC mode starting or ending, a wrong PIN, PIN lock, NFC off and factory reset. USB `getNextAssertion` stays `NOT_ALLOWED`.
   - Each account is signed in its own APDU, so each has its own time budget: about 190 ms of signing plus about 320 ms of key load, against roughly 600 ms (OK) to 900 ms (dropped). The earlier objection that listing exceeds the budget was wrong in that respect.
   - Each signature advances that credential's counter. Only the first is recorded as used, because the device never learns which account the phone picked: after a different pick, the order is unchanged.
   - Accepted cost: after the PIN and a tap, the phone gets the site's account list without a choice on the device.
   - The result screen then names no account ("Choose the account on your phone").
   - A phone that never calls `getNextAssertion` gets the most recently used account, as before. NOT verified on a phone.
9. The extra button is also Back on every screen but the home menu, through the same path as the long-press, so screens that capture Back decide: a request prompt is denied, PIN entry and NFC mode are left.

Test builds (`--fido-test-approve`, `fido-test-approve`) can start and end NFC mode over HTTP (`POST /api/nfc/mode`) or device-link (`FidoTestDecision::NfcMode`), through the same `start_nfc_mode` the PIN screen calls; production builds have neither.

### 4. UI rules

- Rotate selects, press approves, long-press denies.
- Presses are ignored for 600 ms after a request screen appears.
- Request screens interrupt, wake the screen from sleep, show a 30 s timeout bar and then restore the previous screen.
- `rp.id` is shown truncated from the left. `rp.name` is never shown.
- PIN entry is a digit wheel (0-9, Delete, Confirm). Each entry starts at a random digit; after a press the wheel stays where it is (amended 2026-12-20, qqo.51). Someone who counts every detent and its direction can recover a 4-7 digit PIN from the turn to Confirm; hardening is deferred. PINs are 4-8 digits.
- A correct PIN entry anywhere, NFC mode included, unlocks for the "PIN cache" time (amended 2026-12-21, 1za): Off, 1, 5, 10, 15 or 30 min, default 5, set on the Settings screen and persisted. The window is fixed from the entry and does not slide. Inside it a press alone approves (a request is still shown and still needs the press) and the extra button starts NFC mode without the PIN.
  - Screen sleep does not end it. Deep sleep, reboot, factory reset (which also restores the default) and a wrong PIN do.
  - A shorter setting applies to an open window at once, counted from its entry; a longer one does not extend it.
  - Deleting a passkey still asks for the PIN every time. With the cache off, the delete confirmation holds that PIN for at most 60 s.
  - Trade-off: a device picked up inside the window approves with a press and no PIN, for up to 30 min even with the screen off. On battery, deep sleep (10 min idle) usually ends it sooner.
- 8 retries, persisted. Cooldowns after the 3rd, 4th and 5th wrong attempt are 30 s, 2 min and 5 min (5 min for each one after). At 0 retries the key stays locked until reset, with no auto-wipe.
- Screens: register confirm (with replaces-existing, excludeList-match and storage-full variants), sign-in confirm, account picker, Passkeys list and detail (PIN needed to delete, not to view), and a Settings "Security key" section (set or change PIN, retries left, NFC on/off, reset with a 2 s hold).
- Passkeys carry a "Device" or "Vault" badge. Vault passkeys have no Delete on the device.

## Rationale

- **Own engine (D1):** the command set is small and `ciborium` is already proven on xtensa in this tree. We own CTAP correctness; `python-fido2`, a real client, tests it through the emulator.
- **CTAP 2.0 with built-in UV (D2):** it matches the choice that the PIN is entered on the device, not on the host.
- **Stored keys (D3):** no device master key is needed, and the record format stays compatible with a later write-back. The cost is storage for non-discoverable credentials, acceptable at 50.
- **Zero counter (D4):** avoids a flash write on every assertion.
- **Self-attestation (D5):** no certificate to manage.
- **Non-blocking consent (D6):** the UI run loop and both transports can share one authenticator without a blocked thread.
- **Safe mode (D8):** crash loops and broken enumeration recover without hands. The last resort is BOOT+RST by hand.
- **Separate stores (section 1):** a companion sync or "Clear all items" cannot destroy device-created passkeys, which exist nowhere else.

## Alternatives Considered

| Alternative | Verdict |
|-------------|---------|
| `fido-authenticator` (SoloKeys/Nitrokey) | Rejected. Needs Trussed, a second platform abstraction and littlefs2 bindings; its user-presence model blocks. |
| OpenSK library | Rejected. Git-only and large, ships its own store and a blocking user-presence environment, no NFC APDU layer. |
| `ctap-types` alone | Rejected. Fixed `heapless` capacities and API churn, for only six commands. |
| `esp_tinyusb` component | Rejected. Its headers reach bindgen and trigger `esp-idf-sys#377`. |
| Burn the USB_PHY_SEL eFuse | Rejected. Irreversible, and eFuses are never burned. |
| Passkeys in the `bhk` NVS namespace | Rejected. Couples device secrets to settings wipes. |
| InputInject as the only test approval | Rejected. It did not drive typing in earlier work; `FidoTestDecision` is the primary path. |
| Blind NFC pre-arming | Not approved. NFC mode is not blind: the PIN is entered on the device first, and it covers one tap. |
| NFC two-tap, held tap | Removed (qqo.52): Android cannot complete either. |

## Consequences

### Positive

- One host-testable crate holds everything except transport byte I/O and UI, so most of M3 needs no hardware.
- USB sync and logs keep a serial interface (CDC) next to FIDO HID.
- Vault passkeys reuse the existing sync path.

### Negative

- We own CTAP2 correctness.
- Passkey private keys are plaintext on the device, including real vault passkeys if a real account is synced. Vault passkey testing therefore uses a test Bitwarden account.
- Some platforms may not pass `uv` to a CTAP 2.0 authenticator with built-in UV. User presence alone still works for sites where user verification is preferred or discouraged.
- web-companion and the host tools must handle two USB product IDs.

### Risks and fallbacks

- **Composite fails on hardware** (no enumeration without an eFuse, or recovery needs BOOT+RST each time): USB FIDO is deferred and the NFC track continues. No eFuse is burned as a fix.
- **Phone never activates PN532 target mode:** the NFC track stops, USB continues, and Andreas is told.
- **Phone sends only U2F:** add CTAP1/U2F over NFC.
- **Signing too slow over NFC:** raise the optimization level for `fido-core`.
- **NVS capacity:** 64 KB is shared by settings, BLE bonds and up to 50 credentials (about 17.5 KB plus overlays).

### Out of scope: Bitwarden write-back

Write-back would need an explicit on-device export over device-link, a cipher create/edit path in web-companion, de-duplication by credential ID and conflict rules. Device records already use compatible encodings (16-byte credential ID, PKCS#8 DER key). The device has no wall clock, so a future write-back would stamp the creation date on the host.

## Related Decisions

- [2026-08-17-phase2-usb-transport-jtag-first.md](2026-08-17-phase2-usb-transport-jtag-first.md) (superseded in part)
- [2026-08-17-device-link-serial-framing-protocol.md](2026-08-17-device-link-serial-framing-protocol.md)
- [2026-08-18-m2-ble-hid-output-seam.md](2026-08-18-m2-ble-hid-output-seam.md) (credential typing stays on BLE HID)
