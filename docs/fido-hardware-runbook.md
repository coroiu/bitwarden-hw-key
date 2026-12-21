# FIDO hardware runbook (T-Embed CC1101)

How to build, flash, test and recover the security key. Facts come from beads `ai-bitwarden-hw-key-qqo.*`, the ADR `.planning/decisions/2026-12-20-m3-fido2-architecture.md` and `README.md`. Anything not run on hardware is marked UNVERIFIED.

All commands run from the workspace root. The workspace default target is xtensa, so host tools need an explicit `--target` (examples use `aarch64-apple-darwin`).

## 1. Build and flash

```bash
. $HOME/export-esp.sh
cargo build -p firmware
cargo build -p devctl --target aarch64-apple-darwin
./target/aarch64-apple-darwin/debug/devctl flash target/xtensa-esp32s3-espidf/debug/esp32
```

- Default features include `usb-otg` (the board is a composite USB device: CDC for sync and `devctl`, plus FIDO HID) and `nfc`. The Settings NFC switch is On until turned off. To build without NFC: `cargo build -p firmware --no-default-features --features std,esp-idf-svc/native,esp-idf-svc/experimental,usb-otg`.
- Use `devctl flash`, not `cargo run` or plain `espflash`. It asks the app to reboot into download mode, uses `--partition-table partitions.csv` (a plain table has no `vault` partition) and waits for the new build id. (`docs/ws6b-hardware-acceptance-runbook.md` still says `cargo run` in places; that is stale for the composite build.)
- The firmware artifact path is shared across feature sets. Rebuild the combination you intend to flash right before flashing.
- `devctl ping` reports `usb_mode`: `composite`, `safe` or `jtag` (built without `usb-otg`).

### devctl commands

`ports`, `ping`, `monitor`, `reboot normal|safe|download`, `wait-app --expect-build ID`, `clear-download-bit`, `fido-decision`, `flash ELF`. `--port` is needed only with several devices attached. The board lists two serial nodes while in JTAG mode (data and debug console).

## 2. The test-approve build and its limits

Build with the `fido-test-approve` feature (`remote-verify` includes it). A device-created passkey cannot be exercised unattended otherwise, because every registration and sign-in needs a press.

```bash
cargo build -p firmware --features fido-test-approve,usb-otg-deadman   # add the defaults you need
```

What it does: the host answers FIDO prompts with `devctl fido-decision approve|deny` (and can start or end NFC mode via `FidoTestDecision::NfcMode`). Every screen shows a test banner.

Limits and rules:

- NEVER flash it as the daily build. A production build ignores the decision message (scenario `production-ignores-decision`, only run when named, needs a production build; last hardware run: not re-run after qqo.29).
- It never reads or writes the stored vault. A pushed vault lives in RAM only, and device passkeys use the `fido-test` NVS namespace, so a test run does not touch real passkeys. The harness therefore cannot test vault passkeys that are stored on the board; the emulator can.
- It cannot set a device PIN or press buttons (use `remote-verify` for input injection). Scenarios that need a PIN, Settings, or NFC are skipped on hardware (9 skipped): `usb-uv-pin`, `fido2client-builtin-uv`, `settings-security`, and the NFC ones.
- `usb-otg-deadman` additionally falls back to safe mode after 60 s without a device-link frame (10 min later on). It restarts a healthy idle device, so use it only for unattended runs.
- Test passkeys accumulate in `fido-test` between runs. The harness suffixes relying party ids per run; `usb-storage-full` needs an empty store (only when named). Wiping needed a temporary factory-reset build (qqo.29).

## 3. fido-harness

`tools/fido-harness/run.py` drives python-fido2 (`fido2[pcsc]==2.3.0`) and checks results with `Fido2Server`. It creates `tools/fido-harness/.venv` on first use (needs python 3.13 at `/opt/homebrew/bin/python3.13`, or set `FIDO_HARNESS_PYTHON`).

```bash
tools/fido-harness/run.py --list                                   # emulator scenarios
tools/fido-harness/run.py --target emulator [--scenario NAME ...]  # no hardware
tools/fido-harness/run.py --target hid --list                      # board scenarios
tools/fido-harness/run.py --target hid --approver devctl [--scenario NAME ...]
tools/fido-harness/run.py --list-hid                               # real FIDO HID devices + getInfo
```

