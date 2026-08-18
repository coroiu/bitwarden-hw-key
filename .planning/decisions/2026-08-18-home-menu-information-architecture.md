# Home Menu Information Architecture: Introducing Top-Level Menu Root

**Date**: 2026-08-18
**Status**: Accepted

## Context

The device is growing beyond a single vault-browsing capability. Phase 2 introduces two distinct transport channels: USB-Serial-JTAG for vault sync and BLE HID for keyboard typing (see `2026-08-17-phase2-usb-transport-jtag-first.md`). This requires new app entry points: device pairing (BLE, deferred to M2/M4) and settings management (display rotation, screensaver timeout—see related beads nrv and dje). A vault-list-as-root information architecture does not scale to multiple capabilities; users need clear wayfinding to discover and access these features.

Andreas raised this design gap on 2026-08-18 during a design session with Fern (fe-architect) and Uma (ux-designer).

## Decision

**Introduce a top-level Home menu as the app root.** The Vault nests one level beneath (item 1, with default focus). Pair Device and Settings appear as stubbed menu items now; their real screens will be swapped in later.

### Structural Approach

- **Home is one more Screen at the bottom of the existing Navigator screen-stack** (navigator.rs). No new navigation mechanism is introduced.
- **Detail views already nest under Vault** via `Action::PushView` and pop on long-press Back (proven at app.rs:363). This pattern is reused for Settings subscreens.
- **App::new roots the Navigator at `home_screen(store)` instead of `credential_list_screen(store)`**; stack depth grows from 2 to 3.
- **Stubbed items are REAL placeholder screens pushed via PushView**, not disabled/greyed-out rows. Swapping in a real screen later is a one-line builder change.

### Implementation Seams

Two implementation requirements (to avoid hacks):

1. **Index-keyed activation on VerticalList**: Currently VerticalList matches item labels to trigger actions. Menu items need index-based activation instead. Add `on_activate_index(usize)` callback and pass the index rather than matching strings.
2. **Shared MessageView widget**: Currently `render_message` is `pub(crate)` in `credential_list_view.rs` (copy-paste risk). Promote it to a proper `MessageView` widget for reuse across menu screens.

### User Interaction

- **Input**: No new `NavIntent` variants needed. Rotate (Encoder CW/CCW) = Next/Prev, short press = Activate (push), long press = Back (pop). Root Back (on Home) is a no-op.
- **Visual**: Vault item shows a live sublabel (e.g., "42 credentials" or sync state). The vault-list hint bar must be updated to teach the Back gesture (it previously did not, which was only acceptable while Vault was root).
- **Icons**: Shield (vault), wireless (pair), cog (settings) preferred; letter-chip fallback if art is unavailable.

## Rationale

- **Reuses existing stack/list/focus machinery**: Low risk, small diff. No new navigation abstraction or focus-skip special cases.
- **Keeps Vault one press away**: Vault remains the default-focused item. Users habitually opening the device go straight to vault browsing with near-zero friction.
- **Makes product direction visible to stakeholders**: For internal demos and user testing, the Home menu visibly signals that the device is more than a vault browser. Settings and pairing entry points are on-screen, not hidden in code.
- **Additive stubbing model**: Real screens drop in without reshaping the shell. The architecture is extensible without rework.

## Alternatives Considered

1. **Keep Vault as root, add features as sibling modes (e.g., top-level toggle).**
   - **Pros**: No new screen depth; Vault remains front and center.
   - **Cons**: No clear wayfinding; users won't discover Settings or Pairing; adding more features creates navigation chaos (toggle becomes a cluster). Doesn't scale.
   - **Verdict**: Rejected. IA must grow cleanly.

2. **Use disabled/greyed-out stub rows in the menu (no actual push).**
   - **Pros**: Rows appear in the menu, hinting at coming features.
   - **Cons**: Pressing them does nothing; focus must skip over them (special case in focus logic). Feels broken. UX is poor.
   - **Verdict**: Rejected. Prefer real stub screens.

3. **Auto-enter Vault on boot (Home root but jump immediately).**
   - **Pros**: Gives most of the speed benefit of Vault-as-root without losing the architectural cleanliness.
   - **Cons**: Defeats the purpose of Home as a discoverable root; Settings and Pairing are invisible on boot. Users see them only if they navigate Back from Vault.
   - **Verdict**: Rejected (but Vault-as-default-focus gives 80% of the speed benefit with full wayfinding).

## Consequences

### Positive
- **Clean, extensible IA**: Home is a clear entry point. New features (Crypto, Lock, etc.) add menu rows without touching the stack or focus model.
- **Settings and Pairing entry points ready**: Stubs are on-device, visible, waiting for implementation. Designers and implementers both see the structure.
- **Uniform back-stack model at all depths**: No special cases. Any screen's long-press Back returns to its parent. Predictable and consistent.

### Negative / Implementation Notes
- **Long-press Back in Vault returns to Home** (previously a root no-op): This is intentional and correct, but it changes user behavior. Vault is no longer the root, so navigating Back from Vault should surface Home. This must NOT be read as a regression in the release notes or testing checklist. Document this as the intended IA, not a bug fix.
- **Re-entering Vault rebuilds it fresh**: The vault screen's state (selection, scroll position) resets when you re-enter it. This is acceptable for Phase 2 (Vault lists are small); a stateful Vault with remembered scroll position is a future optimization, not a blocker.

## Forward Guidance

**Critical implementation detail for the next decision (Settings):**

Settings must be modeled as a **menu-of-sub-screens**, where each control (e.g., rotation, screensaver timeout) lives in its own single-widget screen. This sidesteps the limitation flagged at navigator.rs:88-124 (Navigator::dispatch cannot handle multiple widgets on the same screen). If multiple live controls ever share one Settings screen in the future, the input dispatch mechanism must add a 'consumed' signal to `Widget::on_intent` first—scope creep not intended now.

Also: `NavIntent::PrevN` is defined in the 2026-08-11-rotary-encoder-input-model.md amendment but missing from the actual NavIntent enum (relates to bead 2ed). This is a separate cleanup, not part of this Home-menu work, but must be completed before any reverse-acceleration feature is tested.

## Related Decisions

- [2026-08-11-rotary-encoder-input-model.md](2026-08-11-rotary-encoder-input-model.md): The input abstraction and NavIntent that drive menu navigation.
- [2026-08-17-phase2-usb-transport-jtag-first.md](2026-08-17-phase2-usb-transport-jtag-first.md): Context on the two Phase 2 transports motivating distinct feature entry points (vault sync via USB, typing/pairing via BLE).

## References

- **Owners**: Andreas (decision-maker), Fern (fe-architect), Uma (ux-designer), Ruby (rust-embedded-supervisor)
- **Implementation bead**: `ai-bitwarden-hw-key-mwg` (Home menu MVP)
- **Related beads**: nrv (display rotation settings), dje (screensaver idle/wake state machine)
- **Design session**: 2026-08-18, Fern + Uma
