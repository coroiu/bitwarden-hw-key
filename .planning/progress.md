# Project Progress

**Last Updated**: 2026-12-20 (M3 FIDO2 in progress, see below); earlier: 2026-08-19 (M2 CORE HARDWARE-PROVEN: BLE HID typing + autofill verified on physical T-Embed CC1101; gty.9 + gty.13 merged; remaining M2: gty.10/11/12; next-steps tranche: deep-sleep + persistence + pairing)

## M3 (FIDO2 / Passkeys): IN PROGRESS (2026-12-20)

Epic `ai-bitwarden-hw-key-qqo`. ADR: `decisions/2026-12-20-m3-fido2-architecture.md`. Runbook: `docs/fido-hardware-runbook.md`.

- **Proven on hardware (T-Embed CC1101):** composite USB (CDC + FIDO HID) is the default build (`usb-otg`), with safe mode and a 1200-baud touch; harness 18/18 over USB with the `fido-test-approve` build (9 skipped: PIN, Settings, NFC); register and sign-in in Mac Chrome work.
- **Done, not hardware-proven by this doc:** vault passkeys, read-only on the device (host and emulator tests); NFC mode on the extra button (GPIO6, PIN, 60 s, one tap) replaces two-tap, merged 4b6be3c; works on a second Android phone; the first phone's Google Play services never closes the "Remove your key" sheet. The user has since confirmed NFC mode and the phone account list on hardware; `nfc` is a default feature (qqo.35).
- **PIN wheel** stays on the last digit (qqo.51); counting detents recovers a 4-7 digit PIN (accepted, hardening in `oyd`).
- **Open:** qqo.31 (Chrome: username-less, deny, timeout), qqo.34, qqo.36, qqo.38, f8w (devctl flash can leave download mode), oyd, z6u (USB HID keyboard).

---

## Current Status (2026-08-19)

### M2 (Type It): CORE PROVEN ON HARDWARE (2026-08-19)

**MILESTONE ACHIEVED: BLE HID typing and autofill verified end-to-end on physical T-Embed CC1101 (Andreas + orchestrator ceremony, 2026-08-19).**

**Merged Workstreams (gty.9 + gty.13):**
- **gty.9** (MERGED): Real `BLEHIDDevice` actuator + typing-worker task. **Critical hardware discovery:** BLE enabled on the firmware overran internal DRAM, causing heap-OOM reboot-loop on the 108KB framebuffer allocation. Fixed via PSRAM enablement: routed the FrameBuffer565 to the T-Embed's 8MB octal PSRAM, while pinning the CPU-only DMA scratch buffer (frame_bytes) to internal DMA-capable RAM. Requires a custom 3M partition table (product+NimBLE overrun stock 1MB app partition). Typing worker successfully typed real credentials over BLE into a Mac text field.
- **gty.13** (MERGED): Detail-page action UX redesign. Default-focused **Autofill button** (new) emits one atomic `OutputRequestBody::Sequence([Type(username), Key(Tab), Type(password)])` with no auto-submit. Restyled action menu: chip-less, centered. New `core/src/render/menu.rs` component. Keeps per-field Type as secondary action. Headless e2e test asserts exact sequence over `GET /api/typed`. **Autofill verified on hardware: username → Tab → password in sequence.**

**Known & Parked:**
- **gty.10** (not started): GAP device name shows "nimble" post-pair; fix folded into bonding implementation.
- **gty.14** (PARKED): US-keyboard-layout-only limitation. Layout-selection multi-table is the documented future path; US is fine for PoC.
- **Agent inject-nav automation** (investigation): Did not successfully drive the Type action on hardware during automated agent nav, though manual encoder nav works. Flag for gty.11 cross-platform acceptance.

**Remaining M2 (Hardware-Gated, Ordered by Dependency):**
1. **gty.10**: Pairing/bonding + LTK persistence (NVS) + persist the paired-device set + mark active device + GAP name fix. Hard prerequisite for functional multi-device bonding.
2. **gty.11**: iOS RPA + cross-platform "type into a real login form" acceptance testing. Includes agent-automation investigation.
3. **gty.12** (P3): Optional serial verify-echo for debugging.

---

## Next Steps: Priority Tranche (Andreas 2026-08-19, ordered)

The following sequence gates M3 (FIDO2 / passkeys) and improves the M2 demo quality:

1. **Deep Sleep Power Management** (bead `ai-bitwarden-hw-key-194`, Ada designing)
   - **Scope:** Settings toggle to enable/disable deep sleep; screensaver toggle drives the setting; auto-disable on USB power.
   - **Architecture couple:** Deep sleep epic `dje` (idle-screensaver, WS1+WS2 merged, WS3 pending).
   - **Impact:** Extends battery life significantly; PoC-critical for demos without constant USB.

2. **BLE Paired-Device Persistence & Mark-Active** (gty.10)
   - **Scope:** Store LTK and paired-device set across reboot via NVS; mark one device as active for typing. Basic bonding UX (on-screen passkey during pairing).
   - **Dependency:** M2 core typing verified on hardware (DONE).
   - **Impact:** Device "remembers" bond across reboot; multi-device support unblocked.

3. **Vault-Item Persistence & Settings "Clear All"** (bead `ai-bitwarden-hw-key-dh9`, Ada scoping)
   - **Scope:** Persist decrypted vault items across reboot; add Settings view with "clear all items" option.
   - **SECURITY DECISION PENDING (Andreas to decide):** Current model = RAM-only, zeroize on lock. Persisting decrypted credentials at rest changes trust model. Options: plaintext NVS, HW-encrypted NVS (via AES key burned in OTP), PIN-encrypted. **Ada to scope all three; lean toward at least HW-encrypted NVS as the minimum bar for a demo.**
   - **Impact:** Device retains vault state without re-sync; essential for untethered demo flow.