- Emulator: the harness starts the emulator itself. Use this for everything, including vault passkeys and NFC mode.
- Board: needs the `fido-test-approve` build flashed, nothing else holding the CDC port (`devctl` opens it per call), and a human not touching the encoder.
- Last hardware result (qqo.29, T-Embed CC1101, main d6498cd + fido-test-approve + usb-otg-deadman): 18/18 passed, 9 skipped, exit 0. Timings: MakeCredential about 106 ms key + 126 ms sign; GetAssertion about 1 ms key + 125 ms sign. Includes usb-deny, usb-timeout (30.0 s), usb-cancel, usb-uv-without-pin, usb-zero-length-pinauth-probe.
- `tools/fido-test-rp` is a local relying party for browser tests (the reviewer noted it is single-threaded: an idle socket can stall it).

## 4. Browser acceptance (production build)

Flash a production build (no test features) and use Chrome on the Mac. 2026-12-20: registration and sign-in in Mac Chrome work. Still to check (qqo.31): username-less sign-in, deny, timeout. UNVERIFIED: vault passkeys with a real Bitwarden-synced item on hardware (qqo.38), NFC production acceptance (qqo.36).

## 5. NFC mode (extra button)

Needs `nfc` (in the default build) and the Settings NFC switch On. On the home menu press the extra button (GPIO6). Enter the PIN (no PIN set: the screen says so). NFC mode then lasts 60 s: one tap performs one registration or sign-in with no confirmation and ends the mode. The extra button is Back on every other screen. With several accounts for the site and no `allowList`, the phone shows its own account chooser and the device screen says to choose there (neh). Two-tap consent was removed (Android treats removing the phone as the end of the request). It works on a second Android phone. On the first phone Google Play services never closes the "Remove your key" sheet. See the ADR section 3. The user confirmed NFC mode and the phone account list on hardware (2026-12-21).

Antenna: on the SIDE of the board, not the end face opposite USB-C.

## 6. Safe mode and recovery

Safe mode keeps USB on USB-Serial-JTAG (`303a:1001`), BLE typing works unless the device is crash looping, NFC is off. Entered:

- after 3 crashes in a row,
- if the host resets the USB bus but never configures the device within 15 s,
- if the thread serving the serial link stops for 30 s,
- if the USB stack's task stops answering for 45 s,
- when the CDC port is opened at 1200 baud: `stty -f /dev/cu.usbmodem<N> 1200` (works even when `devctl` gets no reply),
- on `devctl reboot safe`.

Leave it with `devctl reboot normal` or RESET.

Last resort (nothing answers): hold the encoder button (GPIO0 = BOOT), tap RESET, release, then `devctl flash`. If the app does not start afterwards, tap RESET with the button released. The battery keeps the board powered, so unplugging USB does NOT restart it. Keep the encoder button unpressed at reset or the chip boots into download mode.

### devctl flash leaves the chip in download mode (bead f8w, open)

Seen once on 2026-12-20 after flashing from composite (build 7b0d2fb+nfc+usb-otg): no app answered within 30 s and the port showed `303a:1001`. The force-download bit was already clear. Fix by hand:

```bash
espflash board-info --before usb-reset --after watchdog-reset
```

The app then boots. `devctl flash` should do this itself on timeout (not implemented). If that does not work, tap RESET with the encoder button released.

### esp-idf-sys stale C shim

After a change to the C shim (`components/bhk_usb`) or a merge that brings one in, an incremental build can link-fail on `bhk_usb_*`. Run `cargo clean -p esp-idf-sys` then rebuild (seen on the main target after the qqo.30 merge). A genuine reconfigure also applies sdkconfig changes; in a fresh worktree share the main checkout's `.embuild` (symlink) to avoid re-downloading the toolchain.

## 7. Open items

qqo.31 (Mac Chrome checks), qqo.34 (NFC spike close-out), qqo.36 (Android Chrome acceptance), qqo.38 (Bitwarden-synced passkey acceptance), f8w (flash recovery), oyd (PIN wheel hardening), z6u (USB HID keyboard typing).
