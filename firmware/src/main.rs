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
//! `main` for the wiring. Until a sync actually lands, the vault is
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

// `SyncSource`: needed whenever `usb-link-echo` is off (the default
// `main`'s call to `SerialSyncSource::sync()` -- the trait must be in
// scope to call its method), OR whenever `demo-seed` is on regardless of
// `usb-link-echo` (`DemoSeedSyncSource`'s `impl SyncSource`; though
// combining `demo-seed` with `usb-link-echo` is not a meaningful
// configuration in practice, since `usb-link-echo` replaces `main`
// wholesale and never looks at any `SyncSource`).
#[cfg(any(not(feature = "usb-link-echo"), feature = "demo-seed"))]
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
use bhk_core::{run, App, IdlePowerSetting};
// Bead ai-bitwarden-hw-key-46o.3: brings `Storage::remove` into scope for
// the one-shot stale-NVS-key cleanup call below (`storage.remove(...)`) --
// `NvsStorage` implements the trait but doesn't inherently expose its
// methods without it in scope.
#[cfg(not(feature = "usb-link-echo"))]
use bhk_core::platform::Storage;
#[cfg(not(feature = "usb-link-echo"))]
use esp_idf_svc::nvs::EspDefaultNvsPartition;
use esp_idf_svc::sys::EspError;

#[cfg(not(feature = "usb-link-echo"))]
use crate::board::{
    BoardPeripherals, BoardPlatform, BoardPowerControl, NvsStorage, RotaryEncoderInput, St7789Surface, VaultBlobStorage, DISPLAY_HEIGHT,
    DISPLAY_WIDTH,
};

// WS3b (bead ai-bitwarden-hw-key-2ox.3): only the TRUE default build
// (neither `usb-link-echo` nor `demo-seed`) constructs a real
// `UsbSerialJtagLink`/`SerialSyncReceiver`/`SerialSyncSource` -- the
// `demo-seed` hardware-test aid stays exactly as it was pre-WS3b (plain
// `EspLogger`, `DemoSeedSyncSource`, no serial transport at all), so these
// are gated out of that build too rather than just `usb-link-echo`.
#[cfg(not(any(feature = "usb-link-echo", feature = "demo-seed")))]
use std::sync::{Arc, Mutex};
#[cfg(not(any(feature = "usb-link-echo", feature = "demo-seed")))]
use std::time::Instant;
#[cfg(not(any(feature = "usb-link-echo", feature = "demo-seed")))]
use device_link::DeviceDescriptor;
#[cfg(not(any(feature = "usb-link-echo", feature = "demo-seed")))]
use serial_sync::{encode_reply, SerialSyncReceiver, SerialSyncSource};
#[cfg(not(any(feature = "usb-link-echo", feature = "demo-seed")))]
use crate::board::{framed_log, UsbSerialJtagLink};

// WS5 (bead ai-bitwarden-hw-key-2ox.5), gated the same way as the WS3b
// imports directly above PLUS the off-by-default `remote-verify` feature:
// the agent verify-seam only wires into the true-default (neither
// `usb-link-echo` nor `demo-seed`) build's real serial-sync RX thread --
// layering it onto `demo-seed` (no RX thread, no real link) or
// `usb-link-echo` (a wholly separate, unrelated `main`) would have nothing
// to route InputInject/FramebufferRequest frames through, mirroring why
// those two features are already "not a meaningful configuration together"
// elsewhere in this file.
#[cfg(all(feature = "remote-verify", not(any(feature = "usb-link-echo", feature = "demo-seed"))))]
use std::collections::VecDeque;
#[cfg(all(feature = "remote-verify", not(any(feature = "usb-link-echo", feature = "demo-seed"))))]
use bhk_core::NavIntent;
#[cfg(all(feature = "remote-verify", not(any(feature = "usb-link-echo", feature = "demo-seed"))))]
use device_link::Decoder;
#[cfg(all(feature = "remote-verify", not(any(feature = "usb-link-echo", feature = "demo-seed"))))]
use crate::board::remote_verify::{self, CompositeInput};

