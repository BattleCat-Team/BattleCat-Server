//! BattleCat server control panel: starts and stops the services, manages sessions and
//! their players through the game server's admin console (server/gameserver/src/admin.rs)
//! and edits server.ini. Every button sends an admin command; the console under Advanced
//! accepts the same commands.
#![windows_subsystem = "windows"]

mod admin;
mod app;
mod data;
mod services;
mod settings;

use std::path::PathBuf;

use eframe::egui;

fn main() -> eframe::Result {
    let server = server_directory();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("BattleCat Server")
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([960.0, 600.0]),
        ..Default::default()
    };
    eframe::run_native("BattleCat Server", options, Box::new(move |cc| Ok(Box::new(app::App::new(cc, server)?))))
}

/// `--server <folder>`, otherwise this program's folder (output/server).
fn server_directory() -> PathBuf {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [flag, folder] if flag == "--server" => PathBuf::from(folder),
        _ => std::env::current_exe().expect("program path").parent().expect("program folder").to_path_buf(),
    }
}
