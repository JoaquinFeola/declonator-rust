// No console window behind the app.
#![windows_subsystem = "windows"]

mod app;

use std::path::PathBuf;

use eframe::egui;

fn main() -> eframe::Result {
    // Folders passed as arguments ("Abrir con", a shortcut) are loaded on start.
    let folders: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).filter(|path| path.is_dir()).collect();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Declonator — archivos duplicados")
            .with_inner_size([1120.0, 760.0])
            .with_min_inner_size([780.0, 520.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };

    eframe::run_native(
        "Declonator",
        options,
        Box::new(|_creation| Ok(Box::new(app::DeclonatorApp::new(folders)))),
    )
}