/// ~30fps, matching the emulator's `FRAME_BUDGET` — no product reason yet
/// for the two to differ (no animation, nothing latency-sensitive in this
/// bead's credential-list shell).
#[cfg(not(feature = "usb-link-echo"))]
const FRAME_BUDGET: Duration = Duration::from_millis(33);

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
/// this" flag. Both steps are factored out of `main` to keep that
/// function's line count down (`clippy::too_many_lines`), not because
/// either is reused anywhere.
///
/// # Panics
///
/// Panics if no partition named `"vault"` exists in the flashed
/// partition table (see [`VaultBlobStorage::new`]'s docs) -- an
/// unrecoverable misconfiguration (built/flashed against a
/// `partitions.csv` missing bead ai-bitwarden-hw-key-46o.2's entry), not
/// something to silently degrade around, mirroring how `main` already
/// treats other failed hardware/config init as a boot failure.
#[cfg(not(feature = "usb-link-echo"))]
fn open_vault_storage(storage: &mut NvsStorage) -> VaultBlobStorage {
    if let Err(e) = storage.remove(bhk_core::vault_persistence::VAULT_STORAGE_KEY) {
        log::warn!("failed to remove stale NVS '{}' key: {e:?}", bhk_core::vault_persistence::VAULT_STORAGE_KEY);
    }

    VaultBlobStorage::new().expect(
        "failed to open the 'vault' partition -- see VaultBlobStorage::new's docs (bead ai-bitwarden-hw-key-46o.3): likely built/flashed against a partitions.csv missing the 46o.2 'vault' entry",
    )
}

// The following (through `write_reply_with_retry`) back BOTH
// `serial_sync_rx_loop` variants below (default and `remote-verify`) --
// gated on the same "either variant is actually compiled" condition as
// their union, so a `usb-link-echo`/`demo-seed` build (neither variant
// compiled) doesn't trip a dead-code warning over unused helpers.
#[cfg(not(any(feature = "usb-link-echo", feature = "demo-seed")))]
/// How long a single `write_timeout` attempt waits for TX ring-buffer
/// space before [`write_reply_with_retry`] releases the link lock and
/// retries. Mirrors `remote_verify::capture_handler`'s
/// `WRITE_ATTEMPT_TIMEOUT_MS` (same underlying hazard).
const REPLY_WRITE_ATTEMPT_TIMEOUT_MS: u64 = 50;

#[cfg(not(any(feature = "usb-link-echo", feature = "demo-seed")))]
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
#[cfg(not(any(feature = "usb-link-echo", feature = "demo-seed")))]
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

