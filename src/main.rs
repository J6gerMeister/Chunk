mod accounts;
mod app;
mod content;
mod file_manager;
mod installation;
mod installation_manager;
mod instance_creation;
mod instances;
mod java_manager;
mod java_memory;
mod launch_manager;
mod launcher_console;
mod minecraft;
mod minecraft_logs;
mod mock_files;
mod mock_worlds;
mod storage;
mod ui;

use eframe::egui;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([1200.0, 800.0]),
        ..Default::default()
    };

    eframe::run_native(
        "Chunk",
        options,
        Box::new(|cc| Ok(Box::new(app::ChunkApp::new(cc)))),
    )
}
