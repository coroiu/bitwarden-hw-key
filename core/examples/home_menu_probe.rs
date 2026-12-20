//! Throwaway manual-verification helper (bead `ai-bitwarden-hw-key-mwg`,
//! the Home/main-menu information architecture): drives the *real*
//! `bhk_core::App` through Home -> Vault -> (back to) Home -> a stub
//! screen -> back, dumping each state to a zoomed PNG for a human/agent to
//! eyeball against the approved ADR/design session. Follows the same
//! "example dumps a PNG" convention as `detail_view_probe.rs`/
//! `m1_design_language.rs`.
//!
//! Run with: `cargo run -p bhk-core --example home_menu_probe --target <host-triple>`
//! Writes `home_01_root.png`, `home_02_vault.png`, `home_03_stub.png`,
//! `home_04_back_to_home.png` to the current directory, each upscaled 3x
//! (nearest-neighbor) from the native 320x170 framebuffer.

use bhk_core::render::FrameBuffer565;
use bhk_core::{App, NavIntent};
use uuid::Uuid;

const ZOOM: u32 = 3;
const WIDTH: u32 = 320;
const HEIGHT: u32 = 170;

fn item(name: &str, username: &str) -> bhk_core::VaultItem {
    bhk_core::VaultItem {
        id: Uuid::new_v4(),
        name: name.to_string(),
        username: username.to_string(),
        password: "hunter2".to_string(),
        uri: None,
        notes: None,
        passkeys: Vec::new(),
    }
}

fn main() {
    let items = vec![
        item("GitHub", "octocat@example.com"),
        item("Amazon Web Services", "andreas@bitwarden.com"),
        item("Postgres (prod)", "admin"),
    ];
    let mut app = App::new(WIDTH, HEIGHT, items);

    // 1. Fresh App: Home is the root, Vault (item 0) is default-focused.
    dump_zoomed_png(app.render(), "home_01_root.png");
    println!("navigator_depth after App::new: {}", app.navigator_depth());

    // 2. Activate -> pushes the vault list (depth 2).
    app.handle_input(vec![NavIntent::Activate]);
    dump_zoomed_png(app.render(), "home_02_vault.png");
    println!("navigator_depth after Activate (Home -> Vault): {}", app.navigator_depth());

    // 3. Back out to Home, rotate to the "Pair device" stub, activate it.
    app.handle_input(vec![NavIntent::Back]);
    app.handle_input(vec![NavIntent::Next]); // Vault -> Pair device
    app.handle_input(vec![NavIntent::Activate]);
    dump_zoomed_png(app.render(), "home_03_stub.png");
    println!("navigator_depth after entering the Pair device stub: {}", app.navigator_depth());

    // 4. Back out of the stub, all the way to Home; prove root Back is a no-op.
    app.handle_input(vec![NavIntent::Back]);
    dump_zoomed_png(app.render(), "home_04_back_to_home.png");
    println!("navigator_depth after backing out of the stub: {}", app.navigator_depth());

    app.handle_input(vec![NavIntent::Back]); // root Back: must be a no-op
    println!("navigator_depth after Back on the Home root (must be unchanged): {}", app.navigator_depth());
}

fn dump_zoomed_png(framebuffer: &FrameBuffer565, path: &str) {
    use embedded_graphics::prelude::RgbColor;

    let width = framebuffer.width();
    let height = framebuffer.height();
    let mut image = image::RgbImage::new(width, height);

    for pixel in framebuffer.pixels() {
        let point = pixel.0;
        let color = pixel.1;
        #[allow(clippy::cast_sign_loss)]
        image.put_pixel(
            point.x as u32,
            point.y as u32,
            image::Rgb([color.r() << 3, color.g() << 2, color.b() << 3]),
        );
    }

    let zoomed = image::imageops::resize(&image, width * ZOOM, height * ZOOM, image::imageops::FilterType::Nearest);
    zoomed.save(path).expect("failed to write PNG");
}
