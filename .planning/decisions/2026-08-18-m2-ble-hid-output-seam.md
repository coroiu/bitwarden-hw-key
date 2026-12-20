# M2 BLE HID Output Seam and NimBLE Integration

**Status**: Accepted (amended 2026-12-20: typing is no longer BLE-only, see [2026-12-20-usb-hid-keyboard.md](./2026-12-20-usb-hid-keyboard.md))
**Date**: 2026-08-18
**Milestone**: M2 (Type it)

## Context

M2 (Type it) makes the T-Embed act as a BLE HID keyboard that types the currently-selected credential field into a paired host. The transport (BLE HID) was already decided by [2026-08-17-phase2-usb-transport-jtag-first.md](./2026-08-17-phase2-usb-transport-jtag-first.md) (TinyUSB blocked by esp-idf-sys#377; USB HID needs the irreversible USB_PHY_SEL eFuse burn). What this ADR decides is the load-bearing seam shape across core/firmware/emulator and the NimBLE integration approach, because three crates will build against it and it is hard to change later.

## Decision

### 1. Output Seam: Fifth Platform Capability

Add a fifth Platform capability:

```rust
trait KeyboardOutput {
    fn type_text(&mut self, request: OutputRequest) -> bool; // non-blocking enqueue
    fn link_state(&self) -> HidLinkState;
}

enum HidLinkState {
    Unavailable,      // BLE not supported
    Disconnected,     // BLE ready, not paired/connected
    Pairing,          // Pairing in progress
    Connected,        // Paired and connected
}

pub struct OutputRequest {
    pub body: OutputRequestBody,
}

pub enum OutputRequestBody {
    TypeText(String),
}
```

Firmware impl: BLE HID via esp32-nimble.
Emulator impl: a capturing sink (redacting by default; test-only exact-bytes capture available for headless e2e).

### 2. Trigger via Existing Input Model

Activate on a detail-view field pushes a small action-menu Screen:
- Rows: Reveal / Type username / Type password
- Safe row default-focused
- No new NavIntent
- This retires the current password press=reveal binding (reveal moves into the menu)

### 3. Bond/LTK Persistence

Use NimBLE's built-in NVS store (`CONFIG_BT_NIMBLE_NVS_PERSIST=y`), NOT a hand-rolled Storage namespace.

### 4. Concurrency Model

BLE typing and USB-Serial-JTAG sync run concurrently (non-modal) as independent FreeRTOS tasks/peripherals.

### 5. Keymap

- Pure host-tested hid-keymap crate (no bhk-core, no esp-idf)
- US-ASCII printable for the PoC
- Unmappable chars dropped with logged warning

### 6. Core Trait Surface Change

The `bhk_core::Platform` trait gains a 5th associated type (`Keyboard`/`Output`) touching every Platform impl:
- `HostPlatform`
- `T-Embed` board platform
- `run.rs` stub platforms

This is mechanical/additive but explicitly a trait-surface change.

## Rationale

- **Seam preservation**: Preserves the three-run-mode contract (headless / windowed / real-target) and the platform-free core.
- **Pattern reuse**: Reuses the proven serial-sync worker-task pattern for independent transports.
- **Peripheral independence**: Exploits BLE's independent-peripheral advantage over TinyUSB (no shared USB PHY conflict with existing USB-Serial-JTAG sync).
- **Bond store**: Avoids duplicating NimBLE bond-store logic; exploits its built-in NVS persistence.
- **Input model**: Keeps the encoder input vocabulary frozen; avoids a new gesture/NavIntent.
- **Testability**: Keymap is host-testable (US-ASCII printable rules + unmappable-char drops). Core layout-agnostic. Emulator capturing sink at `GET /api/typed` gives headless an exact-string assertion point (the M2 analog of `/api/screenshot` sync verification).

## Alternatives Considered (Rejected)

1. **Firmware calls BLE directly from the detail-view path** — Breaks the core/emulator seam; forces BLE knowledge into business logic.

2. **Hand-rolled LTK persistence via Storage** — Duplicates NimBLE's well-tested persistence; easy to get subtly wrong. NimBLE's NVS store is the right layer.

3. **Blocking type_text in run loop** — Stalls the render loop for the full type duration (~300-450ms); unresponsive UI. Non-blocking enqueue is safer.

4. **Modal typing xor sync** — No shared peripheral conflict requires it. Both transports can run independently.

5. **New NavIntent/gesture for type** — Unnecessary given the action menu. Would touch the frozen input model unnecessarily.

6. **Pass output as a separate run() param like SyncSource** — Output is a device capability, not data provenance. Belongs in Platform trait like InputSource and DisplaySurface.

## Consequences

### Positive

- Clean mode-agnostic seam; emulator/firmware decoupling preserved.
- Host-testable keymap + seam + headless e2e.
- Responsive render loop (non-blocking enqueue).
- Durable independent transports (USB-Serial-JTAG for sync, BLE for typing).

### Negative / Risks (Spike-Gated on Bead gty.3)

- **Flash/partition budget**: May force a custom partition CSV if BLE + full NimBLE stack + PSRAM + credentials exceeds default layout.
- **NimBLE persistence unverified**: NimBLE-from-Rust bond persistence is architecturally right but UNVERIFIED with esp32-nimble. Spike must confirm pairing + bonding actually persists and resumes correctly.
- **Stack depth**: NimBLE host-task likely needs bumping beyond default.
- **sdkconfig cleanliness**: sdkconfig deltas must live at workspace root and require a clean esp-idf-sys reconfigure + sdkconfig.h verification before flashing (see CLAUDE.md incremental-reconfigure trap).

### Milestone Consequence

Basic (unhardened) pairing + bonding is pulled onto M2's critical path (not M4). Only hardening (flash-encrypted bond store, polished reconnection UX, security audit) stays M4. See roadmap clarification.

### Plaintext Lifetime

- OutputRequest carries a decrypted field (core -> sink).
- Read at emit time; drop promptly.
- Do not derive a Debug that prints contents.
- Windowed sink redacts by default.
- Headless capture buffer is exact-bytes but test-only, in-memory, localhost.

## References

- [2026-08-17-phase2-usb-transport-jtag-first.md](./2026-08-17-phase2-usb-transport-jtag-first.md) — Why BLE HID over TinyUSB for M2.
- [2026-08-11-presentation-surface-run-mode-seam.md](./2026-08-11-presentation-surface-run-mode-seam.md) — Platform trait pattern; applies to output as well.
- [2026-08-11-portability-boundary-and-workspace-split.md](./2026-08-11-portability-boundary-and-workspace-split.md) — Workspace/crate boundaries; output seam respects these.
