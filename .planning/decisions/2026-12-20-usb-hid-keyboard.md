# USB HID Keyboard Output Beside BLE, One Transport Rule

**Date**: 2026-12-20
**Status**: Proposed
**Bead**: `ai-bitwarden-hw-key-z6u` (ADR bead `z6u.1`)
**Amends**: [2026-08-18-m2-ble-hid-output-seam.md](2026-08-18-m2-ble-hid-output-seam.md) (typing no longer BLE-only), [2026-12-20-m3-fido2-architecture.md](2026-12-20-m3-fido2-architecture.md) (the composite device gains a 4th interface)
**Design**: [../design/2026-12-20-usb-hid-keyboard.md](../design/2026-12-20-usb-hid-keyboard.md)

## Context

M2 chose BLE HID for typing because USB HID was believed to need an eFuse burn and was blocked by esp-idf-sys#377. M3 proved a software PHY switch and a raw-TinyUSB composite device (CDC + FIDO HID). Andreas wants typing over USB too.

## Decision

1. The composite device gains a boot-keyboard HID interface: ITF 3, EP 0x84 IN, 8-byte report, no report ID. It is added last, `bcdDevice` goes to 0x0101, and PID stays 0x4005. All HID callbacks route on instance (today the set_report callback feeds every OUTPUT report to the FIDO queue, which a Caps Lock LED report would corrupt).
2. Transport rule, in `bhk-core`, pure and host-tested: USB if its keyboard interface is mounted and not suspended, else BLE if connected, else none. The rule takes a `TypingTarget` preference (Auto / USB / Bluetooth), fixed to Auto for now. The transport is chosen at enqueue, pinned for the whole request, aborted on drop, and never failed over.
3. The chrome shows one typing-target glyph (USB or BLE). Type and Autofill rows are gated on the chosen transport.
4. One firmware typing worker serves both transports through a `ReportSink` trait, with one request in flight (capacity 1). Requests with unmappable characters are refused whole. Every abort ends in a key-up, and a failed key-up is retried while the link is up.
5. Typing happens only after an on-device press. Enter is never sent. GET_REPORT on the keyboard interface never echoes keystrokes. Nothing host-to-device on that interface can trigger typing.
6. Safe mode has no USB keyboard (USB-Serial-JTAG only); BLE still types.
7. `bhk_usb_start(bool keyboard)` selects one of two static descriptors, wired to `true` for now.

## Rationale

The same seam (`KeyboardOutput`, `hid-keymap`) serves both transports, and the rule is pure and host-tested. Pinning with no failover keeps a password from being split across hosts. A shared worker avoids two drifting copies of pacing, abort and plaintext-lifetime rules. Keyboard-last keeps CDC and FIDO interface numbers stable for host tools, fido-harness and Chrome. A keyboard plus FIDO device is what a YubiKey 5 enumerates as, so FIDO discovery risk is low, but a hardware regression gate (fido-harness plus a Chrome WebAuthn sign-in) is required.

## Alternatives

- Separate USB worker: rejected (duplication, both transports could type at once).
- Per-request transport prompt: rejected for now (an extra press on every Type). A Settings override is the follow-up.
- BLE-first rule: rejected, it would ignore a cable the user just plugged in.
- Keyboard always in the descriptor, no start flag: rejected, a boolean now is cheap and a later "no keyboard" policy build would otherwise need descriptor surgery.

## Consequences

- A mounted USB host gets an unpaired keyboard; the on-device press stays the only gate. Physical access is already the accepted boundary, with the PIN-gated vault (`vpq`) as the future one.
- With Auto, BLE typing is unusable while the device is mounted on a USB host, until the Settings override lands.
- macOS shows the Keyboard Setup Assistant once (answer ANSI). US layout only (`gty.14` parked). BIOS and FileVault pre-boot are not promised.
- 4 of 5 ESP32-S3 IN endpoints are in use; one more (for example CCID) hits the limit.
- A host that mounts the device but blocks the keyboard driver still reads as "USB"; a "driver bound" signal is a hardware-check follow-up.
- The BLE path is refactored into the shared worker and needs hardware re-verification. This also closes the gap that BLE checks the link only at dequeue.
- Hardware testing uses a test-only `kbd-test-type` feature with non-secret text and a frontmost-app guard, never vault secrets.
- Deferred follow-ups (P3): Settings "Type over" override; Caps Lock guard from the LED byte; "driver bound" signal.
