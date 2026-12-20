# WS6b on-hardware acceptance runbook

**Bead:** `ai-bitwarden-hw-key-2ox.6` (WS6b, child of epic `ai-bitwarden-hw-key-2ox`,
M1.5 Phase 2: USB-serial vault sync to the real T-Embed CC1101 + agent
verify-seam).

**Purpose:** the one remaining acceptance gate for Phase 2 that needs the
physical board + Andreas. All product code is already merged to `main`;
nothing here changes code. Run this after host-side preconditions have
passed (see "Host preconditions" below, already verified as part of this
bead — see the bead's comments for the exact commands/output).

**Who runs this:** Andreas, with the orchestrator narrating steps. Requires
the physical Lilygo T-Embed CC1101 connected over USB.

**Out of scope:** framebuffer/screenshot capture over the serial link is
DEFERRED (bead `ai-bitwarden-hw-key-zmu`) — the on-device `FramebufferRequest`
handler reboot-looped a real T-Embed and is now a safe no-op. Step 7 only
proves that no-op is fail-safe; it does not capture a PNG. The "did the
screen actually render correctly" question is answered by human visual
acceptance in steps 5–6 instead.

**The stored vault is not used.** A `remote-verify` build never reads or
writes the stored vault: it boots with an empty list, a synced vault lives in
RAM until the next reset or crash, and the stored one is untouched. It shows the
test banner on every screen, keeps device passkeys in the `fido-test`
namespace and accepts `devctl fido-decision`. This runbook therefore cannot
check that a vault survives a reboot; use a default build for that.

---

## Host preconditions (already verified, do not re-run unless something changed)

These were verified from a fresh worktree off `main` (commit `1c567a8`) before
writing this runbook:

1. `. $HOME/export-esp.sh && cargo build -p firmware --features remote-verify`
   → clean build, 0 warnings.
2. `cargo build -p emulator --bin remote_verify_cli --target aarch64-apple-darwin`
   → clean build.
3. `cd web-companion && cargo test --target aarch64-apple-darwin` → 68 passed /
   0 failed / 2 ignored (network-call and real-hardware tests, correctly
   gated), plus `tests/serial_sync_e2e.rs`: 2 passed / 0 failed.
4. `cargo test -p serial-sync-core -p serial-sync -p device-link --target aarch64-apple-darwin`
   → 30 + 2 + 3 + 18 passed, 0 failed across the four suites.

If any of these fail when re-run, STOP — do not proceed to hardware; the
regression is a code problem, not a hardware ceremony problem.

---

## Step 0 — Pre-flash reconfigure sanity (sdkconfig incremental-reconfigure trap)

Even with `sdkconfig.defaults` correct at the workspace root, an
already-populated `target/` can keep a STALE generated `sdkconfig.h` across a
`sdkconfig.defaults` content change (confirmed 2026-08-18, bead `17r` — see
`CLAUDE.md`). Force a genuine reconfigure and verify it before trusting any
flash:

```bash
cd /Users/andreas/code/playground/ai-bitwarden-hw-key
. $HOME/export-esp.sh
cargo clean -p esp-idf-sys
cargo build -p firmware --features remote-verify
```

**PASS criterion:** after the build, inspect the generated header:

```bash
grep MAIN_TASK_STACK_SIZE target/xtensa-esp32s3-espidf/debug/build/esp-idf-sys-*/out/build/config/sdkconfig.h
```

Must show `#define CONFIG_ESP_MAIN_TASK_STACK_SIZE 32768` (not `3584` or any
other stale value). Do NOT proceed to flashing until this shows 32768 — a
stale 3.5KB stack previously overflowed on real hardware during the
detail-view render path.

---

## Step 1 — Flash firmware with the verify-seam feature

```bash
cd /Users/andreas/code/playground/ai-bitwarden-hw-key
. $HOME/export-esp.sh
cargo run -p firmware --features remote-verify
```

This builds and then invokes the configured runner (`espflash flash
--monitor`, per the workspace `.cargo/config.toml`), which flashes and opens
a serial monitor. `remote-verify` is the exact feature name (verified against
`firmware/Cargo.toml`); do NOT combine it with `demo-seed` or
`usb-link-echo` — a real-vault acceptance run needs an empty list until
web-companion pushes real credentials, and the firmware build artifact
path is shared across feature combos (a build with a different feature set
silently overwrites the same binary — see `CLAUDE.md`), so double-check you
flashed the `remote-verify`-only build if you rebuilt anything else in
between.

**PASS criterion:** `espflash` reports "Flashing has completed!" (build
success is necessary but not sufficient — see boot caveats below for what
happens next).

---

## Step 2 — Boot caveats (read before touching the board)

- **GPIO0 is BOTH the BOOT strap AND the rotary-encoder button.** If the
  encoder button is pressed/held at reset, the chip boots into ROM download
  mode (`boot:0x0 (DOWNLOAD)`, "waiting for download") instead of running the
  app. Keep the encoder button unpressed through any reset.
- **Over USB-Serial-JTAG (no real USB-UART DTR/RTS bridge), espflash's
  post-flash auto-reset often lands back in download mode**, not the running
  app, even though the flash itself succeeded. If the monitor shows no app
  output after "Flashing has completed!", tap the physical **RESET** button
  (with GPIO0 not pressed) to boot into the app.
- **The board has an on-board battery**, so unplugging USB does NOT
  power-cycle it. Recover a wedged/looping board with the **RESET button**,
  never a USB unplug.
- If the device is stuck in a reboot loop (e.g. from a bad build in a prior
  session), you may need a manual BOOT+RESET into download mode to reflash
  before retrying Step 1.

**PASS criterion for this step:** the serial monitor shows normal app boot
log lines (not "waiting for download", not a repeating crash/reboot
backtrace) and the physical display lights up showing the app's idle/empty
state.

---

## Step 3 — Find the port and ping the device

macOS port discovery:

```bash
ls /dev/cu.usbmodem*
```

Pick the path it prints (there should be exactly one for the T-Embed; if
several appear, unplug/replug to identify which one changes).

```bash
cd /Users/andreas/code/playground/ai-bitwarden-hw-key
cargo run -p emulator --bin remote_verify_cli --target aarch64-apple-darwin -- <port> ping
```

(Or run the already-built binary directly:
`target/aarch64-apple-darwin/debug/remote_verify_cli <port> ping`.)

**PASS criterion:** prints `Pong: <name> fw=<version> panel=320x170` within
the 10s timeout.

**If it fails:** timeout usually means the device isn't actually running the
app (see Step 2's boot caveats — try RESET) or the wrong port was picked
(close the espflash monitor session first; only one process can hold the
port). If it fails consistently with the app confirmed booted, that's a new
regression in the verify-seam itself — file a fresh bead (don't reopen a
closed one), linked to `2ox.6` for traceability.

---

## Step 4 — Sync smoke test (throwaway credential regression check)

```bash
cargo run -p emulator --bin remote_verify_cli --target aarch64-apple-darwin -- <port> sync-smoke-test
```

**PASS criterion:** prints `SyncAck: status=<...> synced=true total_bytes=<n>`.

**If it fails:** a `SyncNack` or timeout here on a **fresh boot** (first sync
since flashing/reset) is a real regression in the WS2/WS3b sync path —
investigate before continuing. If this single-credential smoke test succeeds
but a LATER, larger real-vault sync in Step 5 fails or the device reboots
unexpectedly, that matches the known heap-exhaustion issue tracked in bead
`ai-bitwarden-hw-key-cts` (repeated/larger syncs within the same boot session
can exhaust heap and crash+auto-reboot) — not a new bug, note it happened and
move on; the device recovers on its own after the reboot, with an empty vault,
so sync again.

---

## Step 5 — Real vault sync from web-companion

Reset the device first (Step 2's RESET) so Step 4's throwaway credential
is dropped, then boot fresh for the real-vault run. Do not reset between this
step and Step 6: the synced vault is in RAM only.

In one terminal:

```bash
cd /Users/andreas/code/playground/ai-bitwarden-hw-key/web-companion
cargo run
```

This binds `127.0.0.1:3000`. Open <http://127.0.0.1:3000> in a browser, log
in with Andreas's real Bitwarden account (master password, 2FA if enabled —
see `web-companion/README.md`'s "Runbook: Andreas's real-login demo" for the
full login-flow detail and the non-interactive API-key alternative).

Then:

1. Click **"Sync from Bitwarden"** to pull and decrypt the real vault
   (login-type items only).
2. In the **Target device** dropdown, select the T-Embed entry (distinct
   from "Desktop Emulator" — it will show as the device's USB product string,
   or "T-Embed (USB Serial/JTAG)" if the OS doesn't report one; this only
   appears if the board is plugged in, running the app, and no other process
   (e.g. a lingering `remote_verify_cli` or `espflash monitor`) holds the
   port open).
3. Select items (or "Select all") and click **"Sync to device"**.

**PASS criterion (human visual acceptance):** the physical display's list
view repopulates with real credential names/usernames (an initial-letter
color chip, a position readout like "1/N", a sync status dot). Rotate the
encoder to move selection, press to open a detail view: USERNAME, PASSWORD
(masked, e.g. dots), WEBSITE (if the login has a URI), NOTES (if present).
Press on PASSWORD to confirm it reveals in cleartext with an open-lock icon,
then re-masks on press again or on navigating back.

**If it fails:** device missing from the dropdown → check the port isn't
held by another process and the board is actually running the app (Step 2).
Sync push fails/times out → if this is the FIRST sync since boot, treat as a
new regression; if it's a LATER sync in the same boot session (e.g. you
re-synced after changing selection), it may be the known `cts` heap issue —
retry after a device RESET.

---

## Step 6 — Inject NavIntents (the one leg never exercised on physical hardware)

With the real-vault list on screen from Step 5, drive navigation from the
host instead of the physical encoder:

```bash
cargo run -p emulator --bin remote_verify_cli --target aarch64-apple-darwin -- <port> inject next
cargo run -p emulator --bin remote_verify_cli --target aarch64-apple-darwin -- <port> inject prev
cargo run -p emulator --bin remote_verify_cli --target aarch64-apple-darwin -- <port> inject activate
cargo run -p emulator --bin remote_verify_cli --target aarch64-apple-darwin -- <port> inject back
```

(`nextn:N` is also available to jump N items at once, e.g. `inject nextn:5`.)

**PASS criterion (human visual acceptance, one check per command):**
- `next` — selection visibly moves to the next item in the list.
- `prev` — selection visibly moves back to the previous item.
- `activate` — opens the detail view for the currently-selected item.
- `back` — returns to the list view with selection preserved.

This is the one acceptance leg that has never been exercised against the
physical board before (the seam was only proven emulator-side and
CLI-build-side). If any command has no visible effect while the CLI itself
reports success (`injected <Intent>`), that is a real regression in the
on-device `CompositeInput`/`NavIntent` wiring — file a fresh bead.

---

## Step 7 — Framebuffer-request safety check (proves the zmu descope is fail-safe)

```bash
cargo run -p emulator --bin remote_verify_cli --target aarch64-apple-darwin -- <port> framebuffer-request-safety-check
```

This sends a raw `FramebufferRequest` (expecting no reply — the handler is a
logged no-op post-`zmu`) and then immediately re-pings the device.

**PASS criterion:** prints "FramebufferRequest sent (no reply expected);
confirming the device is still alive via Ping..." followed by a successful
`Pong: ...` line, AND the physical display keeps showing its last state
(list or detail view from Steps 5–6) rather than going blank or restarting.

**If it fails (device stops responding to Ping, or visibly reboots):** the
`zmu` descope has regressed — reopen `ai-bitwarden-hw-key-zmu`, do not treat
this as a one-off flake. PNG capture itself remains explicitly out of scope
here; this step only proves the no-op is safe, matching what steps 5–6's
human visual acceptance already covered for actual rendering correctness.

---

## Summary checklist

| Step | Command | Pass criterion |
|---|---|---|
| 0 | `cargo clean -p esp-idf-sys && cargo build -p firmware --features remote-verify` + grep sdkconfig.h | `CONFIG_ESP_MAIN_TASK_STACK_SIZE 32768` |
| 1 | `cargo run -p firmware --features remote-verify` | "Flashing has completed!" |
| 2 | (physical) RESET if needed | app boot log + display lit |
| 3 | `remote_verify_cli <port> ping` | `Pong: ...` within 10s |
| 4 | `remote_verify_cli <port> sync-smoke-test` | `SyncAck: status=... synced=true` |
| 5 | web-companion real login + sync + push | list + detail view render real credentials, password mask/reveal works |
| 6 | `remote_verify_cli <port> inject next\|prev\|activate\|back` | each visibly changes on-device UI |
| 7 | `remote_verify_cli <port> framebuffer-request-safety-check` | `Pong` reply + no reboot/blank screen |

If all seven pass, WS6b (`ai-bitwarden-hw-key-2ox.6`) and the parent epic
`ai-bitwarden-hw-key-2ox` are acceptance-complete.