/// The device-side half of WS3b's serial-sync RX loop (bead
/// `ai-bitwarden-hw-key-2ox.3`): feeds bytes read off the shared
/// `UsbSerialJtagLink` into `receiver.feed`, and writes back whatever
/// `SyncReply`s that produces.
///
/// Runs on a dedicated thread (spawned by `main` below with a generous
/// stack -- CBOR decode/chunk-reassembly is stack-heavier than it looks in
/// an unoptimized debug build; recall the detail-view stack overflow, bead
/// `ai-bitwarden-hw-key-1k8`) rather than inline in the render loop:
/// `receiver.feed` can block on nothing itself, but this keeps a slow or
/// misbehaving host completely decoupled from frame timing regardless.
///
/// `link` is locked ONLY around the `read_nonblocking`/`write_timeout`
/// calls themselves, never across `receiver.feed` -- the same
/// lock-ordering rule the `usb-link-echo` harness's loop documents (this
/// link is also shared with `board::framed_log`'s logger, and `feed`
/// never logs internally today, but keeping the lock scope minimal here
/// is the correct discipline regardless of what happens to log inside
/// `feed` later).
#[cfg(all(not(feature = "remote-verify"), not(any(feature = "usb-link-echo", feature = "demo-seed"))))]
fn serial_sync_rx_loop(mut receiver: SerialSyncReceiver, link: framed_log::SharedUsbLink) -> ! {
    // 2048, not 512 (ai-bitwarden-hw-key-1u9): matches
    // `board::usb_serial_link::RX_BUFFER_SIZE`'s reasoning -- a single
    // `read_nonblocking` this large can drain a whole `SyncChunk` in one
    // go instead of needing several 10ms ticks to catch up with a burst
    // multi-KB sync push.
    let mut buf = [0u8; 2048];
    loop {
        // Inner loop: drain the USB-Serial-JTAG driver's RX ring buffer
        // completely before sleeping, instead of one `read_nonblocking`
        // per 10ms tick regardless of how much is queued. Investigating
        // ai-bitwarden-hw-key-1u9 found that a single-read-per-tick cadence
        // can't keep up with an unpaced multi-KB host write_all at USB
        // speeds even with a larger ring buffer -- draining fully each
        // time this thread gets to run closes that gap. `receiver.feed` is
        // still called at least once per outer tick even when nothing was
        // read (bytes = `&[]`), preserving the original per-tick stalled-
        // transfer timeout check (`SerialSyncReceiver::tick`, invoked
        // inside `feed`) exactly as before this change.
        loop {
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

            for reply in receiver.feed(bytes, Instant::now()) {
                let frame = encode_reply(&reply);
                write_reply_with_retry(&link, &frame);
            }

            if drained {
                break;
            }
        }

        // Not a render loop, but still yield instead of busy-spinning
        // `read_nonblocking` -- mirrors the `usb-link-echo` harness's own
        // loop for the same reason (don't starve the FreeRTOS idle
        // task/watchdog for no benefit).
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// WS5 (`remote-verify` feature, bead ai-bitwarden-hw-key-2ox.5)'s
/// replacement RX loop: owns ONE `device_link::Decoder` itself (instead of
/// relying on `SerialSyncReceiver::feed`'s internal one) so the same byte
/// stream can carry both real sync frames and the agent verify-seam's
/// `InputInject` frames without double-decoding:
/// - `InputInject` -> `remote_verify::inject_handler`
/// - `FramebufferRequest` -> logged and ignored (see the doc comment on
///   that match arm below -- capture is DEFERRED, bead
///   ai-bitwarden-hw-key-zmu, after reboot-looping real hardware)
/// - every other message type -> `receiver.handle_frame` (the sync
///   protocol), so a NEW sync message type added later never needs an
///   edit here -- exactly as `feed`'s own decode loop already worked
///   before this split.
///
/// `receiver.tick(now)` drives the sync timeout every loop iteration,
/// exactly like `feed`'s internal timeout check did before this seam
/// pulled decoding out from under the receiver -- see
/// `serial_sync_core::SerialSyncReceiver::tick`'s doc comment for why that
/// split is non-breaking for every other caller of `feed`.
#[cfg(all(feature = "remote-verify", not(any(feature = "usb-link-echo", feature = "demo-seed"))))]
fn serial_sync_rx_loop(
    mut receiver: SerialSyncReceiver,
    link: framed_log::SharedUsbLink,
    injected: std::sync::Arc<std::sync::Mutex<VecDeque<NavIntent>>>,
) -> ! {
    // 2048, not 512 (ai-bitwarden-hw-key-1u9): see the non-`remote-verify`
    // `serial_sync_rx_loop` above for the full rationale -- same USB RX
    // drain-rate constraint applies to this variant's byte source.
    let mut buf = [0u8; 2048];
    let mut decoder = Decoder::new();
    loop {
        // Inner loop: drain the RX ring buffer fully each outer tick
        // instead of one read per tick, for the same reason as the
        // non-`remote-verify` loop above. `receiver.tick` (and a decode
        // pass) still runs at least once per outer tick even when nothing
        // was read, preserving the original per-tick timeout-check
        // cadence.
        loop {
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

            let mut replies = Vec::new();
            if let Some(reply) = receiver.tick(Instant::now()) {
                replies.push(reply);
            }

            decoder.feed(bytes);
            while let Some(result) = decoder.poll() {
                let Ok(frame) = result else {
                    // Framing-layer noise the decoder already resyncs past on
                    // its own -- same absorption `feed`'s own decode loop
                    // always did.
                    continue;
                };
                match frame.msg_type {
                    device_link::MessageType::InputInject => {
                        remote_verify::inject_handler(&frame.payload, &injected);
                    }
                    device_link::MessageType::FramebufferRequest => {
                        // Capture DEFERRED (bead ai-bitwarden-hw-key-zmu): an
                        // earlier version of this arm called
                        // `remote_verify::capture_handler`, which reboot-looped
                        // a real T-Embed CC1101 even after a write-path fix
                        // (bead ai-bitwarden-hw-key-2ox.5's on-hardware
                        // findings -- see that function's doc comment). A
                        // FramebufferRequest must never be able to crash or
                        // reboot-loop the device, so this is now a deliberate,
                        // safe no-op: log and move on. The injection seam
                        // above is unaffected.
                        log::info!(
                            "remote-verify: FramebufferRequest received but capture is deferred (bead ai-bitwarden-hw-key-zmu) -- ignoring"
                        );
                    }
                    _ => {
                        if let Some(reply) = receiver.handle_frame(&frame, Instant::now()) {
                            replies.push(reply);
                        }
                    }
                }
            }

            for reply in replies {
                let frame = encode_reply(&reply);
                write_reply_with_retry(&link, &frame);
            }

            if drained {
                break;
            }
        }

        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(not(feature = "usb-link-echo"))]
fn main() -> Result<(), EspError> {
    // It is necessary to call this function once. Otherwise some patches to the runtime
    // implemented by esp-idf-sys might not link properly. See https://github.com/esp-rs/esp-idf-template/issues/71
    esp_idf_svc::sys::link_patches();

    let peripherals = BoardPeripherals::take()?;

    // Install the framed-log sink (WS3b, bead ai-bitwarden-hw-key-2ox.3)
    // BEFORE the first `log::info!` call below: `log::set_logger` may only
    // succeed once per process, so whichever logger wins that race is what
    // every later `log::` call in this binary goes through -- there is no
    // switching loggers mid-boot. Using `EspLogger` (raw console text) for
    // the default build would corrupt the framed byte stream real sync
    // traffic needs (see `board::framed_log`'s doc comment for the Phase B
    // hardware evidence that motivated this), so `link_patches()` and
    // `BoardPeripherals::take()` above are deliberately the only things
    // that run before this point -- neither one logs.
    //
    // Only the TRUE default build (`demo-seed` off too) installs the
    // framed sink / touches the USB-Serial-JTAG peripheral at all --
    // `demo-seed` is a credential-list-scrolling hardware-test aid with no
    // sync transport of its own (unchanged by WS3b), so it keeps the plain
    // `EspLogger` it always used.
    #[cfg(not(feature = "demo-seed"))]
    let shared_usb_link: Option<framed_log::SharedUsbLink> =
        match UsbSerialJtagLink::new(peripherals.usb_serial, peripherals.usb_d_minus, peripherals.usb_d_plus) {
            Ok(link) => {
                let shared: framed_log::SharedUsbLink = Arc::new(Mutex::new(link));
                framed_log::install(Arc::clone(&shared), log::LevelFilter::Info).expect(
                    "framed_log::install must only be called once per process, and nothing else installs a logger first in this binary",
                );
                Some(shared)
            }
            Err(e) => {
                // Can't frame logs over a link that failed to install --
                // fall back to plain-text `EspLogger` so this failure is at
                // least visible on the monitor, mirroring the
                // `usb-link-echo` harness's own fallback (see that `fn
                // main`'s doc comment). Vault sync is simply unavailable
                // for the rest of this boot (no RX thread is spawned
                // below, and `SerialSyncSource` never sees anything land in
                // its shared vault); the app still starts with an honestly
                // empty vault, matching this module's doc comment.
                esp_idf_svc::log::EspLogger::initialize_default();
                log::error!(
                    "UsbSerialJtagLink::new FAILED: {e:?} -- vault sync unavailable this boot, see bead ai-bitwarden-hw-key-2ox.3"
                );
                None
            }
        };
    #[cfg(feature = "demo-seed")]
    esp_idf_svc::log::EspLogger::initialize_default();

    log::info!("Bitwarden HW Key - T-Embed firmware starting");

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

    let input = RotaryEncoderInput::new(peripherals.encoder_pin_a, peripherals.encoder_pin_b, peripherals.encoder_button)?;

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

    let nvs_partition = EspDefaultNvsPartition::take()?;
    let mut storage = NvsStorage::new(nvs_partition)?;
    // Bead ai-bitwarden-hw-key-46o.3: see `open_vault_storage`'s doc comment.
    let vault_storage = open_vault_storage(&mut storage);

    // The single persisted idle-power toggle (epic `ai-bitwarden-hw-key-194`)
    // covering both the screensaver and (once armed -- see `bhk_core::
    // power::DEEP_SLEEP_ARMED`) deep-sleep tiers, loaded once here before
    // `storage` is moved into `BoardPlatform::new` below. Defaults to
    // enabled (screensaver on, matching every build before this setting
    // existed) if never explicitly saved.
    let idle_power = IdlePowerSetting::load(&storage);

    // Bead ai-bitwarden-hw-key-dh9 (reads from `vault_storage`, not
    // `storage`/NVS, since 46o.3): the persisted vault, loaded once here
    // (before `vault_storage` moves) so the real (non-`demo-seed`) sync
    // wiring below can seed `SerialSyncReceiver` with it before the very
    // first `sync.sync()` call -- see `bhk_core::vault_persistence`'s
    // module doc ("Boot-seeding, not just `App::new`'s `initial_items`")
    // for why seeding the receiver, not just passing this to `App::new`,
    // is required. Empty if nothing was ever persisted. Gated off under
    // `demo-seed`, which always shows fixed placeholder credentials
    // regardless of what's persisted (see `DemoSeedSyncSource`'s doc).
    #[cfg(not(feature = "demo-seed"))]
    let persisted_vault_items = bhk_core::vault_persistence::load(&vault_storage);
    #[cfg(not(feature = "demo-seed"))]
    log::info!("loaded {} persisted vault item(s) from the vault partition", persisted_vault_items.len());

    // `BoardPowerControl::on_external_power` reads USB connection state off
    // the same shared link the framed logger/serial-sync RX thread already
    // hold. `None` under `demo-seed` -- that build never touches the
    // USB-Serial-JTAG peripheral at all (see its own doc comment above), so
    // there is no link to check; `BoardPowerControl` treats that as "assume
    // connected" (fail-safe -- see its doc comment).
    #[cfg(not(feature = "demo-seed"))]
    let power_usb_link = shared_usb_link.clone();
    #[cfg(feature = "demo-seed")]
    let power_usb_link: Option<crate::board::framed_log::SharedUsbLink> = None;

    // `initial_items` is pulled from `sync.sync()` up front (matching
    // exactly how `emulator/src/main.rs` seeds `App::new` from its
    // `PushSyncSource`), not handed to `App::new` independently of
    // `sync` -- see `DemoSeedSyncSource`'s doc comment for why that
    // distinction matters: `App::new`'s constructor argument alone does
    // NOT survive the run loop's first `app.step(sync)` call.
    #[cfg(feature = "demo-seed")]
    let (mut sync, initial_items) = {
        log::warn!("demo-seed feature ENABLED: vault seeded with placeholder credentials, not real synced data -- this build is a hardware-test aid only, never ship it as default");
        let mut sync = DemoSeedSyncSource { items: demo_vault_items() };
        let initial_items = sync.sync().expect("DemoSeedSyncSource::sync is Infallible");
        log::info!("demo-seed: sync produced {} placeholder item(s)", initial_items.len());
        (sync, initial_items)
    };
    // WS3b (bead ai-bitwarden-hw-key-2ox.3): the real vault-sync transport,
    // replacing the always-empty `NoSyncSource` placeholder this branch
    // used to construct. `SerialSyncReceiver` (WS3a, host-unit-tested) is
    // a pure byte-fed state machine that never touches the wire itself --
    // `serial_sync_rx_loop` above, run on its own dedicated thread, is what
    // feeds it real bytes off `UsbSerialJtagLink` and writes its replies
    // back. `SerialSyncSource`, built from the same shared vault handle
    // (`receiver.vault_ref()`), is what `bhk_core::run` below actually
    // polls each frame -- exactly the `SyncServer`/`PushSyncSource` split
    // `emulator` already uses, just with the receiver playing the
    // `SyncServer` role.
    #[cfg(not(feature = "demo-seed"))]
    let (mut sync, initial_items) = {
        let descriptor = DeviceDescriptor {
            name: "Lilygo T-Embed CC1101".to_string(),
            fw_version: env!("CARGO_PKG_VERSION").to_string(),
            panel_w: DISPLAY_WIDTH,
            panel_h: DISPLAY_HEIGHT,
            ..Default::default()
        };
        let mut receiver = SerialSyncReceiver::new(descriptor);
        // Bead ai-bitwarden-hw-key-dh9: seed the receiver's shared vault
        // BEFORE anything reads from it -- see `persisted_vault_items`'s
        // doc comment above and `bhk_core::vault_persistence`'s module
        // doc for why this can't just be `App::new`'s `initial_items`
        // instead.
        receiver.seed_vault(persisted_vault_items.iter().map(vault_item_to_credential).collect());
        let mut sync = SerialSyncSource::new(receiver.vault_ref());
        let initial_items = sync.sync().expect("SerialSyncSource::sync is Infallible");

        if let Some(link) = shared_usb_link.clone() {
            // Generous stack (recall bead ai-bitwarden-hw-key-1k8's main-task
            // stack overflow): this board has hundreds of KB of SRAM free,
            // so a dedicated 48 KiB stack for this thread is cheap
            // insurance, not a tightly tuned minimum. This is a SEPARATE
            // FreeRTOS task stack from `CONFIG_ESP_MAIN_TASK_STACK_SIZE`
            // (the render/app-loop task `1k8` raised to 32768) -- the two
            // don't share a budget.
            //
            // WS5 (`remote-verify` feature): the RX thread additionally
            // owns the `injected` `Arc` (moved here, not cloned again --
            // `input` above already holds its own clone) so it can route
            // InputInject frames to it.
            #[cfg(feature = "remote-verify")]
            let spawn_result = std::thread::Builder::new()
                .name("serial-sync-rx".into())
                .stack_size(48 * 1024)
                .spawn(move || serial_sync_rx_loop(receiver, link, injected));
            #[cfg(not(feature = "remote-verify"))]
            let spawn_result = std::thread::Builder::new()
                .name("serial-sync-rx".into())
                .stack_size(48 * 1024)
                .spawn(move || serial_sync_rx_loop(receiver, link));

            spawn_result.expect("failed to spawn the serial-sync RX thread");
        } else {
            log::warn!(
                "no USB-Serial-JTAG link available -- serial vault sync will never receive anything this boot"
            );
        }

        (sync, initial_items)
    };

    let mut platform = BoardPlatform::new(display, input, storage, vault_storage, BoardPowerControl::new(power_usb_link));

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
    // `frame_bytes` -- an indirect but equally decisive signal: nothing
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
    run(&mut platform, &mut app, &mut sync, FRAME_BUDGET, Some(bhk_core::power::DEFAULT_IDLE_TIMEOUT), deep_sleep_timeout, || true);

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

    let shared: SharedUsbLink = Arc::new(Mutex::new(link));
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
