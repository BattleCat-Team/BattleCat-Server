//! BattleCat server panel. Buttons and the Advanced console use the same admin commands.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod admin;
mod app;
mod data;
mod datapacks;
mod matches;
mod playlists;
mod recordings;
mod rewards;
mod scoreboard;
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

/// `--server <folder>`, otherwise this program's folder (output/server), or the repository's `server`
/// folder when the panel runs from its build output (`build\cargo\release`).
fn server_directory() -> PathBuf {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [flag, folder] if flag == "--server" => PathBuf::from(folder),
        _ => {
            let program = std::env::current_exe().expect("program path");
            server_folder(program.parent().expect("program folder"))
        }
    }
}

fn server_folder(program: &std::path::Path) -> PathBuf {
    let repository = program.ancestors().nth(3).map(|root| root.join("server"));
    match repository {
        Some(server) if !program.join("server.ini").is_file() && server.join("server.ini").is_file() => server,
        _ => program.to_path_buf(),
    }
}

#[cfg(test)]
mod tests {
    use super::server_folder;

    #[test]
    fn a_package_uses_its_own_folder_and_a_build_output_the_repository() {
        let root = std::env::temp_dir().join(format!("battlecat-panel-folder-{}", std::process::id()));
        let package = root.join("output/server");
        let release = root.join("build/cargo/release");
        for folder in [&package, &release, &root.join("server")] { std::fs::create_dir_all(folder).unwrap(); }
        std::fs::write(package.join("server.ini"), "").unwrap();
        std::fs::write(root.join("server/server.ini"), "").unwrap();
        assert_eq!(server_folder(&package), package);
        assert_eq!(server_folder(&release), root.join("server"));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
