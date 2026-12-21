//! T-Embed (ESP32-S3) firmware entry point: assembles the real
//! board adapters (`board::BoardPlatform`) and hands them to the unified,
//! `Platform`-generic `bhk_core::run` loop — the same loop
//! `emulator/src/main.rs` drives for the windowed/headless run modes, per
//! `.planning/decisions/2026-08-11-three-mode-testability.md`.
//!
//! Replaces the old HUZZAH32 prototype's direct SSD1306 + 3-button wiring
//! (`gui`/`simple_gui`/`view`/`simple_view`/`esp_input`/`time`, all deleted
//! in this bead) — see `board`'s module doc for what is and isn't verified
//! about the new wiring.
//!
//! # Vault sync: USB-Serial-JTAG (WS3b, bead ai-bitwarden-hw-key-2ox.3)
//!
//! The default (non-`usb-link-echo`) build below wires a real sync
//! transport: `serial_sync::SerialSyncReceiver` (a pure, byte-fed state
//! machine, host-unit-tested in WS3a) is fed bytes off
//! `board::UsbSerialJtagLink` by a dedicated RX thread, and
//! `serial_sync::SerialSyncSource` (built from the receiver's shared vault
//! handle) is what `bhk_core::run` polls each frame -- see this module's
//! `main` for the wiring. The same RX thread also answers `Reboot` (see
//! `board::reboot`), so `devctl` can reflash every build but the
//! `usb-link-echo` harness. With `usb-otg` (on by default) the same link moves
//! from USB-Serial-JTAG to the composite device's CDC interface once board
//! init is done, see `board::usb_composite`. Until a sync actually lands, the vault is
//! honestly empty (the render pipeline stays real, the M0
//! "empty-but-real" shell), not fake placeholder data.
//!
//! # Typing: BLE HID (M2 "Type it", bead ai-bitwarden-hw-key-gty.9)
//!
//! `board::BoardPlatform::new` (called below, right after `display`/
//! `input` are constructed) internally initializes NimBLE and starts BLE
//! HID advertising via `board::ble_keyboard::BleHidKeyboard::new` — the
//! same "construct it, hand it to `BoardPlatform::new`" pattern this
//! function already used for the `EspClock`/`NvsStorage` capabilities
//! before this bead (unlike `display`/`input`, the keyboard capability is
//! not a separate local variable here). BLE HID typing and the
//! USB-Serial-JTAG vault sync above run concurrently as independent
//! FreeRTOS tasks/peripherals, per the ADR's concurrency model — neither
//! needs to know about the other.
//!
//! # Build-only
//!
//! This binary compiles and links for `xtensa-esp32s3-espidf`. It has not
//! run against real hardware (no T-Embed is attached to the machine this
//! was written on) — see `board`'s module doc for the full list of
//! per-adapter unverified assumptions.

mod board;
#[cfg(all(feature = "nfc", not(feature = "usb-link-echo")))]
mod nfc_task;

// Only the `demo-seed` hardware-test aid below names the `SyncSource` trait.
#[cfg(feature = "demo-seed")]
use bhk_core::SyncSource;
// Named by the `demo-seed` hardware-test aid below (`demo_vault_items`'s
// return type, `DemoSeedSyncSource`'s field) AND, as of bead
// ai-bitwarden-hw-key-dh9, by the real (non-`demo-seed`) path's
// `vault_item_to_credential` helper (converts the persisted vault loaded
// from NVS into the `Credential`s `SerialSyncReceiver::seed_vault`
// expects) -- same gate as the `SyncSource` import above, since both are
// needed in exactly the same configurations.
#[cfg(any(not(feature = "usb-link-echo"), feature = "demo-seed"))]
use bhk_core::VaultItem;
// Only `DemoSeedSyncSource`'s `type Error = Infallible` names this
// directly now that `NoSyncSource` (WS3b's `SerialSyncSource` replaces
// it, see that section below) is gone.
#[cfg(feature = "demo-seed")]
use std::convert::Infallible;

// This block is used by both flavors of the default (non-harness) `main`
// below (`demo-seed` on or off) -- gated the same way so a `usb-link-echo`
// build (which replaces `main` entirely with its own, unrelated
// imports/consts, see that `fn main`'s doc comment) doesn't warn about
// every one of these being unused.
#[cfg(not(feature = "usb-link-echo"))]
use std::time::Duration;
#[cfg(not(feature = "usb-link-echo"))]
use bhk_core::{run, App, BluetoothSetting, IdlePowerSetting};
// Bead ai-bitwarden-hw-key-46o.3: brings `Storage::remove` into scope for
// the one-shot stale-NVS-key cleanup call below (`storage.remove(...)`) --
// `NvsStorage` implements the trait but doesn't inherently expose its
// methods without it in scope.
#[cfg(not(any(feature = "usb-link-echo", feature = "fido-test-approve")))]
use bhk_core::platform::Storage;
// For `vault_storage()`, to load the vault once the platform owns it.
#[cfg(not(any(feature = "usb-link-echo", feature = "demo-seed")))]
use bhk_core::platform::Platform;
#[cfg(not(feature = "usb-link-echo"))]
use esp_idf_svc::nvs::EspDefaultNvsPartition;
use esp_idf_svc::sys::EspError;

#[cfg(not(feature = "usb-link-echo"))]
use crate::board::{
    BoardPeripherals, BoardPlatform, BoardPowerControl, NvsStorage, RotaryEncoderInput, St7789Surface, DISPLAY_HEIGHT,
    DISPLAY_WIDTH,
};
#[cfg(not(feature = "usb-link-echo"))]
use crate::board::BoardVaultStorage;

// The serial link (WS3b, bead ai-bitwarden-hw-key-2ox.3) is part of every
// build but the `usb-link-echo` harness, `demo-seed` included: without its
// RX thread the host could not reboot the device to reflash it.
#[cfg(not(feature = "usb-link-echo"))]
use std::sync::{Arc, Mutex};
#[cfg(not(feature = "usb-link-echo"))]
use std::time::Instant;
#[cfg(not(feature = "usb-link-echo"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(feature = "usb-link-echo"))]
use esp_idf_hal::gpio::{Gpio19, Gpio20};
#[cfg(not(feature = "usb-link-echo"))]
use esp_idf_hal::usb_serial::USB_SERIAL;
#[cfg(not(feature = "usb-link-echo"))]
use device_link::{BootReport, Decoder, DeviceDescriptor, MessageType};
#[cfg(not(feature = "usb-link-echo"))]
use serial_sync::{encode_reply, SerialSyncReceiver};
#[cfg(not(any(feature = "usb-link-echo", feature = "demo-seed")))]
use serial_sync::SerialSyncSource;
#[cfg(not(feature = "usb-link-echo"))]
use crate::board::{boot_guard, framed_log, mem_report, reboot, UsbLink, UsbSerialJtagLink};
#[cfg(all(feature = "usb-otg", not(feature = "usb-link-echo")))]
use crate::board::usb_composite;
#[cfg(all(feature = "usb-otg", not(feature = "usb-link-echo")))]
use crate::board::fido_usb;
#[cfg(not(feature = "usb-link-echo"))]
use crate::board::{fido_store::BoardFidoStore, hw_rng::HardwareRng};

