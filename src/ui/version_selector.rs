//! The same release-only selector is used by creation and installation settings.
use super::theme;
use crate::minecraft::versions::VersionCatalog;
use eframe::egui::{self, RichText};

/// Rendering never fetches. Return a retry request for the application to handle.
pub fn show(
    ui: &mut egui::Ui,
    id: &str,
    width: f32,
    selected: &mut String,
    versions: &VersionCatalog,
) -> bool {
    let text = if !selected.is_empty() {
        selected.clone()
    } else if versions.is_loading() {
        "Loading versions…".into()
    } else {
        "Select version".into()
    };
    ui.add_enabled_ui(versions.has_releases(), |ui| {
        egui::ComboBox::from_id_salt(id)
            .width(width)
            .selected_text(text)
            .show_ui(ui, |ui| {
                for version in versions.releases() {
                    ui.selectable_value(selected, version.to_owned(), version);
                }
            });
    });
    if versions.is_loading() {
        ui.label(
            RichText::new("Loading Minecraft versions…")
                .small()
                .color(theme::TEXT_SECONDARY),
        );
    }
    let mut retry = false;
    if let Some(error) = versions.error() {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new("Could not load Minecraft versions.")
                    .small()
                    .color(theme::ERROR),
            )
            .on_hover_text(error);
            retry = ui.small_button("Retry").clicked();
        });
    } else if versions.is_cached() {
        ui.label(
            RichText::new("Cached versions")
                .small()
                .color(theme::TEXT_SECONDARY),
        );
    }
    retry
}