4. **M3 (FIDO2 / Passkeys)** — After above sequence completes, unblocked.

---

## Earlier Status (2026-08-17)

**M0 (Platform Migration) COMPLETE: ON-HARDWARE VALIDATED (2026-08-17)**
Epic `ai-bitwarden-hw-key-8d7` closed. All nine workstreams (W1-W9) merged to main. Full on-hardware validation completed on physical Lilygo T-Embed CC1101 board (merge commit ef3daf6). Fixes validated: ST7789 display bring-up (Rotation::Deg270, native unrotated 170x320 panel size, software reset, color inversion, display_offset(35,0)), CC1101 variant pinmap corrected (SPI SCLK/MOSI/CS GPIO11/9/41, DC GPIO16, backlight GPIO21, rotary encoder GPIO4/5, button GPIO0), quadrature decoding via GPIO edge interrupts, detail-view stack overflow fixed (sdkconfig.defaults relocated to workspace root, stack size raised to 32KB), demo-seed feature added (off-by-default). All display rendering, color accuracy, encoder response, and full navigation/detail-view stacks hardware-verified.

**M1 (Vault Browse) DEVICE DISPLAY: COMPLETE**
Credential list and detail views designed and implemented on color + rotary encoder. Full render/nav/input stacks merged to main and verified headless. Real vault sync delivery complete via M1.5 (Web Companion).

**M1.5 (Web Companion) PHASE 1 COMPLETE: END-TO-END REAL VAULT SYNC VERIFIED**
Architecture: local Rust server (axum + tokio) linking the Bitwarden SDK, thin vanilla-JS web UI served over 127.0.0.1, server-owned DeviceTransport (Phase 1: HttpEmulatorTransport via CBOR /api/sync; Phase 2: native BLE/USB to T-Embed). Real flow verified end-to-end: live Bitwarden login with 2FA, vault sync of 24 items, push to emulated device, device renders credential list and detail view with masked passwords. Beads: epic ai-bitwarden-hw-key-eml with children eml.1 through eml.11 delivered. eml.1 (SDK feasibility on host, proven); eml.2 (axum server skeleton + bearer-token boundary); eml.3 (auth: login form, SDK login_password, 2FA support); eml.4 (vault read: SDK sync, metadata-only list); eml.5 (device transport: HttpEmulatorTransport); eml.6 (web UI: vanilla JS, login, vault list, sync button); eml.7 (integration tests); eml.8 (docs); eml.10 (startup banner); eml.11 (login fix). eml.9 and eml.12 closed as superseded/duplicate. Epic eml remains OPEN for Phase 2.

**Key Fix in eml.11:** Real login returned 401 until ClientSettings.bitwarden_client_version was set to Some(CARGO_PKG_VERSION). The live Bitwarden API rejects requests lacking the client-version header. This class of bug surfaces only against the live API, not compile-only checks or dev mocks. Fix committed; real vault sync now fully functional.

**Security Posture in Place (PoC):** Bind 127.0.0.1 only; per-process bearer token; passwords never sent to browser; metadata-only vault list; decrypted vault server-side only, pushed to device during sync, zeroized on lock/logout. A gitignored debug test account exists at data/dev-account.env for end-to-end testing (do not commit; never print the password in docs).

**Next: Phase 2 (native BLE/USB transport to physical T-Embed, firmware sync handler) overlaps M2 (Type it). Hardware validation now complete, so Phase 2 is unblocked and can proceed.**

## Completed (Prototype Era: 128x32 Mono OLED + 3-Button Navigation)
Historical work from the initial Adafruit HUZZAH32 prototype. Treated as throwaway pending M0 green-field redesign. Salvageable components: credential data model, sync/storage layer concept.

- 2026-01-22: Phase 1.3 Credential List View complete
  - Created create_credential_list_view() function in simple_view.rs
  - Format: "Name (username)" for each credential
  - Empty state shows "No credentials" / "Sync from vault" (items marked unfocusable)
  - Desktop emulator recreates view when credentials change
  - Initial view loads credentials from storage on startup
  - Tested with 8 credentials - scrolling works perfectly
  - Added HTTP shutdown endpoint (POST /api/shutdown)
  - Implemented marquee text scrolling for long credential names:
    - Text automatically scrolls horizontally when focused and exceeds available width
    - Scroll speed: SCROLL_SPEED=3 frames (tunable constant)
    - Pauses at beginning and end before wrapping around
    - Resets to start when item loses focus
    - Uses character-skipping approach (skips chars from left as offset increases)
    - Added 1px horizontal margins to prevent text from touching borders
    - Note: Current text rendering system doesn't support true clipping; may need refactor later
- 2026-01-22: Phase 1.2 Storage complete
  - Added chrono dependency for timestamps
  - Created DesktopStorage module (src/desktop/storage.rs)
  - Implements JSON file storage at ./data/credentials.json
  - Credentials automatically loaded on startup
  - Credentials persisted on sync and cleared on clear
  - Added last_sync timestamp tracking
  - Added /data directory to .gitignore
  - Updated CLAUDE.md with safe emulator management practices
  - Tested persistence across emulator restarts
- 2026-01-22: Phase 1.1 Foundation complete
  - Added tiny_http, ciborium, serde, and serde_json dependencies
  - Created credential data model (Credential, SyncRequest, SyncResponse) in src/credentials/mod.rs
  - Implemented HTTP server with three endpoints:
    - POST /api/sync - Accepts CBOR-encoded credentials
    - GET /api/status - Returns server status and credential count
    - POST /api/clear - Clears stored credentials
  - Integrated HTTP server into desktop emulator (runs on localhost:8080)
  - Desktop emulator detects credential changes from HTTP sync
  - Created json_to_cbor example tool for testing
  - Successfully tested all endpoints with curl