// WS5 (bead ai-bitwarden-hw-key-2ox.5): the agent verify-seam, behind the
// off-by-default `remote-verify` feature.
#[cfg(all(feature = "remote-verify", not(feature = "usb-link-echo")))]
use std::collections::VecDeque;
#[cfg(all(feature = "remote-verify", not(feature = "usb-link-echo")))]
use bhk_core::NavIntent;
#[cfg(all(feature = "remote-verify", not(feature = "usb-link-echo")))]
use crate::board::remote_verify::{self, CompositeInput};

/// This build's id: the git revision plus any opt-in features, wrapped in the
/// marker `devctl flash` reads out of the ELF.
#[cfg(not(feature = "usb-link-echo"))]
const BUILD_ID_MARKER: &str = device_link::build_id_marker!(env!("GIT_HASH"), env!("BHK_FEATURE_SUFFIX"));

/// ~30fps, matching the emulator's `FRAME_BUDGET` — no product reason yet
/// for the two to differ (no animation, nothing latency-sensitive in this
/// bead's credential-list shell).
#[cfg(not(feature = "usb-link-echo"))]
const FRAME_BUDGET: Duration = Duration::from_millis(33);

/// When the second RAM report is logged: everything has started by then.
#[cfg(not(feature = "usb-link-echo"))]
const MEM_REPORT_AFTER: Duration = Duration::from_secs(30);

/// **TEMPORARY hardware-test aid** (bead ai-bitwarden-hw-key-ekd), gated
/// behind the off-by-default `demo-seed` cargo feature. Seeds a handful
/// of placeholder credentials purely so the credential list has
/// something to scroll through, to verify the T-Embed CC1101
/// encoder-pin fix (`NavIntent`s reaching the app and moving selection)
/// on real hardware while there is still no sync transport to populate
/// the vault for real.
///
/// This does **not** relax the "honestly empty until a real sync lands"
/// principle in this module's doc comment above: `main`'s default build
/// (this feature OFF) still starts from an empty vault. This function
/// only exists, and is only called, when `demo-seed` is explicitly
/// enabled.
#[cfg(feature = "demo-seed")]
fn demo_vault_items() -> Vec<VaultItem> {
    fn item(name: &str, username: &str) -> VaultItem {
        VaultItem {
            id: uuid::Uuid::new_v4(),
            name: name.to_string(),
            username: username.to_string(),
            password: "hunter2".to_string(),
            uri: None,
            notes: None,
            passkeys: Vec::new(),
        }
    }

    vec![
        item("GitHub", "octocat"),
        item("AWS Console", "root"),
        item("Gmail", "andreas@example.com"),
        item("Bank of Example", "acoroiu"),
        item("Home Wi-Fi", "router-admin"),
    ]
}

/// The `SyncSource` half of the `demo-seed` hardware-test aid.
///
/// **Root-cause note (first attempt at this feature got this wrong):**
/// passing seeded items only to `App::new`'s constructor is NOT enough
/// to make them appear on screen. `bhk_core::run`'s loop calls
/// `app.step(sync)` — which lands in `VaultStore::apply_sync_ok`,
/// replacing the store's items whenever they differ from the sync
/// result — on *every* frame, starting with frame 1, before the first
/// render. The always-empty placeholder `SyncSource` this build used
/// before WS3b (now replaced by the real `SerialSyncSource` below)
/// always returned `Ok(Vec::new())`, which differs from the 5 seeded
/// items, so the very first loop iteration wiped them back to empty
/// before anything ever rendered. Confirmed on real hardware: the
/// boot-time seed warning fired but the list still showed empty.
///
/// The fix is to seed through the same path the emulator's
/// `PushSyncSource` uses (see `emulator/src/desktop/push_sync_source.rs`):
/// a `SyncSource` whose `sync()` returns the **same persisted items every
/// call**, not a one-shot value handed only to `App::new`. Once
/// `VaultStore` has applied a `Vec<VaultItem>` once, every later
/// `sync()` call returning an equal `Vec` is a no-op in
/// `apply_sync_ok`'s `items != self.items` check, so the seed survives
/// indefinitely instead of being overwritten on the next frame.
#[cfg(feature = "demo-seed")]
struct DemoSeedSyncSource {
    items: Vec<VaultItem>,
}

#[cfg(feature = "demo-seed")]
impl SyncSource for DemoSeedSyncSource {
    type Error = Infallible;

    fn sync(&mut self) -> Result<Vec<VaultItem>, Self::Error> {
        Ok(self.items.clone())
    }

    // The next boot seeds the placeholders again.
    fn clear(&mut self) {
        self.items.clear();
    }
}

/// `VaultItem -> device_link::Credential` (a `push_protocol::Credential`
/// re-export), the reverse of `serial_sync::source`'s private
/// `to_vault_item` -- needed only to seed `SerialSyncReceiver`'s vault
/// from a persisted `bhk_core::vault_persistence::load` result at boot
/// (bead ai-bitwarden-hw-key-dh9). Not shared with `emulator::credentials::
/// ToVaultItem`/`serial_sync::source::to_vault_item` (both go the other
/// direction, and each lives in a crate that can't see both `VaultItem`
/// and `Credential` without pulling in a dependency it otherwise
/// wouldn't need) -- small enough to duplicate rather than invent a
/// shared crate just for this one conversion's inverse.
#[cfg(not(any(feature = "usb-link-echo", feature = "demo-seed")))]
fn vault_item_to_credential(item: &VaultItem) -> device_link::Credential {
    device_link::Credential {
        id: item.id,
        name: item.name.clone(),
        username: item.username.clone(),
        password: item.password.clone(),
        uri: item.uri.clone(),
        notes: item.notes.clone(),
        passkeys: item.passkeys.iter().map(to_wire_passkey).collect(),
    }
}

