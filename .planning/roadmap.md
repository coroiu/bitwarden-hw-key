# Project Roadmap

High-level vision and milestones for the Bitwarden Hardware Key proof-of-concept.

**Last Updated**: 2026-08-19 (M2 CORE HARDWARE-PROVEN: BLE HID typing + autofill verified on T-Embed CC1101; gty.9 + gty.13 merged; remaining M2: gty.10/11/12; next-steps tranche: deep-sleep + vault-persistence + pairing bonding)

## Project Vision

The device is a **Bitwarden hardware companion**: a pocketable device with its own
color screen that lets you browse your Bitwarden vault and type credentials into any
machine, with no phone or trusted computer required. The framing for this is the
**"portable vault, screen included."**

**Audience & ambition:** a credible, reliable *internal demo* that could plausibly
seed real Bitwarden product thinking (between "show it to colleagues" and "aspiring
real product"). It must feel real and work in front of people. Security model and
standards-compliance are forward-looking constraints we don't design ourselves out
of, not things we harden or audit yet.

**North star, sequenced:**
1. **Portable vault** first: browse credentials and type them over USB HID and/or BLE HID.
2. **FIDO2 / passkeys** second: the same device also acts as a Bitwarden-native CTAP2 authenticator.

**Trust model:** the device is a **secure display + HID peripheral** that syncs credentials
from a **trusted companion app** (desktop, mobile, or Web Vault integration). The companion
runs the full Bitwarden Rust SDK, authenticates, syncs, and decrypts the vault; it then
pushes credentials to the device over the existing push path (HTTP on emulator, BLE/USB on
real hardware). The device performs no TLS, HTTP, SDK, or cryptographic operations (except
future HOTP/TOTP for FIDO2). This pragmatic delegation model unblocks M1–M2 with real vault
data and zero embedded-crypto risk. A future **on-device first-class client** via a private
SDK fork is the long-term vision, conditional on the portable-vault concept validating and
deferred to epic `ai-bitwarden-hw-key-1sg`.

**Hardware:** the Lilygo T-Embed (ESP32-S3, 320x170 color ST7789, rotary encoder,
8MB PSRAM) is the **first concrete target, not the final form factor.** The UI and
architecture are built to be hardware-portable so they can move to other devices later.

## Platform Reset

The prior work (128x32 mono SSD1306, 3-button nav, `simple_gui`/`gui`) grew out of
early experiments into a half-baked solution. The migration to color + rotary encoder
is the opportunity to **rethink the UI framework and wider architecture from scratch.**
Ada (architect) and Fern (fe-architect) own that decision: salvage what's reusable,
rewrite clean, or adopt an existing open-source layer. Treat the existing GUI as
throwaway unless proven worth keeping.

Carries forward regardless of the GUI reset: the credential data model and the concept
of a sync/storage layer. Demoted: the local HTTP + CBOR *push* protocol (Web Vault to
emulator) was a development mechanism; with direct server sync as the direction, it
becomes a fallback/dev aid rather than the product path.

## Milestones

### M0: Platform migration (on-hardware validation COMPLETE)

**Status (2026-08-17):** COMPLETE. All nine workstreams W1-W9 of epic `ai-bitwarden-hw-key-8d7` completed and merged to main. Full on-hardware validation complete on physical Lilygo T-Embed CC1101 board.

**Emulator Milestone (Done):**
- Green-field UI framework redesigned and implemented on embedded-graphics + u8g2-fonts.
- Three run modes formalized: headless (agent-driven, screenshot-inspected), windowed (minifb, human, no hardware), real-target (T-Embed).
- SDK feasibility spike completed: verdict is NO-GO for on-device Bitwarden Rust SDK (ring won't link on xtensa; bitwarden-crypto not modular). Decision: device uses companion-app push model for M0-M2 (see [2026-08-11-sync-direction-companion-push.md](./decisions/2026-08-11-sync-direction-companion-push.md)).
- Empty-but-real 320x170 color shell running, keyboard-drivable in windowed mode, fully agent-drivable + observable in headless mode via HTTP NavIntent injection and screenshot capture.
- Credential-list shell operational with selection navigation verified.

**On-Hardware Validation (Complete 2026-08-17):**
- T-Embed CC1101 board brought up on real hardware for the first time. ST7789 display (Rotation::Deg270, native 170x320 size, software reset, color inversion), CC1101 pinmap (SCLK/MOSI/CS GPIO11/9/41, DC GPIO16, backlight GPIO21, encoder GPIO4/5, button GPIO0), GPIO edge-interrupt quadrature decoding, detail-view stack overflow fix (sdkconfig.defaults to workspace root, stack size 32KB), demo-seed feature. All display, color, encoder, and navigation stacks hardware-verified.
- M0 epic `ai-bitwarden-hw-key-8d7` closed after validation (merge commit ef3daf6).

### M1: Vault browse (portable vault, part 1) [DEVICE DISPLAY COMPLETE]

**Device Display & Navigation (Complete, merged 2026-08-12):**
- Credential list view with selection navigation (tested via headless screenshot inspection)
- Credential detail view layout and design
- Color + rotary encoder UI fully implemented and verified
- All rendering, navigation, and input stacks merged to main

**Real Vault Sync (Via Web Companion Milestone, see below):**
- Device will receive real Bitwarden vault credentials via the companion-app push model
- Backed by companion-app push via `PushSyncSource` (real Bitwarden vault credentials)
- Companion app (web companion, desktop, mobile, or Web Vault) runs the SDK, decrypts, and pushes to device
- *Done when (device portion):* color display + detail views merged to main and verified headless (DONE)
- *Done when (full M1):* you can browse your real vault on the color device (pending web-companion sync)

### M1.5: Web Companion (sync credentials to device)

**Purpose:** Deliver real, decrypted Bitwarden vault credentials to the device for M1 display and M2 output.

**Architecture:** Local Rust server (axum + tokio) running the Bitwarden Rust SDK natively, serving a thin vanilla-JavaScript web UI over 127.0.0.1. Browser is UI only; server owns all device transport and secret handling.

**Phase 1 (COMPLETE, 2026-08-17):**
- Interactive web UI: login, view vault metadata, select items, sync to device
- Device transport: HTTP POST to emulator `/api/sync` (reuses existing push-protocol wire types)
- Real Bitwarden vault credentials synced and stored on emulator (headless or windowed)
- End-to-end tested: live Bitwarden login (with 2FA), sync of 24-item vault, device renders list and detail views with masked passwords
- Fixed: Bitwarden API client-version header requirement (eml.11)

**Phase 2 (Next, overlaps M2, unblocked as of 2026-08-17):**
- **Device transport decided**: USB-Serial-JTAG (Phase 2), TinyUSB deferred. The `esp-idf-sys#377` block and the assumed eFuse burn drove this; M3 supersedes it in part with a composite CDC + FIDO HID device. (See [2026-08-17-phase2-usb-transport-jtag-first.md](./decisions/2026-08-17-phase2-usb-transport-jtag-first.md) and [2026-12-20-m3-fido2-architecture.md](./decisions/2026-12-20-m3-fido2-architecture.md).)
- **Wire protocol decided**: device-link crate (binary framing, 11-message multiplex for sync/verify/logs, CBOR payloads reusing push_protocol types). (See [2026-08-17-device-link-serial-framing-protocol.md](./decisions/2026-08-17-device-link-serial-framing-protocol.md).)
- Firmware gains a sync handler (device-link message receiver, state machine, on-device storage)
- Web UI and server logic unchanged
- **M2 Implication (resolved)**: M2 chose BLE HID for typing, partly because USB HID was then believed to need an irreversible eFuse burn. Research for M3 says software can select the USB PHY without an eFuse; not yet proven on hardware (spike `ai-bitwarden-hw-key-qqo.7`).

**Security Posture (Accepted PoC):**
- Bind server to 127.0.0.1 only
- Per-request bearer token validation
- Master password never persisted; decrypted vault never sent to browser
- Decrypted secret flows server -> device during sync; plaintext on-device (M4 hardening territory)
- Zeroize on lock/logout

**Done when (Phase 1):** COMPLETE. Web UI + SDK integration + emulator sync verified against real Bitwarden vault.

**Done when (Phase 2):** Device transport in place and tested on T-Embed with M2 work.

**Phase 2 status (2026-08-18, CORE GOAL ACHIEVED):**

All workstreams delivering the core goal are MERGED and hardware-confirmed on the physical T-Embed CC1101:
- **WS2** (2ox.2, MERGED): Firmware USB-Serial-JTAG byte driver + framed console reroute. Byte round-trip and flash/monitor coexistence verified on real hardware.
- **WS3b** (2ox.3, MERGED): Device RX thread + `SerialSyncReceiver`/`SerialSyncSource` wired into the run loop. Real host->device vault sync verified: device receives `SyncAck` with `synced: 1` and persists credentials.
- **WS5** (2ox.5, MERGED, RESHAPED): Agent verify-seam over serial. `InputInject` half (agent-driven NavIntent injection) + write/logger safety fixes KEPT. `FramebufferRequest` path descoped to follow-up bead `ai-bitwarden-hw-key-zmu` after a reboot-loop on real hardware (root: unbounded mutex write timeout + default TX ring buffer too small). All feature combos (default/demo-seed/usb-link-echo/remote-verify) build clean.
- **Home-Menu IA** (mwg, MERGED): Credential list view now nested under a top-level Home menu root showing vault + credential count. Icons without background (shield, Bluetooth, cog) integrated. Full round-trip tested on hardware.
- **Crash Fix** (17r, MERGED): Stack overflow on vigorous rotary-encoder spins fixed by forcing clean esp-idf-sys reconfigure (sdkconfig.defaults incremental-build trap; see CLAUDE.md operational notes).
- **1u9** (Real Vault Sync Payoff, MERGED): True end-to-end verification on physical board. Tested with 1, 30, 40, 60 real vault credentials. Three real-hardware bugs fixed: host incorrectly masking SyncNack as timeout, host/device incompatible 10s timeout race (host widened to 20s), multi-chunk byte loss due to 256-byte RX buffer overflow (raised to 4096, pacing added).

**WS6b (2ox.6, CLOSED)** — On-hardware acceptance testing COMPLETE. All 7 runbook steps PASSED on physical T-Embed CC1101 (orchestrator + Andreas ceremony, 2026-08-18). Full details at `docs/ws6b-hardware-acceptance-runbook.md` and `.planning/progress.md`.

**Phase 2 Follow-up Beads (not blockers, track separately):**
- **7ta**: Web-companion device dropdown UX — filter/label serial nodes to data channel.
- **cts**: Device-side heap fragmentation across repeated syncs — did not trigger in ceremony, remains open.
- **zmu**: Framebuffer capture over serial — deferred after WS5 reboot-loop.
- **z5u**: Build guard for sdkconfig incremental-reconfigure trap.
- **ego**: Display refresh bottleneck (SPI blit is critical path).
- **dvm**: Real-target verification completion (partial; injection done, capture deferred).

**M1.5 Phase 2 VERDICT: COMPLETE & ACCEPTED.** The portable-vault core (browse + sync credentials to device over a real transport) is now **complete, on-hardware accepted, and production-ready for a PoC demo.** Epic `ai-bitwarden-hw-key-2ox` closed. Phase 2 unblocks M2 (keyboard output) and M3 (FIDO2) with high confidence in the transport and storage foundation. Next: M2 (Type it) using BLE HID per accepted ADR.

**Decision**: [2026-08-12-web-companion-local-server.md](./decisions/2026-08-12-web-companion-local-server.md)

### M2: Type it (portable vault payoff) [CORE PROVEN ON HARDWARE]

**Status (2026-08-19): CORE COMPLETE & ON-HARDWARE VERIFIED.**
- **BLE HID typing** (PROVEN 2026-08-19): Real credential typed over BLE onto a Mac text field from the physical T-Embed CC1101. Merged: gty.9 (real `BLEHIDDevice` actuator + typing worker + PSRAM enablement). Hardware lesson: BLE overran internal DRAM; fixed via 8MB octal PSRAM routing + custom 3M partition table.
- **Autofill action** (PROVEN 2026-08-19): Default-focused button emits atomic `Sequence([Type(username), Tab, Type(password)])`. Verified on hardware. Merged: gty.13 (detail-page UX redesign + new menu.rs component).

**Architecture & Transport (DECIDED 2026-08-17):**
- **Credential output over BLE HID** (DECIDED). Original rationale: USB HID was believed to require TinyUSB and an irreversible USB_PHY_SEL eFuse burn (see [2026-08-17-phase2-usb-transport-jtag-first.md](./decisions/2026-08-17-phase2-usb-transport-jtag-first.md)), which BLE HID avoids. **Amended 2026-12-20:** typing now also goes over a USB HID keyboard interface; one rule in core picks USB when mounted, else BLE (see [2026-12-20-usb-hid-keyboard.md](./decisions/2026-12-20-usb-hid-keyboard.md), bead `z6u`). Original: typing stays on BLE HID. The eFuse premise is superseded by a software PHY switch, not yet proven on hardware (spike `ai-bitwarden-hw-key-qqo.7`), and M3 moves vault sync to the CDC interface of a composite USB device, with USB-Serial-JTAG kept as the safe mode (see [2026-12-20-m3-fido2-architecture.md](./decisions/2026-12-20-m3-fido2-architecture.md)).
- **Pairing and bonding** are part of M2 (hard prerequisite for typing to work end-to-end). Basic unhardened pairing and NimBLE LTK persistence via NVS are in-scope. Only hardening (flash-encrypted bond store, polished reconnection UX, security audit) is deferred to M4. See [2026-08-18-m2-ble-hid-output-seam.md](./decisions/2026-08-18-m2-ble-hid-output-seam.md).
- Companion app continues to push fresh vault data as needed.
- Desktop simulation of typing for the emulated run modes.

**Remaining M2 Work (Hardware-Gated):**
- **gty.10**: Pairing/bonding + LTK persistence + mark-active device + GAP device-name fix (shows "nimble", cosmetic fix).
- **gty.11**: iOS RPA + cross-platform "type into a real login form" acceptance. Includes agent-automation investigation.
- **gty.12** (P3): Optional serial verify-echo.

**Known Parked (Future):**
- **gty.14 (Parked)**: US-keyboard-layout-only limitation. Layout-selection multi-table is the documented future path. US is sufficient for PoC.
- **Agent-automation investigation**: Agent inject-nav did not drive Type action on hardware (manual encoder nav works); flag for gty.11.

**M2 Definition:** *Done when:* unlock, browse, type a credential (via Autofill or per-field Type) into a real login form, end to end. This is the core demo. Remaining items refine the experience (pairing UX, multi-device, cross-platform testing).

### M2.5: Priority Hardening Sequence (Gates M3)

**Ordered (Andreas 2026-08-19):**

1. **Deep Sleep Power Management** (bead `ai-bitwarden-hw-key-194`, Ada designing)
   - Settings toggle to enable/disable; screensaver toggle drives the setting; auto-disable on USB power.
   - Couples with idle-screensaver epic `dje` (WS1+WS2 merged, WS3 pending).
   - Extends battery life; PoC-critical for untethered demos.

2. **BLE Paired-Device Persistence & Mark-Active** (gty.10)
   - Store LTK and paired-device set via NVS; mark one device as active for typing.
   - Basic bonding UX (on-screen passkey during pairing).
   - Hard prerequisite for functional multi-device support.

3. **Vault-Item Persistence & Settings "Clear All"** (bead `ai-bitwarden-hw-key-dh9`, Ada scoping)
   - Persist decrypted vault items across reboot; add Settings view with "clear all" option.
   - **SECURITY DECISION PENDING (Andreas):** Current trust model = RAM-only, zeroize on lock. Persisting at rest changes the model. Options: plaintext NVS, HW-encrypted NVS (AES OTP-burned), PIN-encrypted. Lean toward at least HW-encrypted NVS as the minimum bar for a demo. Ada to scope all three; Andreas to decide.
   - Essential for untethered demo flow (device retains vault without re-sync).

**Unblocks M3** once this sequence completes.

### M3: FIDO2 / passkeys (second capability)
- CTAP2 over USB (composite CDC + FIDO HID) and NFC (PN532). No BLE FIDO.
- User verification is an encoder press plus an on-device PIN.
- Passkeys are both device-created and vault-sourced (synced from Bitwarden, read-only on the device). No write-back to the vault.
- **Status (2026-12-20): IN PROGRESS.** The no-eFuse USB PHY switch is proven (`qqo.7`); composite USB is the default build; USB FIDO passes the hardware harness (18/18) and registers and signs in on Mac Chrome. NFC works through NFC mode on the extra button (one tap, PIN, 60 s) on a second Android phone, but is not yet a default feature (`qqo.35`, waits for the user's test). Open: `qqo.31`, `.34`, `.36`, `.38`, `f8w`, `oyd`; USB HID keyboard typing is `z6u`. See `docs/fido-hardware-runbook.md`.
- *Done when:* register and authenticate with a passkey on a test site (met over USB; NFC acceptance pending).
- **Decision**: [2026-12-20-m3-fido2-architecture.md](./decisions/2026-12-20-m3-fido2-architecture.md)

### M4: Security & product-readiness (forward-looking)
- Encryption at rest, auto-lock, session-key unlock optimization, pairing/bonding hardening (flash-encrypted bond store, polished reconnection UX, security audit).
- Basic pairing and bonding functionality is delivered in M2; this milestone hardens and audits those systems. Not audited now; the goal is to not design these out.

## Open Questions & Risks

### Gating (M0)
1. **Bitwarden Rust SDK on ESP32-S3 (feasibility spike).** [RESOLVED = NO-GO]
   - **Verdict**: SDK is infeasible on xtensa. ring's bundled C crypto links wrong-endian (C/LLVM level, no app-side fix); bitwarden-crypto unconditionally pulls full reqwest/rustls/ring/mockall stack via bitwarden-api-key-connector (no 'just KDF' seam).
   - **Outcome**: Device uses `PushSyncSource` (companion-app push) for M0–M2. Companion runs the SDK on a capable platform (desktop/mobile/Web Vault).
   - **Future direction**: On-device first-class SDK client via private fork deferred to epic `ai-bitwarden-hw-key-1sg` (conditional, only revived if portable-vault validates).
   - **Decision**: [2026-08-11-sync-direction-companion-push.md](./decisions/2026-08-11-sync-direction-companion-push.md) (post-spike ADR). Related: [2026-08-11-sync-source-abstraction.md](./decisions/2026-08-11-sync-source-abstraction.md) (deferred the choice; this ADR resolves it).

2. **UI framework: reuse vs rewrite vs OSS.** [RESOLVED]
   - **Decision**: [2026-08-11-ui-framework-reuse-vs-rewrite.md](./decisions/2026-08-11-ui-framework-reuse-vs-rewrite.md)
   - **Verdict**: Retire both existing GUIs (`src/gui/` dead code, `src/simple_gui/` architecturally incompatible with color). Rewrite clean on `embedded-graphics` + `embedded-graphics-framebuf` + `u8g2-fonts` + `mipidsi`. Salvage concepts (navigation stack, ComponentAction, FocusEvent) only; re-implement cleanly. Layout: fixed chrome + linear stacks, no flexbox.

3. **Portability boundary: abstraction without over-engineering.** [RESOLVED]
   - **Decision**: [2026-08-11-portability-boundary-and-workspace-split.md](./decisions/2026-08-11-portability-boundary-and-workspace-split.md)
   - **Verdict**: Three-layer Cargo workspace (`core` / `firmware` / `emulator`) with compiler-enforced boundaries. Platform traits (DisplaySurface, InputSource, Clock, Storage) defined in `core`; implementations in platform-specific crates. No custom HAL re-abstraction; use esp-idf-hal and ecosystem drivers directly.

### For M1–M2
4. **Companion app (sync and credential push).** The companion app (desktop, mobile, or Web Vault integration) is the trust anchor: it runs the Bitwarden SDK, authenticates, syncs the vault, decrypts credentials, and pushes them to the device over the push path. Scope: initial companion implementation (CLI or simple desktop GUI for testing); full Web Vault integration may be deferred post-M2. **This is now the primary sync mechanism** (previously listed as "Later" and conditional; promoted by spike outcome).
5. **FIDO2 UX** on color + encoder: PIN entry, user verification, multi-credential
   disambiguation. The new input model changes the design space.
6. **Large vaults** (500+): browsing/search performance on-device.

## Related Decisions

ADRs in `.planning/decisions/` implementing M0 architecture:

### M0 Foundation (all Accepted as of 2026-08-11)
- **[2026-08-11 Presentation Surface and Run-Mode Seam](./decisions/2026-08-11-presentation-surface-run-mode-seam.md)**: Platform abstraction with four injected traits; Rgb565 canonical format; shared framebuffer across three modes.
- **[2026-08-11 Portability Boundary and Workspace Split](./decisions/2026-08-11-portability-boundary-and-workspace-split.md)**: Three-layer Cargo workspace (core/firmware/emulator); compiler-enforced boundary; no custom HAL re-abstraction.
- **[2026-08-11 Rotary Encoder Input Model and Navigation Intent](./decisions/2026-08-11-rotary-encoder-input-model.md)**: Semantic `NavIntent` abstraction; encoder mapping; headless input injection.
- **[2026-08-11 Sync Source Abstraction and Deferred SDK Decision](./decisions/2026-08-11-sync-source-abstraction.md)**: `SyncSource` trait decouples app from sync provider; M0 uses fallback push; spike (W8) decides SDK viability.
- **[2026-08-11 UI Framework: Retire Both Existing GUIs, Rewrite Clean](./decisions/2026-08-11-ui-framework-reuse-vs-rewrite.md)**: Deprecate `src/gui/` and `src/simple_gui/`; rewrite on embedded-graphics; retain concepts only.
- **[2026-08-11 Three Run Modes for Agent-Testable Development](./decisions/2026-08-11-three-mode-testability.md)** (Accepted): Formalized via the five decisions above.

### Prior Decisions (still relevant)
- **[2026-01-22 Keyboard Emulation First](./decisions/2026-01-22-keyboard-emulation-first.md)** (Accepted): still valid as sequencing (vault before FIDO2); transport now includes USB HID.
- **[2026-01-22 Emulator HTTP Protocol](./decisions/2026-01-22-emulator-http-protocol.md)** (Superseded): demoted to a dev/fallback push mechanism (now `PushSyncSource`), not the product sync path.
- **[2026-01-21 Focus Management System](./decisions/2026-01-21-focus-management-system.md)** (Accepted*): high-level design (FocusEvent, opt-in focusability, auto-scroll) retained; transport layer superseded by NavIntent.
- **[2026-01-21 Desktop Emulation for Rapid Development](./decisions/2026-01-21-desktop-emulation.md)** (Accepted): still valid; emulator is one of three run modes.

## Notes
- Proof-of-concept focused on **validation**, not perfection.
- FIDO2 (M3) is gated on the portable-vault experience (M1-M2) proving the hardware UX.
- Update this roadmap when direction or priority changes; record hard-to-reverse choices as ADRs.