- 2026-01-22: Defined Phase 1 roadmap and testable use-case
  - Decided on keyboard emulation first (BLE HID), FIDO2 in Phase 2
  - Created comprehensive technical design document for Phase 1
  - Designed emulator HTTP protocol (desktop runs server, Web Vault connects)
  - Updated roadmap with 4-phase approach and 4-week Phase 1 timeline
  - Documented architectural decisions in three new ADRs
- 2026-01-22: Completed comprehensive research on ESP32 NVS storage and BLE HID keyboard
  - Documented NVS API usage with esp-idf-svc Rust bindings
  - Researched storage capacity limitations and best practices
  - Identified esp32-nimble as the primary BLE stack for Rust
  - Documented BLE HID protocol requirements and specifications
  - Created implementation recommendations and phased roadmap
  - Updated references with all discovered resources
- 2026-01-21: Implemented focus management system for simple_gui
  - Created FocusEvent enum (Gained, Lost, Activated) for high-level focus events
  - Extended Component trait with focus methods (is_focusable, on_focus_event, on_input)
  - Added Document focus tracking and navigation (focus_next, focus_previous)
  - Implemented VerticalMenu focus handling with internal selection management
  - Added auto-scrolling to keep selected items visible in viewport
  - Created visual selection feedback with white borders on menu items
  - Fully integrated keyboard input through desktop emulator
- 2026-01-21: Implemented desktop emulation with minifb
  - Created separate binary for desktop development
  - Added keyboard input mapping (Arrow Up/Down, Space)
  - Implemented 8x scaling (128x32 → 1024x256 window)
  - Zero bloat on ESP32 binary through target-specific dependencies
- 2024-05-31: Implemented vertical menu rendering (commit dc52222)
- 2024-05-31: Added "hello world" label component (commit e62c78a)
- 2024-05-31: Ported render functionality (commit 22a74a5)
- 2024-05-31: Scaffolded lifecycle update functions (commit ae7c3fb)
- 2024-05-31: Scaffolded component creation (commit afa3e57)
- ESP32 platform setup with esp-rs framework
- OLED display driver integration (128x32 SSD1306)
- Basic GUI component system

## In Progress

### M1.5 Phase 2 Design Complete (2026-08-17)

**ADRs and Decisions Accepted:**

Two architectural decisions formalize Phase 2 scope and close design uncertainty:

1. **USB-Serial-JTAG transport (ADR 2026-08-17-phase2-usb-transport-jtag-first)**
   - **Status**: Accepted
   - **Basis**: Feasibility spike (bead `ai-bitwarden-hw-key-8bi`). TinyUSB blocked by `esp-idf-sys#377` (unresolved since June 2025); adoption requires irreversible USB_PHY_SEL eFuse burn, losing easy flash/monitor on that unit. USB-Serial-JTAG is immediately viable, keeps dev loop intact.
   - **Outcome**: Phase 2 syncs over USB-Serial-JTAG (ROM CDC, no external controller). TinyUSB deferred to M2 with open re-evaluation.
   - **M2 note**: USB HID typing also needs TinyUSB + eFuse burn. Strong case to prefer BLE HID for M2 or accept dedicated typing unit. No pre-decision.

2. **Device-Link Serial Framing Protocol (ADR 2026-08-17-device-link-serial-framing-protocol)**
   - **Status**: Accepted (implemented in Phase 2 WS1, merged to main, bead ai-bitwarden-hw-key-2ox.1)
   - **Content**: Binary frame header (magic 0xB1 0x7C, type u8, flags, len u32 LE, payload, crc32 LE), 11-variant message multiplex (host->device: SyncBegin, SyncChunk, SyncEnd, InputInject, FramebufferRequest, Ping; device->host: SyncAck, SyncNack, FramebufferData, Log, Pong), CBOR-encoded structured payloads reusing `push_protocol::{SyncRequest, SyncResponse, Credential}` plus a `WireIntent` enum.
   - **Outcome**: Portable protocol over any byte stream (USB-Serial-JTAG now, swappable later). Multiplexes sync, verify-seam (agent-driven NavIntent injection + framebuffer capture), and device logs. Closed bead `ai-bitwarden-hw-key-dvm` (real-target verification).

**Phase 2 Epic (ai-bitwarden-hw-key-2ox):**
- **WS1** (device-link crate, merged to main): Design and implement binary framing, message types, CBOR encoding/decoding, streaming reassembly.
- **WS2-WS6** (scoped, hardware-gated): Firmware USB-Serial-JTAG driver, device-side message receiver, sync state machine, on-device storage integration, web-companion host-side USB client, verify-seam integration.

**Follow-up beads:**
- `ai-bitwarden-hw-key-8kx`: Credential detail-view scroll (MERGED earlier 2026-08-17).
- `ai-bitwarden-hw-key-2ox` (epic): M1.5 Phase 2 transport workstreams (host-side WS1/WS3a/WS4/WS6a MERGED; hardware-gated WS2/WS3b/WS6b remain).
- `ai-bitwarden-hw-key-dje` (epic): Idle screensaver (WS1/WS2 MERGED and hardware-validated; optional WS3 open).
- `ai-bitwarden-hw-key-2ed`, `nrv`, `ekd`: Other M1.5 Phase 2 and follow-up work.

**M2 Output Direction Decided (2026-08-17):**
M2 output direction decided = BLE HID (avoids the irreversible USB eFuse burn; makes Phase 2 USB-serial sync durable). Rationale in ADR and roadmap.md M2 section.

---

### M1.5 Phase 2 Implementation: First Merges (2026-08-17)

**Host-First Workstreams MERGED:**

