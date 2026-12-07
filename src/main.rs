#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod config;
mod debug;
mod discord;
mod gui;
mod paths;
mod state;

use eframe::egui;
use tokio::sync::mpsc;

fn main() -> eframe::Result {
    debug::init();

    let config = match config::try_load() {
        Ok(config) => config,
        Err(err) => {
            debug::log(&format!("config error: {err:#}"));
            eprintln!("{err:#}");
            None
        }
    };
    let demo = std::env::args().any(|arg| arg == "--demo");

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("failed to start the tokio runtime");
    let handle = runtime.handle().clone();

    let (ui_tx, ui_rx) = mpsc::unbounded_channel();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([780.0, 480.0])
            .with_title("YoungDiscord"),
        ..Default::default()
    };

    let result = eframe::run_native(
        "YoungDiscord",
        options,
        Box::new(move |cc| {
            Ok(Box::new(gui::Gui::new(
                cc, config, demo, handle, ui_tx, ui_rx,
            )))
        }),
    );

    drop(runtime);
    result
}
