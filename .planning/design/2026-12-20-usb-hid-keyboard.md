# Design: USB HID keyboard auto-type beside BLE (bead ai-bitwarden-hw-key-z6u)

Author: Ada (architect), 2026-12-20. Status: proposed. Advisory: no code here.

## Overview

Add a boot-keyboard HID interface to the composite USB device (CDC + FIDO HID
today) and route the existing `KeyboardOutput` requests to USB or BLE by one
rule that lives in `bhk-core`. Typing logic is pulled out of `ble_keyboard.rs`
into one shared worker so the two transports do not each get a copy.

## Requirements

- Type over USB HID with the same `OutputRequest`/`Action::Emit` path and `hid-keymap`.
- When both links are up, one rule picks the transport, and the chrome shows which one.
- Type rows are gated on the transport that rule picks.
- No change to FIDO over USB, CDC sync, safe mode or the USB watchdog.

## Constraints

- Raw TinyUSB through `bhk_usb` (no `esp_tinyusb`, esp-idf-sys#377), hand-written FFI.
- ESP32-S3 OTG: at most 5 IN endpoints active besides EP0. Today: 0x81, 0x82, 0x83. Adding 0x84 makes 4.
- Composite USB only exists outside safe mode. Safe mode stays USB-Serial-JTAG only.
- US layout only (`hid-keymap`, gty.14 parked).

## 1. Descriptor and interface layout

```
ITF 0  CDC comm   EP 0x81 notif          (unchanged)
ITF 1  CDC data   EP 0x02 / 0x82         (unchanged)
ITF 2  FIDO HID   EP 0x03 / 0x83, 64 B   (unchanged, HID instance 0)
ITF 3  Keyboard   EP 0x84 IN, 8 B, bInterval 5 ms, subclass BOOT, protocol KEYBOARD (HID instance 1)
```

- Use `TUD_HID_DESCRIPTOR(ITF_KBD, STR_KBD, HID_ITF_PROTOCOL_KEYBOARD, ...)`. A protocol other than NONE sets subclass BOOT. The report descriptor is `TUD_HID_REPORT_DESC_KEYBOARD()` with **no report ID**, so report mode and boot mode use the same 8-byte format that `HidReport::to_bytes` already produces. LED output arrives through SET_REPORT on the control pipe, so no OUT endpoint is needed.
- Put the keyboard **last**, so the CDC and FIDO interface numbers do not move for host tools, fido-harness and Chrome.
- Bump `bcdDevice` 0x0100 to 0x0101: Windows caches configuration descriptors per VID/PID/bcdDevice. Keep PID 0x4005, because device-link and the host tools match on it.
- `CFG_TUD_HID 2`. **Every HID callback must route on `instance`.** Today `tud_hid_set_report_cb` ignores `instance` and pushes every OUTPUT report into the FIDO rx queue. Unchanged, a Caps Lock LED report (1 byte, zero-padded) would land in CTAPHID as a frame. The same applies to `report_complete_cb` (kick FIDO tx only for instance 0), `tud_hid_ready`/`tud_hid_report` (switch to the `_n_` variants) and `descriptor_report_cb` (return the right descriptor per instance).
- `tud_hid_get_report_cb` for instance 1 returns an all-zero report (or stalls), and **never** the last input report: during a type, that report holds a keystroke of the password.
- Boot protocol costs one descriptor field, so declare it. The design does not promise BIOS or FileVault pre-boot support, and that is not part of acceptance.
- `bhk_usb_start(bool keyboard)` picks one of two static configuration descriptors (with or without ITF 3). It is wired to `true` for now. This keeps a later Settings toggle, or a corporate-policy "no keyboard" build, to one boolean with no descriptor surgery. The cost is small now; it would be expensive to add later.

### Enumeration risks

| Risk | Assessment / mitigation |
|---|---|
| Keyboard breaks FIDO discovery (Chrome, macOS) | Low. Chrome and python-fido2 match on usage page 0xF1D0 per interface, and macOS makes a separate IOHIDDevice per interface. Keyboard + FIDO (+CCID) is what a YubiKey 5 enumerates as. A hardware regression gate is still required: rerun the fido-harness board scenarios plus one Chrome WebAuthn sign-in. |
| macOS "Keyboard Setup Assistant" on first plug | Expected, once per VID/PID. Answer ANSI. Cosmetic; mention in the runbook. |
| Windows stale descriptor cache | bcdDevice bump. |
| Endpoint / FIFO budget | 4 of 5 IN endpoints. The FIFO adds 8 B to 64+64+8+EP0; fine on dwc2. Note: one more IN endpoint later (for example CCID) hits the limit. |
| Safe mode | No composite device, so no USB keyboard. BLE still types when safe mode was only requested, as today. |
| Watchdog / deadman | No new inputs. The keyboard sender takes the `SharedUsbLink` lock around every shim call (the same discipline as `fido_usb::send`), so it cannot race `stop_composite`. It never blocks the TinyUSB task: the shim sends from the worker thread with a timeout. |
| Endpoint-claim thread safety | `tud_hid_n_report` from a non-TinyUSB task is the supported pattern (usbd_edpt_claim takes an OS mutex). Use a separate kbd mutex in the shim, not the FIDO `s_hid_tx_lock`. |

New shim API (plain C, hand-declared in `usb_otg_ffi.rs`):

```
bool     bhk_usb_kbd_send(const uint8_t report[8], uint32_t timeout_ms); // waits for tud_hid_n_ready(1)
uint8_t  bhk_usb_kbd_leds(void);       // last LED byte the host set (Caps Lock = bit 1)
bool     bhk_usb_kbd_present(void);    // started with keyboard=true
```

Bus-reset generation already exists (`bhk_usb_bus_reset_count`), so the worker reuses it.

## 2. Transport choice

**One rule, in `bhk-core`, pure and host-tested:**

```
target = USB  if usb.keyboard_present && usb.mounted && !usb.suspended
       = BLE  else if ble == Connected
       = none otherwise
```

- The rule is applied **at enqueue**, and the chosen transport is **pinned for the whole request**. If that transport drops mid-request, the request is aborted, **never failed over**. Failing over would type the rest of a password into a different host.
- Core contract: add `enum OutputTransport { Usb, Ble }` and `fn transport(&self) -> Option<OutputTransport>` to `KeyboardOutput`. `link_state()` keeps its meaning, now defined as "the state of the transport a Type would use right now", so the existing gating (`emit_or_route`, `activate_autofill`) and the deep-sleep `link_blocks_sleep` stay as they are. Put `choose_transport(usb: UsbKbdState, ble: HidLinkState, pref: TypingTarget) -> Option<OutputTransport>` in core so the emulator and firmware call the same function.
- `pref` (Auto / USB / Bluetooth) is a parameter from day one, fixed to `Auto`. The Settings row is a deferred bead. The case it exists for: the device is plugged into laptop A for charging or sync, and the user wants to type into a BLE-paired machine B. Under Auto that is impossible while A has the device mounted. Cost now: one enum. Cost later without it: changing the signature in every caller.
- `usb.mounted` means configured and not suspended. The firmware does not sense VBUS, so unplugged reads as suspended, which is the right answer. A host that mounts the device but whose policy blocks the keyboard driver (USBGuard, EDR) would still read "USB" and typing would go nowhere. Hardware check: see whether macOS, Windows and Linux fetch the keyboard report descriptor or send SET_IDLE. If one of those is a reliable "driver bound" signal, AND it into `usb.mounted`. Otherwise accept the gap and document it.

**UI (Uma to finalise glyph and copy):**

- Chrome: today's single BLE glyph becomes **one "typing target" glyph**: a USB glyph when the target is USB, the BLE glyph (with its current colours) otherwise, and nothing when Unavailable. One glyph that answers "where will Type go", not two status icons. `ChromeContribution.ble: Option<HidLinkState>` becomes `keyboard: Option<KeyboardIndicator { state, transport }>`, a small rename across the list and detail views and their tests. Uma checks whether the u8g2 icon font has a USB glyph.
- Type and Autofill rows: gated exactly as today, on the effective `link_state() == Connected`. The not-connected screen copy changes from "No keyboard connected" (BLE icon) to the neutral "Plug in USB or connect Bluetooth".
- The press on the Type or Autofill row stays the confirmation. No extra confirm for USB.

## 3. Security

- **New exposure:** a USB keyboard is trusted the moment it enumerates (no pairing step, unlike BLE). Any host that mounts the device can receive keystrokes. What still bounds it: the device types only on an on-device press, never on a host request. Nothing host-to-device on the keyboard interface (SET_REPORT LEDs, SET_PROTOCOL, SET_IDLE) can trigger typing or read state. Physical access is already the accepted boundary (plaintext-at-rest decision); the PIN-gated vault (`vpq`) is the real future boundary and covers USB the same way.
- **Main real risk: typing into the wrong host or window.** Mitigated by the visible target glyph, transport pinning, no failover, and (deferred) the manual override.
- **Rate:** one request in flight. The shared worker takes **capacity 1** and rejects with "busy" while typing. Today BLE allows 4 queued requests, so four Autofill presses type the credentials four times. There is no host-triggered typing, no auto-repeat, and no remote InputInject typing in production builds (it stays behind test features).
- **No auto-submit:** `HidKey::Enter` is still never emitted. Unchanged.
- **Unmappable characters:** today `hid-keymap` drops them and keeps typing, so a non-ASCII password is typed **partially and silently**. The shared engine pre-validates the whole request and refuses it if any character is unmappable. This also fixes BLE.
- **GET_REPORT** on the keyboard interface never echoes keystroke state (see section 1).
- **Caps Lock:** host Caps Lock inverts letters typed by the device, on BLE today as well. USB gives the LED byte. Compensating is platform-dependent (macOS ignores Shift under Caps Lock, Windows does not), so the right move is to refuse with a message, not to compensate. Deferred follow-up; it needs the completion channel the detail view already flags as missing.

## 4. Key release and stuck keys

- Host side: removing a HID device (unplug, re-enumeration after a crash or watchdog restart, BLE disconnect) makes macOS, Windows and Linux release its keys. Unplug cannot leave a key stuck on the host.
- Device side, worker rules (the same for both transports):
  1. Before each report, check that the pinned transport is still up **and** that its generation matches the one at enqueue (USB: bus-reset count + mounted + !suspended; BLE: connected, plus a connection-id or connect-count generation). On mismatch, abort the request.
  2. Every abort sends a best-effort all-zero key-up on the same transport.
  3. If a key-down send fails or times out: abort, then key-up. If a **key-up** send fails while still mounted, retry it until it succeeds or the link drops. Key-up is the one report that must not be lost: a lost key-up with the host still attached means auto-repeat.
  4. On `tud_mount_cb` / bus reset: clear any pending keyboard report. A request is never carried across a new host session (this mirrors the FIDO `xQueueReset` rule).
  5. Host suspend mid-type counts as a drop: abort. The host sleeping means nobody is looking.
- This also closes an existing BLE gap: `typing_worker_loop` checks `ble_connected()` only at dequeue, not between reports.

## 5. Layout

US-ASCII only, as on BLE. USB adds no new limit, but if the Keyboard Setup Assistant answer is ISO or JIS, macOS remaps the `` ` ``/`§` keys and a few others. Runbook: answer ANSI. Real layout selection is still gty.14. Pre-validation (section 3) means an unsupported character refuses the request instead of corrupting it.

## 6. Sustainability: shared typing engine

**Quick path (rejected):** copy `typing_worker_loop` into a `usb_keyboard.rs`. Future cost: two drifting copies of pacing, abort and plaintext-lifetime rules, two 16 KB stacks, and two transports that could type at the same time.

**Sustainable path (recommended):**

- `hid-keymap` gains a pure `typist` module: a validated plan (refuse if unmappable) that yields `Report(HidReport) | Pause(ms)` with the step and report pacing that lives in `ble_keyboard.rs` today, plus `release()`. Host-tested, with no knowledge of BLE, USB or core. The firmware maps `OutputStep` to typist steps, so `hid-keymap` still does not depend on core.
- Firmware `board/typing.rs`: **one** worker thread and one queue (capacity 1), with a `ReportSink` trait (`send(&HidReport, timeout) -> Result`, `alive(generation) -> bool`, `generation()`) that `BleSink` (the two characteristics) and `UsbSink` (shim + link lock) implement.
- `BoardKeyboard` (router) implements `KeyboardOutput`. It calls core's `choose_transport`, pins the sink, and enqueues. `BoardPlatform::Keyboard = BoardKeyboard`. `ble_keyboard.rs` shrinks to NimBLE setup plus `BleSink`.
- Present cost: about one extra bead of refactor. The BLE path must be re-verified on hardware afterwards. Once the logic has moved, the BLE hardware check is no longer optional.

## 7. Testing

**Host and headless (no hardware):**

- `hid-keymap::typist` unit tests: plans, pre-validation refusal, release.
- Core: a truth table for `choose_transport`, chrome indicator render tests, and the gating tests run against the effective state.
- Emulator: `CapturingKeyboard` gains simulated links. A test-mode endpoint `POST /api/keyboard/links {usb_mounted, ble}` sets them, and each `GET /api/typed` entry gains a `transport` field. A headless test asserts: USB-only goes to usb, BLE-only to ble, both go to usb, neither shows the not-connected screen, and the chrome glyph changes (zoomed PNG check). Simulate a drop mid-sequence with a `drop_after_reports` knob, and assert an abort with no further text.

**Hardware (without typing into the wrong window):**

- Test trigger: a test-only feature `kbd-test-type` (never in `default`, test banner shown, the same pattern as D11 `fido-test-approve`) adds a device-link `TypeTest { text }` message. It enqueues through the **real** `BoardKeyboard` router with harness-chosen non-secret text. This avoids relying on InputInject, which has failed to drive typing before, and means no vault secret is ever typed in tests. Use only demo-seed or test vaults on hardware.
- Capture target: `tools/kbd-capture/`. It opens a scratch window (a Python tkinter Entry, or a local HTML page with a focused textarea that posts to localhost), brings it to the front, and **checks the frontmost app with `osascript` immediately before each TypeTest. If the frontmost app is anything else, it does not type.** It compares the captured text with the sent text.
- Raw-report capture (spike, macOS): `hidapi` reads of the keyboard interface (usage page 0x01, usage 0x06, VID 0x303A/PID 0x4005) need Input Monitoring permission for the terminal. Without an exclusive (seize) open, keystrokes **also** reach the focused window, so the frontmost-guard is still required. Check whether `hid_darwin_set_open_exclusive(1)` can seize the keyboard without root. If it can, that is a fully isolated byte-exact capture and the preferred harness. If it cannot, the scratch window is primary and hidapi only checks report bytes and key-up.
- Enumeration checks: `ioreg -p IOUSB -l -w0` / `hidutil list` show the keyboard interface. The fido-harness board scenarios pass unchanged. One Chrome WebAuthn sign-in passes.
- Drop scenarios (Andreas): unplug mid-type (no stuck key, request aborted); host sleep mid-type; BLE + USB both up (types to USB, glyph shows USB); unplug, then the next Type goes to BLE; SafeUsb reboot (no keyboard interface, BLE still types).

## Implementation tasks (one bead each)

1. **ADR**: amend the M2 seam ADR ("typing stays on BLE") and roadmap line 146, and add the new ADR plus INDEX row. scribe, in a worktree. No deps.
2. **hid-keymap typist**: pure plan, pacing, pre-validation, release, host tests. Ruby. No deps.
3. **UX spec** (small): target glyph, USB icon availability, not-connected copy, "busy" handling. Uma. No deps.
4. **Core transport seam**: `OutputTransport`, `KeyboardOutput::transport`, `choose_transport` + `TypingTarget` (Auto only), `KeyboardIndicator` chrome rename, copy update; emulator simulated links + `/api/typed` transport + `/api/keyboard/links` + headless test. Ruby. Deps: 3.
5. **Shim keyboard interface**: ITF 3 / EP 0x84 boot keyboard, bcdDevice bump, `CFG_TUD_HID 2`, per-instance callback routing (FIDO set_report fix), zero GET_REPORT, LED capture, `bhk_usb_kbd_send/leds/present`, `bhk_usb_start(bool)`, FFI. Ruby. Hardware gate: enumeration + fido-harness regression before task 6 starts. No deps.
6. **Firmware shared worker + router**: `board/typing.rs` (`ReportSink`, one worker, capacity 1, the abort and key-up rules), `BleSink`, `UsbSink` (link lock), `BoardKeyboard`, `ble_keyboard.rs` slimmed. Ruby. Deps: 2, 4, 5.
7. **HW test tooling**: `kbd-test-type` feature + device-link `TypeTest` + `tools/kbd-capture` (frontmost guard) + hidapi-seize spike + a board scenario. Tess (device-link message by Ruby). Deps: 6 (the message can start after 5).
8. **HW acceptance session** (Andreas): the section 7 hardware list, plus a BLE re-verification after the refactor. Deps: 6, 7.

Deferred follow-ups (P3, file now so they are not lost): Settings "Type over: Auto/USB/Bluetooth"; Caps Lock guard using the LED byte (needs the completion channel); a "driver bound" signal if the hardware check finds one.

## ADR draft (for task 1)

**Title:** USB HID keyboard output beside BLE, one transport rule
**Status:** Proposed. **Amends:** 2026-08-18-m2-ble-hid-output-seam (typing no longer BLE-only), 2026-12-20-m3-fido2-architecture (composite gains a 4th interface).

**Context.** M2 chose BLE HID for typing because USB HID was believed to need an eFuse burn and was blocked by esp-idf-sys#377. M3 proved a software PHY switch and a raw-TinyUSB composite device (CDC + FIDO HID). Andreas wants typing over USB too.

**Decision.**
1. The composite device gains a boot-keyboard HID interface: ITF 3, EP 0x84 IN, 8-byte report, no report ID. It is added last, bcdDevice goes to 0x0101, and PID stays 0x4005. All HID callbacks route on instance.
2. Transport rule, in bhk-core: USB if its keyboard interface is mounted and not suspended, else BLE if connected, else none. Chosen at enqueue, pinned per request, abort on drop, never fail over.
3. The chrome shows one typing-target glyph. Type rows are gated on the chosen transport.
4. One firmware typing worker serves both transports through a `ReportSink`, with one request in flight. Requests with unmappable characters are refused whole. Every abort ends in a key-up.
5. Typing happens only after an on-device press. Enter is never sent. GET_REPORT never echoes keystrokes.
6. Safe mode has no USB keyboard.

**Rationale.** The same seam (`KeyboardOutput`, `hid-keymap`) serves both transports, and the rule is pure and host-tested. Pinning plus no failover keeps a password from being split across hosts. The shared worker avoids two drifting copies.

**Alternatives.**
- Separate USB worker: rejected (duplication, and both transports could type at once).
- Per-request transport prompt: rejected for now, because it adds a press to every Type. A Settings override is the follow-up.
- BLE-first rule: rejected, because it would ignore a cable the user just plugged in.
- Keyboard always in the descriptor, with no start flag: rejected; a boolean now is cheap.

**Consequences.**
- A mounted USB host gets an unpaired keyboard.
- With Auto, BLE typing is unusable while the device is mounted on a USB host, until the override lands.
- macOS shows the Keyboard Setup Assistant once.
- 4 of 5 IN endpoints are in use.
- The BLE path is refactored and needs hardware re-verification.
