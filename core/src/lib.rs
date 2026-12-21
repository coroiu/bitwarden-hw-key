//! Platform-free application core.
//!
//! This crate is the compiler-enforced portability boundary: it must never
//! depend on `esp-idf-*`, `minifb`, `tiny_http`, `ssd1306`, or any other
//! platform-specific crate (see `Cargo.toml`). `firmware` and `emulator`
//! both depend on this crate and implement its trait seams.
//!
//! Current contents:
//! - [`vault_item::VaultItem`]: the credential view-model, migrated out of
//!   the old single-crate `credentials` module.
//! - [`input`]: the frozen `NavIntent` semantic input vocabulary (W1).
//! - [`platform`]: the `DisplaySurface`/`InputSource`/`Clock`/`Storage`/
//!   `Platform` trait seams (W1), with no implementations yet.
//! - [`sync_source::SyncSource`]: the `sync() -> Vec<VaultItem>` trait
//!   seam (W9). `PushSyncSource` (the concrete impl wrapping the HTTP+CBOR
//!   push protocol) lives in `emulator::desktop`, not here — this crate
//!   only defines the seam. See the module docs for why the trait has no
//!   `unlock()`, unlike the original ADR sketch.
//! - [`render`]: the render core (W3) — `FrameBuffer565`,
//!   `Widget`/`Action`/`FocusEvent`, `Screen`/`Navigator`, chrome layout,
//!   and the `VerticalList` widget.
//! - [`vault_store::VaultStore`] (M1): the App-owned, authoritative
//!   credential state (items + derived `SyncStatus`), shared with domain
//!   widgets via `Rc<RefCell<VaultStore>>` so a sync never has to rebuild
//!   the `Navigator` to be reflected on screen. See
//!   `.planning/decisions/2026-08-12-m1-vault-store-data-ownership.md`.
//! - [`credential_list_view::CredentialListView`] (M1, bead
//!   `ai-bitwarden-hw-key-0v8.4`): the real, `VaultStore`-backed root
//!   credential list widget — id-based selection (survives
//!   reorder/insert/delete), empty/waiting/error content states, a
//!   right-edge scrollbar, and a focused-row accent block. No longer the
//!   app root as of bead `ai-bitwarden-hw-key-mwg` (see [`home_menu`]) —
//!   it now nests one level under Home.
//! - [`home_menu::HomeMenu`] (bead `ai-bitwarden-hw-key-mwg`, the Home/
//!   main-menu information architecture): the new app-root widget — three
//!   fixed rows (Vault/Pair device/Settings), a live Vault-credential-count
//!   sublabel, and index-keyed row activation.
//! - [`credential_detail_view::CredentialDetailView`] (M1, bead
//!   `ai-bitwarden-hw-key-0v8.6`): the credential detail screen pushed by
//!   `CredentialListView`'s `on_activate` seam — a single-container
//!   focusable widget managing field focus (USERNAME/PASSWORD/WEBSITE/
//!   NOTES) internally, reading the credential live by id from the
//!   `VaultStore`, with a "gone" state if it's deleted upstream while
//!   viewing.
//! - [`app::App`]: the platform-free application state — a `Navigator`,
//!   built once, over a `VaultStore`-backed root credential list that
//!   `App::step` keeps live-updated in place, wired to push a
//!   `CredentialDetailView` on activation.
//! - [`run::run`]: the unified, `Platform`-generic main loop (W7, this
//!   bead) that drives an `App` — the one loop shared by all three run
//!   modes (headless, windowed, real-target).
//! - [`power`] (epic `ai-bitwarden-hw-key-dje`, extended by epic
//!   `ai-bitwarden-hw-key-194`): [`power::DEFAULT_IDLE_TIMEOUT`] (the
//!   idle-screensaver timeout, `Ta`) plus, as of `194`,
//!   [`power::DEFAULT_DEEP_SLEEP_TIMEOUT`] (`Tb`) and
//!   [`power::IdlePowerSetting`] (the single persisted toggle covering
//!   both power tiers) and [`platform::PowerControl`] (the 6th `Platform`
//!   capability the deep-sleep tier is actuated through).
//! - [`vault_persistence`] (bead `ai-bitwarden-hw-key-194`'s follow-up,
//!   `ai-bitwarden-hw-key-dh9`): plaintext CBOR persistence of the synced
//!   vault via the `Storage` trait, mirroring `power::IdlePowerSetting`'s
//!   pattern -- `crate::run::run` saves on every `App::step` that reports
//!   the item set changed; firmware/emulator `main.rs` load it at boot.
//!

//! The old GUI rendering engines (`gui`/`simple_gui`) that used to live,
//! duplicated, in `firmware` and `emulator` are retired as of this bead —
//! [`app`]/[`run`] plus the render core are their replacement, wired into
//! both binaries.
//!
//! See: .planning/decisions/2026-08-11-portability-boundary-and-workspace-split.md

pub mod app;
pub mod battery;
pub mod battery_view;
pub mod bluetooth;
pub mod charger;
pub mod credential_detail_view;
pub mod credential_list_view;
pub mod fido;
pub mod fido_request_view;
pub mod home_menu;
pub mod input;
pub mod nvs_word;
pub mod passkeys_view;
pub mod pin_entry;
pub mod platform;
pub mod power;
pub mod render;
pub mod run;
pub mod security_view;
pub mod settings_view;
pub mod storage_recovery;
pub mod sync_source;
pub mod vault_item;
pub mod vault_persistence;
pub mod vault_store;

pub use app::App;
pub use battery::{BatteryReading, ChargeState};
pub use credential_detail_view::CredentialDetailView;
pub use credential_list_view::CredentialListView;
pub use home_menu::HomeMenu;
pub use fido::{FidoLink, NoFido};
pub use input::NavIntent;
pub use bluetooth::BluetoothSetting;
pub use power::{IdlePowerSetting, DEFAULT_DEEP_SLEEP_TIMEOUT, DEFAULT_IDLE_TIMEOUT};
pub use run::run;
pub use settings_view::SettingsView;
pub use sync_source::SyncSource;
pub use vault_item::{VaultItem, VaultPasskey};
pub use vault_store::{SyncStatus, VaultStore};
