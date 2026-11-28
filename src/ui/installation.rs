use super::theme;
use crate::installation::{InstallationSettings, Platform};
use eframe::egui::{self, RichText};

pub fn show(
    ui: &mut egui::Ui,
    settings: &mut InstallationSettings,
    versions: &crate::minecraft::versions::VersionCatalog,
    retry_versions: &mut bool,
) {
    label(ui, "PLATFORM");
    let mut platform = settings.platform;
    egui::ComboBox::from_id_salt("installation_platform")
        .width(200.0)
        .selected_text(platform.label())
        .show_ui(ui, |ui| {
            for option in Platform::ALL {
                ui.selectable_value(&mut platform, option, option.label());
            }
        });
    settings.set_platform(platform);
    description(ui, "Choose this instance's platform.");
    ui.separator();

    label(ui, "MINECRAFT VERSION");
    *retry_versions |= super::version_selector::show(
        ui,
        "installation_minecraft_version",
        200.0,
        &mut settings.minecraft_version,
        versions,
    );
    description(
        ui,
        "Choose the version to install. Changing it does not start a download.",
    );

    if let Some(loader_version) = settings.loader_version {
        ui.separator();
        label(ui, "LOADER VERSION");
        egui::ComboBox::from_id_salt("installation_loader_version")
            .width(200.0)
            .selected_text(loader_version)
            .show_ui(ui, |ui| {
                for &version in settings.platform.loader_versions() {
                    ui.selectable_value(&mut settings.loader_version, Some(version), version);
                }
            });
        description(ui, "Available versions depend on the selected platform.");
    }
}

fn label(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).small().color(theme::TEXT_SECONDARY));
}
fn description(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).small().color(theme::TEXT_SECONDARY));
}