#[cfg(not(any(feature = "usb-link-echo", feature = "demo-seed")))]
fn to_wire_passkey(passkey: &bhk_core::VaultPasskey) -> device_link::Passkey {
    device_link::Passkey {
        credential_id: passkey.credential_id.clone(),
        rp_id: passkey.rp_id.clone(),
        user_handle: passkey.user_handle.clone(),
        user_name: passkey.user_name.clone(),
        user_display_name: passkey.user_display_name.clone(),
        rp_name: passkey.rp_name.clone(),
        private_key: passkey.private_key.clone(),
        discoverable: passkey.discoverable,
        counter: passkey.counter,
        creation_date: passkey.creation_date,
    }
}

/// Opens the dedicated `vault` partition (bead ai-bitwarden-hw-key-46o.3)
/// and, first, cleans up the stale pre-46o.3 NVS `vault` key: the vault
/// blob used to live under that key (bead ai-bitwarden-hw-key-46o.1's
/// temporary alias) before this bead gave it its own dedicated partition
/// (see `board::vault_blob_storage`'s module doc). Removing it here is
/// safe on every boot, not just the first -- `Storage::remove` is a
/// documented no-op if the key is already absent -- so this reclaims the
/// stale NVS slot exactly once in practice (the first boot after this
/// bead is flashed) without needing any actual "have I already done
/// this" flag. NVS removal only marks the entry deleted: the old bytes stay
/// in the `nvs` partition until NVS happens to reuse that page.
///
/// It then scrubs the `vault` partition if it holds no valid blob (see
/// [`VaultBlobStorage::scrub_if_invalid`]); a failure there is logged and
/// boot continues. These steps are factored out of `main` to keep that
/// function's line count down (`clippy::too_many_lines`).
///
/// # Panics
///
/// Panics if no partition named `"vault"` exists in the flashed
/// partition table (see [`VaultBlobStorage::new`]'s docs) -- an
/// unrecoverable misconfiguration (built/flashed against a
/// `partitions.csv` missing bead ai-bitwarden-hw-key-46o.2's entry), not
/// something to silently degrade around, mirroring how `main` already
/// treats other failed hardware/config init as a boot failure.
#[cfg(not(any(feature = "usb-link-echo", feature = "fido-test-approve")))]
fn open_vault_storage(storage: &mut NvsStorage) -> BoardVaultStorage {
    if let Err(e) = storage.remove(bhk_core::vault_persistence::VAULT_STORAGE_KEY) {
        log::warn!("failed to remove stale NVS '{}' key: {e:?}", bhk_core::vault_persistence::VAULT_STORAGE_KEY);
    }

    let mut vault_storage = BoardVaultStorage::new().expect(
        "failed to open the 'vault' partition -- see VaultBlobStorage::new's docs (bead ai-bitwarden-hw-key-46o.3): likely built/flashed against a partitions.csv missing the 46o.2 'vault' entry",
    );

    let started = std::time::Instant::now();
    match vault_storage.scrub_if_invalid() {
        Ok(outcome) => log::info!("vault partition scrub: {outcome:?} in {} ms", started.elapsed().as_millis()),
        Err(e) => log::warn!("vault partition scrub failed: {e:?}"),
    }

    vault_storage
}

/// The `fido-test-approve` (and so `remote-verify`) stand-in: the stored vault is left as it is,
/// neither opened, scrubbed, loaded nor written.
#[cfg(all(feature = "fido-test-approve", not(feature = "usb-link-echo")))]
fn open_vault_storage(_storage: &mut NvsStorage) -> BoardVaultStorage {
    log::warn!("test build (host can approve or press): the stored vault is not used; a synced vault stays in RAM");
    bhk_core::vault_persistence::NoPersistence
}

/// Set when nothing can be saved this boot: a sync then goes unanswered rather
/// than being acknowledged and lost.
#[cfg(not(feature = "usb-link-echo"))]
static SYNC_REFUSED: AtomicBool = AtomicBool::new(false);

#[cfg(not(feature = "usb-link-echo"))]
/// How long a single `write_timeout` attempt waits for TX ring-buffer
/// space before [`write_reply_with_retry`] releases the link lock and
/// retries. Mirrors `remote_verify::capture_handler`'s
/// `WRITE_ATTEMPT_TIMEOUT_MS` (same underlying hazard).
const REPLY_WRITE_ATTEMPT_TIMEOUT_MS: u64 = 50;

#[cfg(not(feature = "usb-link-echo"))]
/// Total time [`write_reply_with_retry`] will keep retrying a single reply
/// before giving up and dropping it. A sync reply is always small (a CBOR
/// `SyncAck`/`SyncNack`, at most a couple hundred bytes), so under normal
/// conditions this finishes in well under one attempt window; this is
/// purely a ceiling against a host that has stopped draining entirely.
const REPLY_WRITE_DEADLINE: Duration = Duration::from_secs(2);

/// Writes `frame` to `link` using the same lock-releasing
/// retry-with-timeout pattern `remote_verify::capture_handler` uses for
/// the framebuffer capture path (see that function's doc comment for the
/// on-hardware freeze this pattern exists to avoid: a `write` that blocks
/// forever -- `UsbSerialJtagLink::write`'s `BLOCK` timeout -- while
/// holding `SharedUsbLink`'s `Mutex` stalls every OTHER user of the link,
/// including this very loop's own next `read_nonblocking`, which is
/// indistinguishable from the whole device hanging).
///
/// Added investigating `ai-bitwarden-hw-key-1u9`: `serial_sync_rx_loop`'s
/// reply write used to be a plain `guard.write(&frame)` (unbounded
/// `BLOCK`), the exact shape `capture_handler`'s doc comment warns about.
/// Confirmed on real T-Embed CC1101 hardware: after a large multi-chunk
/// push stalled and the host gave up (its `PUSH_REPLY_TIMEOUT` elapsed and
/// it stopped reading), the device became permanently unresponsive to
/// even a trivial `Ping` on every later connection attempt -- consistent
/// with the RX thread deadlocking on this exact lock while trying
/// (forever) to write a reply nobody was reading anymore. Recovery
/// required a full flash-triggered chip reset, not just a new host
/// connection. Gives up and drops the reply after
/// [`REPLY_WRITE_DEADLINE`] rather than blocking indefinitely -- a
/// dropped reply just means the host's own `PUSH_REPLY_TIMEOUT` fires
/// instead of getting a clean `SyncAck`/`SyncNack`, which is strictly
/// better than wedging the device for every future connection too.
#[cfg(not(feature = "usb-link-echo"))]
fn write_reply_with_retry(link: &framed_log::SharedUsbLink, frame: &[u8]) {
    let deadline = Instant::now() + REPLY_WRITE_DEADLINE;
    let mut offset = 0;
    while offset < frame.len() {
        if Instant::now() >= deadline {
            log::error!(
                "serial-sync RX: reply write timed out ({offset}/{} byte(s) sent) -- dropping reply rather than blocking the link lock indefinitely",
                frame.len()
            );
            return;
        }

        let write_result = {
            let mut guard = link.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.write_timeout(
                &frame[offset..],
                esp_idf_hal::delay::TickType::new_millis(REPLY_WRITE_ATTEMPT_TIMEOUT_MS).ticks(),
            )
        };
        match write_result {
            // Mirrors `capture_handler`: still yield before retrying even
            // on `Ok(0)`, so a full ring buffer never busy-spins re-locking
            // `link` as fast as the CPU allows.
            Ok(0) => std::thread::sleep(Duration::from_millis(REPLY_WRITE_ATTEMPT_TIMEOUT_MS)),
            Ok(n) => offset += n,
            Err(e) => {
                log::error!("serial-sync RX: reply write failed: {e:?}");
                return;
            }
        }
    }
}

