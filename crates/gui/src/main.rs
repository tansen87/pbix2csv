//! pbix2csv 桌面端 (CPUI).

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod paths;
mod preview;
mod theme;
mod ui;
mod ui_settings;
mod win_frame;
mod worker;

use cpui::{Appearance, Bitmap, Options};

fn main() -> Result<(), cpui::Error> {
    let state = app::AppState::new();
    let dark = state.dark;
    let icon = Bitmap::from_png(include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/p2c_icon.png"
    )))
    .expect("应用图标解码失败");
    let options = Options::new("pbix2csv")
        .size(1040, 720)
        .min_size(880, 560)
        .centered()
        .decorations(false)
        .icon(icon)
        .appearance(if dark {
            Appearance::Dark
        } else {
            Appearance::Light
        })
        .themes(theme::warm_light(), theme::warm_dark());
    cpui::run(options, state)
}