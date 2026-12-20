//! The render core: platform-free UI rendering and navigation built on
//! `embedded-graphics`, replacing the retired `gui`/`simple_gui` engines
//! (custom RGBA rasterizer, baked ASCII fonts, character-skip marquee
//! clipping — see
//! `.planning/decisions/2026-08-11-ui-framework-reuse-vs-rewrite.md`).
//!
//! Module map:
//! - [`framebuffer`]: the canonical Rgb565 in-RAM framebuffer
//!   ([`FrameBuffer565`]), the app core's single render output.
//! - [`widget`]: the retained-mode [`Widget`] trait, [`Action`], and
//!   [`FocusEvent`].
//! - [`chrome`]: fixed title/content/hint region layout
//!   ([`compute_chrome`]).
//! - [`list`]: [`VerticalList`], the one content widget this bead needs.
//! - [`menu`][]: [`MenuList`]/[`MenuItem`] (bead `ai-bitwarden-hw-key-gty.13`)
//!   — the chip-less, single-line action-row style used by the field
//!   action menu and the detail view's own Autofill row, kept deliberately
//!   separate from `list`'s two-line credential-row style.
//! - [`message`]: [`MessageView`] (bead `ai-bitwarden-hw-key-mwg`) — the
//!   shared "nothing to show here" widget (icon + headline + subline),
//!   promoted out of `credential_list_view.rs`'s content states so the
//!   Home menu's placeholder screens can reuse it too.
//! - [`confirm`]: [`ConfirmView`] (bead `ai-bitwarden-hw-key-gty.15`) — a
//!   self-contained destructive-confirmation screen (headline + a wrapped
//!   [`MenuList`]), used by the Settings screen's "Clear all items" flow.
//! - [`screen`]: [`Screen`], one entry in the navigation stack.
//! - [`navigator`]: [`Navigator`], owning the screen stack.
//! - [`secret_field`]: [`SecretField`] (bead `ai-bitwarden-hw-key-0v8.6`) —
//!   the masked/revealed password-value rendering primitive used by
//!   `crate::credential_detail_view::CredentialDetailView`.
//!
//! - [`theme`]: the M1 visual design language — the semantic color
//!   palette, per-role `u8g2-fonts` accessors, `open_iconic` icon
//!   codepoints, and the shared chip/selection drawing primitives (bead
//!   `ai-bitwarden-hw-key-0v8.8`). `screen`/`list`/`credential_list_view`
//!   render through this instead of `embedded-graphics`' built-in
//!   `MonoFont`/`WebColors`.
//!
//! What's deliberately NOT here yet (later beads, see the bead's explicit
//! out-of-scope list):
//! - Any `DisplaySurface`/`InputSource`/`Clock`/`Storage` *implementation*
//!   (those traits themselves are frozen in `crate::platform` from W1).

// `embedded-graphics` represents position as `Point` (`i32`) and extent as
// `Size` (`u32`) — a mismatch baked into the upstream library, not
// introduced here. Converting between the two throughout a layout/render
// module is therefore idiomatic embedded-graphics usage, not sloppiness;
// every display this project targets is a few hundred pixels per side, so
// none of these conversions can realistically wrap, truncate, or lose a
// sign. Allowed at the module level rather than peppering every call site.
#![allow(
    clippy::cast_possible_wrap,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

pub mod chrome;
pub mod confirm;
pub mod framebuffer;
pub mod list;
pub mod menu;
pub mod message;
pub mod navigator;
pub mod screen;
pub mod secret_field;
pub mod theme;
pub mod widget;

pub use chrome::{compute_chrome, ChromeLayout};
pub use confirm::ConfirmView;
pub use framebuffer::FrameBuffer565;
pub use list::{ListItem, VerticalList, ROW_HEIGHT};
pub use menu::{MenuItem, MenuList};
pub use message::MessageView;
pub use navigator::Navigator;
pub use screen::{Redraw, Screen};
pub use secret_field::{SecretField, MASK_GLYPH_COUNT};
pub use widget::{Action, ChromeContribution, ChromeStatus, FocusEvent, Widget};