/// The device side of the serial link: one `device_link::Decoder` routes each
/// frame read off the shared `UsbLink`.
///
/// - `Reboot` -> `board::reboot`
/// - `InputInject` -> `remote_verify::inject_handler` (`remote-verify` only)
/// - `FramebufferRequest` -> ignored: capture is deferred (bead
///   ai-bitwarden-hw-key-zmu) after reboot-looping real hardware, and a
///   request for it must never be able to crash the device
/// - `FidoTestDecision` -> `board::fido_test` (`fido-test-approve` only),
///   otherwise ignored; never logged, it carries the PIN
/// - anything else -> `receiver.handle_frame` (the sync protocol)
///
/// `receiver.tick` drives the sync timeout on every pass, read or no read.
///
/// Runs on a dedicated thread with a generous stack (CBOR decode and chunk
/// reassembly are stack-heavy in a debug build, cf. bead
/// ai-bitwarden-hw-key-1k8), which also keeps a slow host decoupled from
/// frame timing. `link` is locked ONLY around the read and write calls: the
/// framed logger shares it, so logging while holding it would deadlock.
#[cfg(not(feature = "usb-link-echo"))]
#[allow(clippy::needless_pass_by_value)] // the RX thread owns its link
fn serial_sync_rx_loop(
    mut receiver: SerialSyncReceiver,
    link: framed_log::SharedUsbLink,
    #[cfg(feature = "remote-verify")] injected: Arc<Mutex<VecDeque<NavIntent>>>,
    #[cfg(feature = "fido-test-approve")] fido: Option<board::platform::BoardFido>,
) -> ! {
    // 2048, not 512 (ai-bitwarden-hw-key-1u9): matches
    // `board::usb_serial_link::RX_BUFFER_SIZE`'s reasoning -- one read can
    // drain a whole `SyncChunk` instead of needing several 10ms ticks to
    // catch up with a multi-KB sync push.
    mem_report::register_thread("serial-sync-rx");
    let mut buf = [0u8; 2048];
    let mut decoder = Decoder::new();
    loop {
        // Drain the driver's RX ring buffer completely before sleeping: one
        // read per 10ms tick cannot keep up with an unpaced host write
        // (ai-bitwarden-hw-key-1u9).
        loop {
            #[cfg(feature = "usb-otg")]
            usb_composite::beat(&link);
            let read_result = {
                let mut guard = link.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.read_nonblocking(&mut buf)
            };
            let (bytes, drained): (&[u8], bool) = match &read_result {
                Ok(0) => (&[][..], true),
                Ok(n) => (&buf[..*n], false),
                Err(e) => {
                    log::error!("serial-sync RX: read_nonblocking failed: {e:?}");
                    (&[][..], true)
                }
            };

            if let Some(reply) = receiver.tick(Instant::now()) {
                write_reply_with_retry(&link, &encode_reply(&reply));
            }

            decoder.feed(bytes);
            while let Some(result) = decoder.poll() {
                // Framing noise: the decoder resyncs past it on its own.
                let Ok(frame) = result else { continue };
                #[cfg(feature = "usb-otg")]
                usb_composite::host_frame();
                match frame.msg_type {
                    MessageType::Reboot => {
                        reboot::handle(
                            &frame.payload,
                            |ack| write_reply_with_retry(&link, ack),
                            // Download mode is only reachable over
                            // USB-Serial-JTAG, and the PHY routing survives a
                            // restart.
                            |_target| {
                                #[cfg(feature = "usb-otg")]
                                usb_composite::stop(&link);
                            },
                        );
                    }
                    #[cfg(feature = "remote-verify")]
                    MessageType::InputInject => remote_verify::inject_handler(&frame.payload, &injected),
                    MessageType::SyncBegin | MessageType::SyncChunk | MessageType::SyncEnd
                        if SYNC_REFUSED.load(Ordering::Relaxed) => {}
                    MessageType::FramebufferRequest => {
                        log::info!("serial-sync RX: framebuffer capture is deferred (ai-bitwarden-hw-key-zmu), ignoring");
                    }
                    #[cfg(feature = "fido-test-approve")]
                    MessageType::FidoTestDecision => board::fido_test::decision_handler(&frame.payload, fido.as_ref()),
                    #[cfg(not(feature = "fido-test-approve"))]
                    MessageType::FidoTestDecision => {
                        log::info!("{}ignored in this build", device_link::FIDO_TEST_LOG_PREFIX);
                    }
                    _ => {
                        if let Some(reply) = receiver.handle_frame(&frame, Instant::now()) {
                            write_reply_with_retry(&link, &encode_reply(&reply));
                        }
                    }
                }
            }

            if drained {
                break;
            }
        }

        // Yield so the idle task and its watchdog are not starved.
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Spawns [`serial_sync_rx_loop`]. A failure is logged, not a panic: it would
/// repeat on every boot.
#[cfg(not(feature = "usb-link-echo"))]
fn spawn_serial_sync_rx(
    receiver: SerialSyncReceiver,
    link: framed_log::SharedUsbLink,
    #[cfg(feature = "remote-verify")] injected: Arc<Mutex<VecDeque<NavIntent>>>,
    #[cfg(feature = "fido-test-approve")] fido: Option<board::platform::BoardFido>,
) -> bool {
    // Generous stack (bead ai-bitwarden-hw-key-1k8): CBOR decode is deep.
    let spawned = std::thread::Builder::new().name("serial-sync-rx".into()).stack_size(48 * 1024).spawn(move || {
        serial_sync_rx_loop(
            receiver,
            link,
            #[cfg(feature = "remote-verify")]
            injected,
            #[cfg(feature = "fido-test-approve")]
            fido,
        )
    });
    if let Err(e) = &spawned {
        log::error!("failed to spawn the serial-sync RX thread: {e} -- serial vault sync and reboot are off this boot");
    }
    spawned.is_ok()
}

/// What `Pong` reports about this firmware.
#[cfg(not(feature = "usb-link-echo"))]
fn device_descriptor(boot: BootReport, usb_mode: &str) -> DeviceDescriptor {
    // `black_box` keeps the whole marker, not just the id inside it, in the
    // image.
    let marker = std::hint::black_box(BUILD_ID_MARKER);
    let build_id = &marker[device_link::build_id::MARKER_PREFIX.len()..marker.len() - device_link::build_id::MARKER_SUFFIX.len()];
    DeviceDescriptor {
        name: "Lilygo T-Embed CC1101".to_string(),
        fw_version: env!("CARGO_PKG_VERSION").to_string(),
        panel_w: DISPLAY_WIDTH,
        panel_h: DISPLAY_HEIGHT,
        build_id: build_id.to_string(),
        features: env!("BHK_FEATURES").split(',').map(str::to_string).collect(),
        usb_mode: usb_mode.to_string(),
        boot: Some(boot),
    }
}

/// Takes the `USB-Serial-JTAG` peripheral and installs the framed-log sink on it
/// (WS3b, bead ai-bitwarden-hw-key-2ox.3). `None` if the link failed to
/// install, in which case plain `EspLogger` is installed instead.
///
/// Must run before the first `log::` call: `log::set_logger` may only succeed
/// once per process, and `EspLogger`'s raw console text would corrupt the
/// framed byte stream (see `board::framed_log`).
#[cfg(not(feature = "usb-link-echo"))]
fn install_framed_log(usb_serial: USB_SERIAL, d_minus: Gpio19, d_plus: Gpio20) -> Option<framed_log::SharedUsbLink> {
    match UsbSerialJtagLink::new(usb_serial, d_minus, d_plus) {
        Ok(link) => {
            let shared: framed_log::SharedUsbLink = Arc::new(Mutex::new(UsbLink::new(link)));
            framed_log::install(Arc::clone(&shared), log::LevelFilter::Info).expect(
                "framed_log::install must only be called once per process, and nothing else installs a logger first in this binary",
            );
            Some(shared)
        }
        Err(e) => {
            // Plain text at least makes the failure visible on the monitor.
            // No RX thread is spawned, so vault sync and reboot-over-serial
            // are unavailable this boot.
            esp_idf_svc::log::EspLogger::initialize_default();
            log::error!("UsbSerialJtagLink::new FAILED: {e:?} -- vault sync unavailable this boot, see bead ai-bitwarden-hw-key-2ox.3");
            None
        }
    }
}

#[cfg(not(feature = "usb-link-echo"))]
fn main() -> Result<(), EspError> {
    // It is necessary to call this function once. Otherwise some patches to the runtime
    // implemented by esp-idf-sys might not link properly. See https://github.com/esp-rs/esp-idf-template/issues/71
    esp_idf_svc::sys::link_patches();

    // First: the OTG pin routing survives panics and `esp_restart`. Hand the PHY
    // back before anything can fail, so the console and espflash work during
    // init.
    #[cfg(feature = "usb-otg")]
    board::usb_otg_ffi::stop_to_jtag();

    // Before anything installs the GPIO interrupt service.
    board::board_config::disable_stale_interrupts();

    // Pins a deep sleep held.
    board::power::release_holds();

    // Before anything that can panic, so a crash during init is counted and
    // its message kept.
    let (boot_report, safe_requested) = boot_guard::init();

    let peripherals = BoardPeripherals::take()?;
    // Before the first `log::` call: see `install_framed_log`.
    let shared_usb_link = install_framed_log(peripherals.usb_serial, peripherals.usb_d_minus, peripherals.usb_d_plus);

    log::info!("Bitwarden HW Key - T-Embed firmware starting");
    log::info!(
        "boot: reset_reason={} crash_count={} safe_requested={safe_requested}",
        boot_report.reset_reason,
        boot_report.crash_count
    );
    mem_report::stage("start");
    boot_guard::clear_crash_count_when_stable();
    let optional = ::boot_guard::optional_subsystems(boot_report.crash_count, safe_requested);
    if !(optional.ble && optional.nfc && optional.vault) {
        log::warn!("safe mode: ble={} nfc={} vault={}", optional.ble, optional.nfc, optional.vault);
    }

    // `false`: never erase on our own, the partition holds the passkeys and
    // the PIN. BLE must stay off if this fails, as NimBLE's init erases it.
    let nvs_partition = EspDefaultNvsPartition::take_with(false);

    // Decided here so that `Pong` reports it from the first reply. Composite
    // USB needs the serial link: without it nothing could reboot the device.
    #[cfg(feature = "usb-otg")]
    let composite = nvs_partition.is_ok()
        && shared_usb_link.is_some()
        && !::boot_guard::usb_safe_mode(boot_report.crash_count, safe_requested);
    #[cfg(feature = "usb-otg")]
    let usb_mode = if composite { "composite" } else { "safe" };
    #[cfg(not(feature = "usb-otg"))]
    let usb_mode = "jtag";
    #[cfg(feature = "usb-otg")]
    if let Some(link) = shared_usb_link.as_ref().filter(|_| composite) {
        link.lock().unwrap_or_else(std::sync::PoisonError::into_inner).hold_for_composite();
    }

    let display = St7789Surface::new(
        peripherals.lcd_spi,
        peripherals.lcd_sclk,
        peripherals.lcd_mosi,
        peripherals.lcd_cs,
        peripherals.lcd_dc,
        peripherals.lcd_backlight,
        peripherals.peripheral_power_on,
    )
    .expect("failed to initialize the ST7789 display");
    mem_report::stage("display");

    // Every build and safe mode: the charger's default current is too high for
    // the cell. The display has raised GPIO15 (peripheral power) by now.
    let i2c = match board::i2c_bus::open(peripherals.i2c) {
        Ok(bus) => {
            let capped = board::battery::cap_charger(&bus);
            Some((bus, capped))
        }
        Err(e) => {
            log::error!("i2c: bus setup failed, charge current not capped, no NFC or battery: {e}");
            None
        }
    };

    let input = RotaryEncoderInput::new(
        peripherals.encoder_pin_a,
        peripherals.encoder_pin_b,
        peripherals.encoder_button,
        peripherals.user_key,
    )?;

    // Before anything that uses NVS, and before `input` can be injected into:
    // only the person holding the device may erase.
    let nvs_partition = match nvs_partition {
        Ok(partition) => partition,
        Err(error) => {
            SYNC_REFUSED.store(true, Ordering::Relaxed);
            if let Some(link) = shared_usb_link {
                spawn_serial_sync_rx(
                    SerialSyncReceiver::new(device_descriptor(boot_report, usb_mode)),
                    link,
                    #[cfg(feature = "remote-verify")]
                    Arc::default(),
                    #[cfg(feature = "fido-test-approve")]
                    None,
                );
            }
            board::nvs_recovery::run(display, input, error)
        }
    };

    // WS5 (`remote-verify` feature, bead ai-bitwarden-hw-key-2ox.5): wrap
    // the real input in the agent verify-seam's injection decorator.
    // `injected` is created here (before the serial-sync block below,
    // which moves the ORIGINAL `Arc` into the RX thread) so
    // `CompositeInput` can hold a clone.
    //
    // NOTE: the display is deliberately NOT wrapped in a capturing
    // decorator here -- the capture half of this seam is DEFERRED (bead
    // ai-bitwarden-hw-key-zmu) after reboot-looping real hardware; see
    // `board::remote_verify`'s module doc. `display` stays plain
    // `St7789Surface`, identical to the `default` build.
    #[cfg(feature = "remote-verify")]
    let injected: Arc<Mutex<VecDeque<NavIntent>>> = Arc::new(Mutex::new(VecDeque::new()));

    #[cfg(feature = "remote-verify")]
    let input = CompositeInput::new(input, Arc::clone(&injected));

    // The security key, with the device passkeys. `run` hands it the vault's.
    let fido: board::platform::BoardFido = Arc::new(Mutex::new(fido_core::authenticator::Authenticator::new(
        BoardFidoStore::open(nvs_partition.clone()),
        HardwareRng,
        bhk_core::fido::now_ms(),
    )));
    let mut storage = NvsStorage::new(nvs_partition)?;
    // Bead ai-bitwarden-hw-key-46o.3: see `open_vault_storage`'s doc comment.
    let vault_storage = open_vault_storage(&mut storage);
    mem_report::stage("storage");

    // The single persisted idle-power toggle (epic `ai-bitwarden-hw-key-194`)
    // covering both the screensaver and the deep-sleep tiers, loaded once here before
    // `storage` is moved into `BoardPlatform::new` below. Defaults to
    // enabled (screensaver on, matching every build before this setting
    // existed) if never explicitly saved.
    let idle_power = IdlePowerSetting::load(&storage);
    let bluetooth = BluetoothSetting::load(&storage);

    // The RX thread owns the receiver. Under `demo-seed` nothing reads the
    // vault it fills; the thread is there for `Ping` and `Reboot`.
    let descriptor = device_descriptor(boot_report, usb_mode);
    let receiver = SerialSyncReceiver::new(descriptor);
    // The RX thread is spawned before the vault is loaded: vault items are
    // small allocations in internal RAM, and a large vault would leave no 48K
    // block for its stack. The vault stays locked until it is seeded, so a
    // sync that completes meanwhile waits and then replaces the stored items
    // rather than being overwritten by them.
    #[cfg(not(feature = "demo-seed"))]
    let vault = receiver.vault_ref();
    #[cfg(not(feature = "demo-seed"))]
    let mut vault_seed = vault.lock().unwrap_or_else(std::sync::PoisonError::into_inner);

    #[cfg(feature = "fido-test-approve")]
    let test_fido = Some(Arc::clone(&fido));
    // `Some` only if something is reading the link.
    #[cfg_attr(not(feature = "usb-otg"), allow(unused_variables))]
    let served_link = shared_usb_link.filter(|link| {
        spawn_serial_sync_rx(
            receiver,
            Arc::clone(link),
            #[cfg(feature = "remote-verify")]
            injected,
            #[cfg(feature = "fido-test-approve")]
            test_fido,
        )
    });
    mem_report::stage("serial RX thread");

    // The next `demo-seed` boot seeds the placeholders again.
    #[cfg(feature = "demo-seed")]
    let (mut sync, initial_items) = {
        log::warn!("demo-seed feature ENABLED: vault seeded with placeholder credentials, not real synced data -- this build is a hardware-test aid only, never ship it as default");
        let mut sync = DemoSeedSyncSource { items: demo_vault_items() };
        let initial_items = sync.sync().expect("DemoSeedSyncSource::sync is Infallible");
        log::info!("demo-seed: sync produced {} placeholder item(s)", initial_items.len());
        (sync, initial_items)
    };

    let power = BoardPowerControl;
    // A sleep test on a desk would otherwise be vetoed by a bonded host.
    let ble = optional.ble && !(cfg!(feature = "sleep-test") && option_env!("BHK_SLEEP_TEST_NO_BLE").is_some());
    let mut platform = BoardPlatform::new(display, input, storage, vault_storage, power, Arc::clone(&fido), ble, bluetooth.enabled, served_link.clone());
    mem_report::stage("BLE");

    // After the RX thread, which must exist whatever happens here. NFC and the
    // battery reading sit out a crash loop together.
    match i2c {
        Some((bus, _)) if optional.nfc => {
            #[cfg(feature = "nfc")]
            nfc_task::spawn(Arc::clone(&bus), peripherals.nfc, Arc::clone(&fido));
            let authenticator = Arc::clone(&fido);
            // NFC mode waits for a tap: leave the bus to it. Never waits
            // for the authenticator.
            platform.set_battery(board::battery::spawn(bus, move || {
                authenticator.try_lock().is_ok_and(|auth| !auth.is_nfc_mode(bhk_core::fido::now_ms()))
            }));
        }
        Some((bus, false)) => board::battery::spawn_charger_keeper(bus),
        _ => {}
    }
    mem_report::stage("NFC");
    // Spawned here, ahead of the vault load, though it idles until composite
    // USB starts.
    #[cfg(feature = "usb-otg")]
    if let Some(link) = served_link.as_ref().filter(|_| composite) {
        fido_usb::spawn(fido, Arc::clone(link));
    }

    // Loaded last, after every task and BLE have their internal RAM; see
    // `bhk_core::vault_persistence` ("Boot-seeding") for why the receiver is
    // seeded and not only `App::new`. `initial_items` is what storage holds,
    // not `sync.sync()`: a sync that just landed must reach the run loop as a
    // change, or it is never persisted.
    #[cfg(not(feature = "demo-seed"))]
    let (mut sync, initial_items) = {
        let items = if optional.vault {
            bhk_core::vault_persistence::load(platform.vault_storage())
        } else {
            log::warn!("crash loop: the stored vault is not loaded this boot (it stays in storage)");
            Vec::new()
        };
        log::info!("loaded {} persisted vault item(s) from the vault partition", items.len());
        *vault_seed = items.iter().map(vault_item_to_credential).collect();
        drop(vault_seed);
        (SerialSyncSource::new(vault), items)
    };
    mem_report::stage("vault loaded");

    // PSRAM placement diagnostic (bead ai-bitwarden-hw-key-gty.9 PSRAM
    // follow-up): `App::new` allocates `bhk_core`'s `FrameBuffer565` (a
    // ~108,800-byte `Vec<Rgb565>`), which should auto-route to PSRAM once
    // it clears `CONFIG_SPIRAM_MALLOC_ALWAYSINTERNAL`'s 16KB threshold
    // (see `sdkconfig.defaults`'s PSRAM block) -- with NO code change to
    // `core` itself (it's just a plain `Vec` allocation through the
    // global allocator). `core::FrameBuffer565` doesn't expose its
    // backing pointer publicly (and per this bead's scope, `core` is not
    // touched), so this checks PSRAM free-size before/after the
    // allocation instead of a direct `esp_ptr_external_ram` pointer
    // check like `board::st7789_surface::DmaBuffer::new` does for
    // `band_bytes` -- an indirect but equally decisive signal: nothing
    // else `App::new` constructs comes close to 100KB, so a PSRAM
    // free-size drop of that size can only be this allocation.
    let psram_free_before = unsafe { esp_idf_svc::sys::heap_caps_get_free_size(esp_idf_svc::sys::MALLOC_CAP_SPIRAM) };
    let mut app = App::new(u32::from(DISPLAY_WIDTH), u32::from(DISPLAY_HEIGHT), initial_items);
    let psram_free_after = unsafe { esp_idf_svc::sys::heap_caps_get_free_size(esp_idf_svc::sys::MALLOC_CAP_SPIRAM) };
    let psram_drop = psram_free_before.saturating_sub(psram_free_after);
    log::info!(
        "psram free before App::new = {psram_free_before}, after = {psram_free_after} (dropped {psram_drop} bytes)"
    );
    assert!(
        psram_drop >= 100_000,
        "expected FrameBuffer565's ~108,800-byte allocation to come from PSRAM (CONFIG_SPIRAM_USE_MALLOC + \
         CONFIG_SPIRAM_MALLOC_ALWAYSINTERNAL threshold), but PSRAM free size only dropped by {psram_drop} bytes -- \
         it likely landed in internal DRAM instead, see bead ai-bitwarden-hw-key-gty.9's PSRAM follow-up"
    );

    // Bead ai-bitwarden-hw-key-gty.15: seed `App`'s live idle-power cell
    // from whatever was loaded above, so the Settings screen's "Screen
    // sleep" row reflects it (and can toggle it) from the very first
    // frame. `App::new` has no `Storage` access of its own (see its doc
    // comment) -- this is the one-time boot seed; `run` reads/persists it
    // live from here on (see that module's doc comment).
    app.set_idle_power(idle_power);
    app.set_bluetooth(bluetooth);
    // Serial commands can press buttons or answer FIDO prompts in this build:
    // say so on every screen.
    #[cfg(feature = "fido-test-approve")]
    app.set_test_build(true);

    // The PHY switch is the last init step: everything above (NFC included)
    // allocates as it does in a build without composite USB, and can still be
    // reached over USB-Serial-JTAG if it fails.
    #[cfg(feature = "usb-otg")]
    {
        // Without the RX thread nothing could reboot a composite device.
        let composite_link = served_link.filter(|_| composite);
        let usb_mode = if composite && composite_link.is_none() { "safe" } else { usb_mode };
        app.set_safe_usb(composite_link.is_none());
        if let Some(link) = composite_link {
            usb_composite::start(&link);
        }
        // SAFETY: reads a heap statistic.
        let internal_free = unsafe { esp_idf_svc::sys::heap_caps_get_free_size(esp_idf_svc::sys::MALLOC_CAP_INTERNAL) };
        log::info!("usb: mode={usb_mode} internal_free={internal_free}");
    }

    mem_report::stage("before main loop");
    log::info!("Entering main loop");
    // `Some(bhk_core::power::DEFAULT_IDLE_TIMEOUT)`/deep-sleep-armed-gated
    // `Option<Duration>`, NOT `idle_power.idle_timeout()`/
    // `.deep_sleep_timeout()` -- those bake in `idle_power.enabled` as it
    // was AT BOOT, which would make a later Settings-screen toggle
    // (disabled -> enabled) unable to ever re-enable the screensaver for
    // the rest of this run (the fixed argument would already be `None`).
    // `run` derives the live enabled/disabled gating itself, every
    // iteration, from `App::idle_power()` -- see its doc comment's "Live
    // idle-power gating" section.
    let deep_sleep_timeout = if bhk_core::power::DEEP_SLEEP_ARMED { Some(bhk_core::power::DEFAULT_DEEP_SLEEP_TIMEOUT) } else { None };
    // Long enough past the screensaver to still reflash the board.
    #[cfg(feature = "sleep-test")]
    let deep_sleep_timeout = deep_sleep_timeout.map(|_| Duration::from_secs(150));
    // Boot lines from before the USB switch never reach the host.
    let loaded_items = app.vault_items().len();
    let mut report_due = Some(Instant::now() + MEM_REPORT_AFTER);
    run(&mut platform, &mut app, &mut sync, FRAME_BUDGET, Some(bhk_core::power::DEFAULT_IDLE_TIMEOUT), deep_sleep_timeout, move || {
        if report_due.is_some_and(|due| Instant::now() >= due) {
            report_due = None;
            mem_report::stage("running");
            mem_report::stacks();
            log::info!("boot: woke by {}, {loaded_items} vault item(s) at boot", board::power::wake_cause());
        }
        true
    });

    Ok(())
}

/// **PHASE B/C hardware test harness for WS2** (bead `ai-bitwarden-hw-key-2ox.2`),
/// off by default behind the `usb-link-echo` cargo feature -- mirrors the
/// `demo-seed` feature's "opt-in hardware-test aid, never part of
/// `default`" pattern (see that feature's `Cargo.toml` doc comment), but
/// unlike `demo-seed` this REPLACES `main()` wholesale rather than
/// injecting into the normal app flow: the whole point of this harness is
/// to exercise `UsbSerialJtagLink` standalone, "not through the full app
/// run loop" (WS2 dispatch), so there is deliberately no
/// `BoardPlatform`/`App`/display/encoder/`bhk_core::run` involved here at
/// all -- just `Peripherals::take()` -> `UsbSerialJtagLink::new()` -> a
/// bare echo+heartbeat loop.
///
/// # What this proves (once run on real hardware)
///
/// Phase B (bead comments have the hardware evidence), per the WS2
/// dispatch's Phase B requirements:
/// 1. Host-writes-bytes -> device-reads-them -> echoes back RAW
///    (deliberately NOT `device_link`-framed): every chunk read via
///    `read_nonblocking` is written back verbatim, unframed. Kept
///    deliberately raw/unframed even after Phase C below wires up framed
///    logging, specifically so Phase C's hardware check can confirm a
///    pre-existing raw byte channel and the new framed `Log` channel
///    coexist on the same wire without corrupting each other -- see
///    Phase C's doc section.
/// 2. Device can proactively write bytes the host receives: originally a
///    hand-rolled `HEARTBEAT <n>\n` raw write (Phase B evidence), now
///    (Phase C) just a `log::info!` call -- which [`board::framed_log`]
///    turns into a proper `device_link::MessageType::Log` frame
///    automatically, so this doubles as Phase C's "device proactively
///    writes frames the host can decode" evidence.
/// 3. Flash + monitor still work after this driver is installed and
///    running: not demonstrated by this code -- requires actually
///    re-running `cargo run`/`espflash flash --monitor` against a board
///    already running this harness. See the bead's comments for that
///    evidence.
///
/// # Phase C: framed logging (bead `ai-bitwarden-hw-key-2ox.2`)
///
/// Installs [`board::framed_log`] instead of
/// `esp_idf_svc::log::EspLogger::initialize_default()`, so every
/// `log::info!`/`log::error!` call in this harness goes out as a framed
/// `device_link::MessageType::Log` message over the SAME
/// `UsbSerialJtagLink`, rather than raw ANSI-colored text sharing the
/// byte stream with real data -- see `board::framed_log`'s doc comment
/// for the Phase B evidence that motivated this. The `UsbSerialJtagLink`
/// is wrapped in `Arc<Mutex<_>>` ([`board::framed_log::SharedUsbLink`])
/// so the logger and this loop's own echo/heartbeat reads and writes
/// serialize through the same lock instead of each independently
/// (and unsafely) owning the driver.
///
/// **Lock-ordering note**: every block below that holds the `Mutex` guard
/// releases it *before* calling any `log::` macro. `FramedUsbLogger::log`
/// also locks the same `Mutex` -- calling a `log::` macro while already
/// holding the guard would self-deadlock on this non-reentrant
/// `std::sync::Mutex`.
///
/// Building this (compiling for xtensa) does NOT by itself confirm any of
/// the above -- see `board::usb_serial_link`'s doc comment on
/// "Hardware verification status", and this bead's comments for what has
/// and hasn't been confirmed on real hardware.
#[cfg(feature = "usb-link-echo")]
fn main() -> Result<(), EspError> {
    use crate::board::framed_log::SharedUsbLink;
    use crate::board::UsbSerialJtagLink;
    use esp_idf_hal::peripherals::Peripherals;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    esp_idf_svc::sys::link_patches();

    // Deliberately NOT `BoardPeripherals::take()`: this harness has no
    // display/encoder/storage to initialize, and taking only exactly what
    // it needs keeps it honestly "standalone, not through the full app",
    // per the WS2 dispatch. `BoardPeripherals::take()` (used by the
    // non-harness `main` above) also grabs `usb_serial`/`gpio19`/`gpio20`
    // for WS3b's later use, but the two `main`s are mutually exclusive
    // (`cfg(feature = "usb-link-echo")` vs. `cfg(not(...))`) so there is
    // no double-take conflict between them.
    let peripherals = Peripherals::take()?;

    let link = match UsbSerialJtagLink::new(peripherals.usb_serial, peripherals.pins.gpio19, peripherals.pins.gpio20) {
        Ok(link) => link,
        Err(e) => {
            // Can't install the framed logger without a working link --
            // fall back to the plain EspLogger so this failure is at
            // least visible as raw text, then loop forever re-reporting
            // it. Deliberately do NOT panic: a panic here reboots the
            // board (ESP-IDF's default panic handler), which would look
            // like a boot loop on the monitor rather than a clear,
            // readable error -- and per the WS2 dispatch, a failure here
            // (e.g. the console already owning this peripheral) is itself
            // a meaningful Phase B result to observe, not a bug to
            // recover from.
            esp_idf_svc::log::EspLogger::initialize_default();
            loop {
                log::error!("UsbSerialJtagLink::new FAILED: {e:?} -- driver install did not succeed, see bead ai-bitwarden-hw-key-2ox.2");
                std::thread::sleep(Duration::from_secs(2));
            }
        }
    };

    let shared: SharedUsbLink = Arc::new(Mutex::new(crate::board::UsbLink::new(link)));
    crate::board::framed_log::install(Arc::clone(&shared), log::LevelFilter::Info)
        .expect("framed_log::install must only be called once per process, and nothing else installs a logger first in this binary");

    log::info!("usb-link-echo harness starting (WS2 Phase B+C hardware check, bead ai-bitwarden-hw-key-2ox.2) -- this line itself is the first framed Log message");

    let mut buf = [0u8; 256];
    let mut last_heartbeat = Instant::now();
    let mut heartbeat_count: u64 = 0;
    let heartbeat_period = Duration::from_secs(1);

    loop {
        // Point 1: echo whatever the host sent, verbatim and RAW (not
        // device_link-framed -- see this fn's doc comment on why that's
        // deliberate). Lock is held only across the read/write calls
        // themselves, never across a `log::` call (see the doc comment's
        // lock-ordering note).
        let read_result = {
            let mut guard = shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.read_nonblocking(&mut buf)
        };
        match read_result {
            Ok(0) => {}
            Ok(n) => {
                log::info!("rx {n} byte(s): {:02x?}", &buf[..n]);
                let write_result = {
                    let mut guard = shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.write(&buf[..n])
                };
                if let Err(e) = write_result {
                    log::error!("echo write failed: {e:?}");
                }
            }
            Err(e) => log::error!("read_nonblocking failed: {e:?}"),
        }

        // Point 2: device-initiated write, independent of host input --
        // now just a log line, which `board::framed_log` turns into a
        // framed `MessageType::Log` message (Phase C evidence) instead of
        // Phase B's hand-rolled raw `HEARTBEAT` write.
        if last_heartbeat.elapsed() >= heartbeat_period {
            heartbeat_count += 1;
            let connected = {
                let guard = shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.is_connected()
            };
            log::info!("HEARTBEAT {heartbeat_count} connected={connected}");
            last_heartbeat = Instant::now();
        }

        // Not a render loop (no display here), but still yield instead of
        // busy-spinning `read_nonblocking` -- this is a background task
        // with nothing time-critical, and a tight spin would starve the
        // FreeRTOS idle task/watchdog for no benefit.
        std::thread::sleep(Duration::from_millis(10));
    }
}