**WS3a (2ox.7, MERGED)** — Serial sync state machine and crate (merge aa6a2b4)
- NEW `serial-sync` crate: `SerialSyncReceiver` (pure byte-fed state machine, injected time, size cap, timeout, last-known-good preserved) and `SerialSyncSource` (impl `bhk_core::SyncSource`)
- Exported `device_link::crc32` (one shared whole-blob CRC; web-companion's `crc32_of` now delegates, duplicate crc dep removed)
- Added `UsbSerialTransport::from_stream` seam (transport now generic over its stream) for downstream WS6a integration
- Host-only, `bhk_core` untouched. 48 serial-sync/device-link + 66/+1 web-companion integration tests, clippy clean, code-reviewed (no issues).

**WS4 (2ox.4, MERGED)** — Host USB-Serial transport provider (merge b6e5743)
- Host `UsbSerialTransport` + `UsbSerialTransportProvider` over device-link + tokio-serial
- `DeviceKind::UsbSerial` wired additively into `TransportRegistry` (emulator HTTP path remains intact)
- CI green, clippy clean, code-reviewed. Host-verified via in-test device simulation; true end-to-end sync deferred to WS6a.

**WS6a (2ox.8, MERGED)** — Host duplex end-to-end serial-sync proof
- Split `serial-sync` into pure `serial-sync-core` (bhk-core-free `SerialSyncReceiver`, unmodified) + `serial-sync` (wraps `SyncSource` + re-exports)
- Added web-companion host duplex harness (`tests/serial_sync_e2e.rs`): proves FULL push protocol end-to-end on the host — real `UsbSerialTransport` ↔ real `SerialSyncReceiver` over `tokio::io::duplex`, covering happy path AND size-cap rejection
- No board required, no stubs. `cargo tree` confirms web-companion stays free of bhk-core/embedded-graphics. bhk_core untouched.
- **Net result:** WS1 + WS4 + WS3a + WS6a all merged → entire USB-serial vault-sync protocol is host-proven end-to-end.

**Phase 2 Workstreams: Re-Sliced Plan (Ada design, 2026-08-17)**

WS3 and WS6 have been re-sliced into host-first (mergeable now) and hardware-gated (pending board) blocks:

- **WS2** (2ox.2): Firmware USB-Serial-JTAG byte driver — HELD pending hardware. Must confirm the load-bearing USB-Serial-JTAG assumption on the real board before more firmware work builds on it.
- **WS3a** (2ox.7): MERGED (serial-sync crate, above)
- **WS3b** (2ox.3): Firmware RX-thread + main.rs device-link wiring — HARDWARE-GATED, depends on WS2 + WS3a
- **WS6a** (2ox.8): MERGED (host duplex device-simulator harness, above). Resolved crate-pollution snag by splitting `serial-sync` into bhk-core-free `serial-sync-core` (pure `SerialSyncReceiver`) + `serial-sync` wrapper.
- **WS6b** (2ox.6): On-hardware acceptance testing only

### M1.5 Phase 2: WS2 + WS3b MERGED, Real Hardware Sync Confirmed (2026-08-18)

**WS2 (2ox.2, MERGED)** — Firmware `UsbSerialJtagLink` byte driver + console reroute, hardware-confirmed on the real T-Embed CC1101 (raw byte round-trip, framed logging coexists with flash+monitor).

**WS3b (2ox.3, MERGED)** — Firmware RX thread + `SerialSyncReceiver`/`SerialSyncSource` + `main.rs` wiring. **Real host->device vault sync is hardware-confirmed**: a push over the real USB-Serial-JTAG link produced `SyncAck { status: "ok", synced: 1, ... }` and the device's `SerialSyncSource` reflected the synced credential.

The home-menu IA (credential list + home menu navigation) is merged. Phase 2 remaining after this: WS5 (agent verify-seam, below, now reshaped) and WS6b (on-hardware visual acceptance, human-gated).

**WS5 (2ox.5, bead ai-bitwarden-hw-key-2ox.5) — reshaped: injection seam + write/logger safety fixes KEPT; framebuffer capture DEFERRED to bead `ai-bitwarden-hw-key-zmu`.**

Implemented Ada's accepted design behind a new off-by-default `remote-verify` cargo feature (mirrors `demo-seed`; default/`demo-seed`/`usb-link-echo` firmware builds untouched): `serial-sync-core`'s `SerialSyncReceiver::feed` non-breakingly split into `tick()` + `pub handle_frame()` so a caller can own its own `device_link::Decoder`; the WS3b RX thread (under `remote-verify`) routes `InputInject` frames to a new `board::remote_verify::inject_handler`/`CompositeInput` alongside the existing sync protocol; `BoardPlatform` made generic (`BoardPlatform<D, I>`, mirroring `HostPlatform`).

**On-hardware finding, and the descope it led to:** the framebuffer-capture half of this seam (`FramebufferRequest` -> `capture_handler` -> `FramebufferData`) reboot-looped a real T-Embed CC1101 on first attempt (FACT: `Ping`/`Pong` worked, then the device went unresponsive to further `Ping` and to `espflash` immediately after one `FramebufferRequest`). Root-caused by reading the actual source (not just correlation): `esp-idf-hal`'s `UsbSerialDriver::write` uses an unbounded `BLOCK` timeout and the default TX ring buffer is 256 bytes, while `capture_handler` wrote 8 KiB chunks in one `BLOCK` call each while holding the `SharedUsbLink` mutex the framed logger also needs — freezing the whole device, not just the capture. A fix (bounded `write_timeout`, 1 KiB chunks, a lock-releasing retry loop, and fixing the SAME pre-existing bug in the framed logger) was applied and reduced the failure from an indefinite freeze to a reboot loop on the very next hardware attempt, but was not confirmed working before the decision was made to **descope capture entirely** (tracked in `ai-bitwarden-hw-key-zmu`) rather than keep chasing it — its value (agent-drivable screenshots) is already covered by the emulator's headless-over-HTTP screenshot endpoint plus WS6b's human-gated on-hardware acceptance.

**KEPT and hardware-confirmed:** the injection seam (`InputInject` -> `CompositeInput`, real rotary encoder + agent-injected `NavIntent` queue) and, independent of capture, the **write/logger safety fixes** — `UsbSerialJtagLink::write_timeout` (bounded, not `BLOCK`), TX buffer raised 256 -> 2048 bytes, and `FramedUsbLogger::log` switched to the bounded write. That logger fix corrects a real latent bug in the already-merged WS2/WS3b code (its own doc comment claimed "must not hang" but used an unbounded blocking write under the same lock every other link user needs) — independently valuable regardless of capture's fate. `board::remote_verify`'s `CapturingSurface`/`capture_handler` are left in the tree (`#[allow(dead_code)]`, clearly doc-commented) as a starting point for `zmu`, not deleted; the RX thread now answers `FramebufferRequest` with a logged no-op so it can never crash the device again. All four firmware feature combos (default, `demo-seed`, `usb-link-echo`, `remote-verify`) build clean; all host tests green.

### M1.5 Phase 2 CORE GOAL ACHIEVED: Real Vault Sync to Physical T-Embed (2026-08-18)

**Merged Workstreams Summary (2026-08-18):**

The core Phase 2 goal is now COMPLETE and hardware-validated: **real Bitwarden vault sync from the web-companion to the physical T-Embed CC1101 device over USB-Serial-JTAG works reliably and is merged to main.** Entire end-to-end flow: web companion SDK login + vault fetch → serial framing + CBOR encoding → device RX thread wiring → on-device SyncAck + credential storage → rendering in list/detail views.

**1u9 (Real Vault Sync Payoff, MERGED)** — The true hardware verification: real vault credentials (1, 30, 40, 60 items tested) sync reliably over the USB-Serial-JTAG link and persist on the device through the run loop. **Three real-hardware bugs fixed**:
1. **Host push ignored SyncNack.** The host's `UsbSerialTransport` was masking a received `SyncNack` response as a timeout, causing the sync to appear to succeed on the host when the device had actually rejected it. Fixed: host now properly surfaces sync errors to the UI.
2. **Host/device 10s timeout race.** Host and device had incompatible timeout windows (both 10s) causing spurious race-condition timeouts during multi-chunk syncs on slower links. Fixed: host timeout widened to 20s to ensure device completes first.
3. **Multi-chunk byte loss + link wedge.** Device's USB-Serial RX buffer was 256 bytes (default); large syncs (40+ credentials, multi-chunk) arrived faster than the device could drain them, causing buffer overflow, dropped bytes, framing errors, and link wedges requiring a reboot. Fixed: device RX buffer raised to 4096 bytes, RX thread drains buffer on every tick, and host write pacing limited to 512B per 15ms burst to avoid overwhelming the device.

**Home-Menu IA (mwg, MERGED)** — Credential list navigation was the only app view; now Home is the top-level app root with Vault nested below it. Home shows a shield icon + "Vault" + live credential count; Pair Device and Settings are stub menu items (unimplemented). Rotary encoder navigation: CW = down, CCW = up, press = select, long-press = back. Full round-trip verified on hardware.

**Icons Without Background (ti1, MERGED)** — Home menu rows now display shield, Bluetooth, and cog icons as symbols only (no background boxes), improving visual balance and fitting multiple rows in the 320x170 display. Icons rendered via embedded-graphics primitives.

**Stack Overflow Crash Fix (17r, MERGED)** — A latent sdkconfig incremental-build issue (documented in CLAUDE.md's operational notes) caused the main task stack to remain baked at 3.5 KB instead of 32 KB on incremental builds, overflowing during vigorous rotary-encoder scrolls in the detail-view render path. Fixed by forcing a clean esp-idf-sys reconfigure and verifying the sdkconfig.h output. (This was a prerequisite for hardware validation but is categorized with Phase 2 because it enabled the real sync testing on the physical board.)

### M1.5 Phase 2: WS6b ON-HARDWARE ACCEPTANCE CEREMONY COMPLETE (2026-08-18)

**WS6b (2ox.6, CLOSED)** — On-hardware acceptance testing. Full runbook executed on the physical T-Embed CC1101 with orchestrator + Andreas present over /dev/cu.usbmodem101:

All 7 runbook steps PASSED (runbook: `docs/ws6b-hardware-acceptance-runbook.md`):
1. **Forced sdkconfig reconfigure verified** — `cargo clean -p esp-idf-sys` confirmed trap was live: main checkout's `target/` had stale 3.5KB stack baked in. After clean, `sdkconfig.h` showed correct 32KB.
2. **Flash completed** — no errors.
3. **Ping/Pong** — Device booted first try (no download-mode issue), fw=0.1.0 panel=320x170.
4. **Sync-smoke-test** — SyncAck status=ok synced=1 total_bytes=116; smoke credential on device.
5. **Real Bitwarden vault sync via web-companion** — real vault synced over real USB-serial (item count not recorded this session; realistic real-vault size). Credential list rendered + detail view (username / masked password / website) + password reveal all visually confirmed on physical board. NO cts heap crash on realistic vault size.
6. **All four NavIntents injected over serial** — Next/Prev/Activate/Back visually confirmed on physical board (first time this path exercised on real hardware).
7. **Framebuffer-request safety-check** — Device answered follow-up Pong and display stayed alive (no reboot), confirming zmu deferred capture handler is fail-safe.

**Decision: Core Phase 2 goal is COMPLETE and ready for product demo.** M1.5 Phase 2 epic (`ai-bitwarden-hw-key-2ox`) CLOSED; child `2ox.6` CLOSED.

**Follow-Up Beads Filed (Not Yet Started, not blockers):**
- **7ta**: Web-companion Target device dropdown UX polish — lists two serial nodes per T-Embed (data usbmodem101 + debug-console), should filter/label to data channel. Low-severity, sync works once right node picked.
- **cts**: Device-side heap fragmentation across many repeated syncs without reboot (architecture to assess via malloc-instrumentation).
- **z5u**: Build guard to ensure esp-idf-sys cannot silently ignore sdkconfig.defaults content changes on incremental builds (CMake reconfigure gating).
- **ego**: Full-frame-blit refresh bottleneck; observed 20MHz SPI blit taking >40ms per frame (display is the critical path, not the render loop).
- **zmu**: Framebuffer capture over serial (deferred from WS5, crash investigation needed; value covered by emulator HTTP screenshot + WS6b human acceptance for now).
- **dvm**: Real-target verification scope; injection half done (WS5), framebuffer capture deferred (zmu).

**Still-open known follow-ups on sync path (do NOT mark resolved):**
- **cts**: Device-side heap exhaustion on repeated same-boot syncs — did NOT trigger in ceremony but remains open for investigation.
- **zmu**: Framebuffer capture over serial — attempted WS5, reboot-looped, descoped to dedicated follow-up.
- **z5u**: sdkconfig incremental-reconfigure guard.

### M1 Device Display: Scroll Polish (2026-08-17)

**8kx (MERGED)** — Edge-triggered detail-view auto-scroll
- `reconcile_scroll_px` (pixel-range analogue of 47g's `reconcile_top_index`); persists scroll position across navigation
- Fixes the pin-to-bottom scroll defect (credential detail no longer jams at bottom when focus moves)
- 114 bhk-core tests, clippy clean, zoomed-PNG visual verification passed

### Idle Screensaver Epic: WS1+WS2 DELIVERED & HARDWARE-VALIDATED (dje, 2026-08-17)

**dje.1 (WS1, MERGED)** — Host `DisplayPower` seam + trait
- `DisplayPower{On,Off}` enum + required `set_power` method on `DisplaySurface` trait (implemented on all 6 run-mode surface impls)
- `App::mark_dirty` wired to wake flow
- `DEFAULT_IDLE_TIMEOUT` = 120 seconds
- Emulator blanks to black; firmware backlight-only (GPIO21); headless no-op
- xtensa build verified

**dje.2 (WS2, MERGED)** — Idle/wake state machine in run-loop + host acceptance
- Integrated into `run()`: `idle_timeout: Option<Duration>` (None = disabled)
- State machine: Active/Asleep states, `set_power(Off)` after idle timeout, `set_power(On) + mark_dirty + drop-first-input` on wake
- First-input-wakes-only semantics: input events do not leak to App/NavIntent while asleep
- Sync does NOT wake: sync events queued but do not trigger wake during idle
- Wired through firmware + all emulator call sites
- App/Navigator/NavIntent unchanged
- Host 155 tests green, xtensa builds, headless idle→blank→wake e2e test verified

**HARDWARE-VALIDATED (2026-08-17)** — Real T-Embed CC1101 board
- Flashed firmware to physical device and confirmed working on-device: display blanks after 120s idle, wakes and renders correctly on any encoder/button input
- Backlight-off screensaver delivered on real hardware
- Note: orchestrator-side `espflash` flash attempts failed with `connection_failed` repeatedly; flash succeeded when Andreas ran the identical command from his shell. Root cause UNVERIFIED (not a download-mode issue; sandbox theory unconfirmed since tool-side flashing has worked before). Left unexplained pending recurrence.

**dje.3 (WS3)** — Firmware ST7789 panel sleep-in — OPTIONAL, NOT STARTED
- ST7789 0x10/0x11 (Sleep In/Sleep Out) for deeper power beyond backlight-off
- Hardware-gated, depends on dje.1 foundation
- dje epic remains OPEN for WS3

### Board Hygiene (2026-08-17)

- Closed **eml.9**: Duplicate of eml.10; startup banner feature already shipped in eml.10
- Closed **5c8**: Satisfied; bhk-core now has 100+ regression tests (bead was filed when coverage existed only by absence of bugs, not by test suite)
- Flagged **2ed** stale: `AccelerationWindow::classify` root cause (encoder acceleration removal) no longer exists; to be revisited if fast-rotation (NextN) is reintroduced in future
- Unblocked **dje** from spurious `nrv` (settings) dependency; now correctly scoped to idle-timeout configuration only

---

### M0 (Platform Migration): COMPLETE (2026-08-17)

**Bead `ai-bitwarden-hw-key-8d7` (epic, CLOSED)** — all 9 workstreams W1-W9 completed and merged to main as of 2026-08-17:

**Merged Workstreams:**
- **W1**: ADRs and interface freeze recorded (five M0 decisions in `.planning/decisions/`).
- **W2**: Cargo workspace (core/firmware/emulator) with compiler-enforced platform-free bhk_core.
- **W3**: Render core on embedded-graphics (FrameBuffer565 Rgb565, Widget/Navigator, chrome regions). Two render bugs found and fixed with regression tests (W3 sub-row text overflow; c2f windowed blank-window/minifb-pump).
- **W4**: Host surfaces (MinifbSurface, HeadlessSurface, HostClock, FileStorage, WindowedInput).
- **W5**: Headless HTTP NavIntent injection + screenshot capture (verified A-B-C credential-list movement via headless agent-driven screenshot inspection).
- **W6**: T-Embed ESP32-S3 board adapter (ST7789 via mipidsi, rotary encoder, NVS).
- **W7**: Unified Platform-generic run() loop + App + drivable credential-list shell. Old simple_gui/gui engines deleted.
- **W8**: SDK feasibility spike = NO-GO on-device (ring won't link on xtensa; bitwarden-crypto not modular). Outcome: pivot to companion-app push model (decision recorded in ADR).
- **W9**: SyncSource + PushSyncSource trait implementations.

**On-Hardware Validation (COMPLETE 2026-08-17):**
- Physical T-Embed CC1101 board brought up on real hardware for the first time (merge commit ef3daf6, branch bd-ai-bitwarden-hw-key-c6e, independent code review, no blockers).
- **Display**: ST7789 bring-up completed. Fixed: mipidsi display_size must be native unrotated panel size (170x320, not logical 320x170). Passing 320x170 exceeded framebuffer (boot-loop InvalidDisplaySize). Final config: Rotation::Deg270, display_offset(35,0), ColorInversion::Inverted, NoResetPin (board has no LCD reset, uses software reset). Right-side-up, colors correct, offset correct, all hardware-verified.
- **CC1101 Pinmap**: Corrected SPI (SCLK GPIO11, MOSI GPIO9, CS GPIO41), DC GPIO16, backlight GPIO21 (plain T-Embed code drove GPIO15, which is panel POWER-ENABLE on CC1101; GPIO21 is the real backlight, was never driven = dark panel). Encoder A/B corrected to GPIO4/GPIO5 (button GPIO0).
- **Rotary Encoder**: Replaced frame-rate-polled decode (rotary-encoder-hal, 30Hz, aliased/missed EC11 transitions, erratic) with GPIO edge-interrupt quadrature decoding + software quadrature table (copied from LilyGo factory firmware). Shared ISR/poll state via Arc of atomics (reviewed sound). Fast-scroll acceleration (NextN) removed per Andreas's request (one item per detent). Direction confirmed CW=Next/down.
- **Detail-View Crash**: Opening credential detail view overflowed ESP-IDF main task stack (device-only; emulator host has huge stack, never showed). Root: legitimately deeper detail-view render call graph plus latent bug: firmware/sdkconfig.defaults had been SILENTLY DEAD since workspace split (esp-idf-sys resolves sdkconfig.defaults relative to CARGO WORKSPACE ROOT, not firmware crate dir). Fixed: moved sdkconfig.defaults to workspace root, raised CONFIG_ESP_MAIN_TASK_STACK_SIZE to 32768.
- **Demo-Seed Feature**: Added off-by-default `demo-seed` cargo feature seeding 5 placeholder VaultItems through the SyncSource path (run loop calls app.step(sync) before first render; one-shot vec gets wiped). Default build remains honest empty vault (NoSyncSource).

**Open Follow-Up Beads:**
- `ai-bitwarden-hw-key-ekd`: Build-time plain-vs-CC1101 board selection + wire CC1101 extra user button GPIO6.
- `ai-bitwarden-hw-key-dvm`: Agent-driven real-target verification via serial NavIntent injection + framebuffer capture (now folded into Phase 2).
- `ai-bitwarden-hw-key-ego`: Display refresh rate (full-frame SPI blit at 20MHz is bottleneck).
- `ai-bitwarden-hw-key-2ed`: Encoder acceleration removed/mooted; revisit with real PrevN if reintroduced.
- Backlog: `ai-bitwarden-hw-key-nrv` (runtime screen-rotation setting), `ai-bitwarden-hw-key-dje` (idle screensaver / display-off).

---

### M1.5 (Web Companion) Epic Kickoff (2026-08-12)

**Bead ai-bitwarden-hw-key-eml (epic, OPEN)** — Web companion development. Phases:

**Phase 0 (Complete, 2026-08-12):**
- SDK feasibility spike: proven Bitwarden Rust SDK (bitwarden/sdk-internal@99ffb6ef) links on macOS host in isolated nested `web-companion/` workspace
- Isolation verified: SDK dependencies (tokio, reqwest, rustls, ring, etc.) do not entangle firmware build
- No on-device blocker; Phase 1 can proceed

**Phase 1 (Complete, 2026-08-17):**
- eml.2 (merged): axum server skeleton + auth boundary (login form, bearer token, session management)
- eml.3 (merged): auth implementation (email + password + 2FA via web UI, SDK login_password)
- eml.4 (merged): vault read (SDK sync, decrypt, metadata list)
- eml.5 (merged): device transport (HttpDeviceTransport for emulator)
- eml.6 (merged): web UI (vanilla JS; login form, vault list, sync button)
- eml.7 (merged): testing (integration tests via headless emulator; verify sync end-to-end)
- eml.8 (merged): docs
- eml.10 (merged): startup banner
- eml.11 (merged): login fix (client-version header)

**Phase 2 (Queued, overlaps M2, now unblocked by hardware arrival):**
- Device firmware sync handler (BLE/USB push protocol receiver, state machine, on-device storage)
- Swap HttpDeviceTransport to BleDeviceTransport / UsbDeviceTransport at server startup
- Web UI and server logic unchanged

**Companion-Push Validation Path:**
The web companion unblocks M1's real-vault requirement without on-device SDK (proven NO-GO in M0 spike). The emulator can sync and store real credentials immediately. Device display (M1) is already complete; web companion provides the sync. M2 (Type it) uses the same push protocol. This linear path validates the portable-vault concept before Phase 2 hardware complexity.

---

### SDK Spike Closure and Sync Direction Pivot (2026-08-11)

**Spike bead `ai-bitwarden-hw-key-8d7.2` (closed)** returned a definitive NO-GO for on-device Bitwarden Rust SDK sync on ESP32-S3:
- **ring's bundled C crypto links wrong-endian on xtensa** (C/LLVM level, no application-side fix; insurmountable).
- **bitwarden-crypto unconditionally pulls reqwest/rustls/ring/mockall stack** via bitwarden-api-key-connector; no feature-gated KDF-only seam.
- Compilation made to work with workarounds (`ring`'s `less-safe-getrandom-espidf`, `opt-level=0`), but link wall is fatal.

**Decision Pivot**: Device adopts **companion-app push model** for M0-M2 validation. A trusted companion app (desktop, mobile, or Web Vault) runs the full Bitwarden SDK, authenticates, syncs, and decrypts; it then pushes credentials to the device via `PushSyncSource`. Device is a secure display + HID peripheral (no SDK, TLS, HTTP, or crypto operations).

**Deferred**: On-device first-class SDK client via private fork of Bitwarden crates (epic `ai-bitwarden-hw-key-1sg`, conditional, only revived if portable-vault validates and business case holds).

**ADRs recorded**: 
- [2026-08-11-sync-direction-companion-push.md](./decisions/2026-08-11-sync-direction-companion-push.md) (post-spike decision; resolves the deferral from sync-source-abstraction ADR)
- Updated: [2026-08-11-sync-source-abstraction.md](./decisions/2026-08-11-sync-source-abstraction.md) (added post-spike update note)

**Impact on M0-M2**: Unblocked. M1 can proceed with real vault data via companion push. No embedded-crypto risk. Companion app scope: initial CLI or simple desktop GUI for testing; full Web Vault integration deferred post-M2.

---

### M0 (Platform Migration) Architectural Foundation Summary

**Design decisions** (recorded 2026-08-11, all five ADRs accepted):

1. **Presentation Surface and Run-Mode Seam** - Platform abstraction with four injected traits (DisplaySurface, InputSource, Clock, Storage). Canonical pixel format: Rgb565 throughout the core. Headless, windowed, and real-target differ only in surface implementation.
2. **Portability Boundary and Workspace Split** - Three-layer Cargo workspace (`core` / `firmware` / `emulator`) enforcing platform separation at compile time. No platform-specific dependencies in the core; trait implementations live in platform-specific crates.
3. **Rotary Encoder Input Model and Navigation Intent** - Two-tier input abstraction: raw platform events - semantic `NavIntent` enum. Encoder mapping: rotation - Next/Prev, fast rotation - NextN (acceleration), short press - Activate, long press - Back. Headless agents inject `NavIntent` directly; app is hardware-agnostic.
4. **Sync Source Abstraction and Deferred SDK Decision** - `SyncSource` trait allows `PushSyncSource` (fallback, works now) and `SdkSyncSource` (spike research) to coexist. M0 uses push; spike (W8) runs in parallel; final choice (SDK viable or fallback) recorded in post-spike ADR.
5. **UI Framework: Retire Both Existing GUIs, Rewrite Clean** - Both `src/gui/` (dead code) and `src/simple_gui/` (architecturally incompatible with color) are deprecated. Rewrite on `embedded-graphics` + `embedded-graphics-framebuf` + `u8g2-fonts` + `mipidsi`. Salvage high-level concepts only (navigation stack, ComponentAction, FocusEvent); re-implement cleanly. Layout: fixed chrome + linear stacks, no flexbox.

Beads epic `ai-bitwarden-hw-key-8d7` created with workstreams:
- **W1 (complete)**: Record M0 ADRs and planning updates (this bead).
- **W2**: Implement platform traits and workspace split (Ruby).
- **W3**: Build new GUI framework on embedded-graphics (Fern, Ruby).
- **W4**: Implement three run modes (headless, windowed, real-target) (Tess, Ruby).
- **W5**: Port to T-Embed hardware and verify (Ruby, Tess).
- **W6-W7**: UI design (rotary encoder UX, color layout) (Uma).
- **W8 (parallel)**: Bitwarden Rust SDK feasibility spike (Ruby).
- **W9**: M0 integration and closure.

Next: W2-W7 (foundation implementation) proceed in parallel; W8 (spike) runs independently.

## Next Steps

### M1.5 Phase 2 (Device Transport: USB Serial, Real T-Embed)

**Host-side COMPLETE:** WS1, WS3a, WS4, and WS6a all merged. USB-serial vault-sync protocol proven end-to-end on the host.

**WS2 + WS3b MERGED and hardware-confirmed (2026-08-18):** real host->device vault sync verified on the T-Embed CC1101 (`SyncAck`, `synced: 1`). See the "WS2 + WS3b MERGED, Real Hardware Sync Confirmed" section above.

**Remaining:**
- **WS5** (2ox.5): Agent verify-seam over serial (`InputInject`, `remote-verify` feature) — reshaped and pending hardware smoke-test after descoping framebuffer capture to `ai-bitwarden-hw-key-zmu`; see that section above.
- **WS6b** (2ox.6): On-hardware acceptance testing, human-gated.
- **zmu**: Framebuffer capture over serial (agent screenshot verification) — deferred follow-up to WS5, not started.

### dje Screensaver Epic (Idle Timeout)

**WS1+WS2 delivered and hardware-validated.** Optional follow-up:
- **WS3** (dje.3): Firmware ST7789 panel sleep-in (0x10/0x11) for deeper power beyond backlight-off. Hardware-gated, not started.

## Blockers
None currently identified

## Notes
- **2026-08-17 M0 Closure**: On-hardware validation complete. Physical T-Embed CC1101 board brought up successfully (merge ef3daf6). All display, encoder, stack management, and feature issues fixed and merged. Epic ai-bitwarden-hw-key-8d7 closed. Phase 2 (device transport, overlaps M2) is now unblocked.
- **2026-08-11 Reconciliation**: Vision re-grounded. Old prototype (128x32 SSD1306, 3-button nav, simple_gui) is complete as historical work but treated as throwaway pending M0 green-field redesign. Roadmap updated to milestone-based structure (M0 through M4) centered on T-Embed first target and color + rotary encoder UX. Work will proceed via beads epic workflow.
- WIP.md has been migrated to this progress tracking system (2026-01-21)
- Project structure modernized with .planning and .research directories (2026-01-21)
