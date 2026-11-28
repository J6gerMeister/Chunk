//! Instance-tab entry point. Game output lives only in the native Logs window.
use super::theme;
use eframe::egui::{self, RichText};
#[derive(Default)]
pub struct LogsState;
pub fn show(ui: &mut egui::Ui, _state: &mut LogsState, active: bool) -> bool {
    ui.label(
        RichText::new("Minecraft output is available in the separate Logs window.")
            .color(theme::TEXT_SECONDARY),
    );
    if !active {
        ui.label(
            RichText::new("Launch an instance to open its live logs.")
                .small()
                .color(theme::TEXT_SECONDARY),
        );
    }
    ui.add_enabled(active, egui::Button::new("Open Minecraft Logs"))
        .clicked()
}
