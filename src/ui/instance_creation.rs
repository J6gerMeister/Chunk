use super::{instance_settings::draw_instance_icon, theme};
use crate::{installation::Platform, instance_creation::CreationDraft, instances::InstanceIcon};
use eframe::egui::{self, RichText, Stroke, Vec2};

pub enum CreationAction {
    None,
    Cancel,
    Create,
}

pub fn show(
    ui: &mut egui::Ui,
    draft: &mut CreationDraft,
    versions: &crate::minecraft::versions::VersionCatalog,
    retry_versions: &mut bool,
) -> CreationAction {
    let mut action = CreationAction::None;
    egui::Frame::new()
        .inner_margin(theme::PANEL_PADDING)
        .show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.set_max_width(580.0);
                ui.label(RichText::new("New Instance").strong());
                ui.separator();
                label(ui, "INSTANCE ICON");
                ui.horizontal(|ui| {
                    for (icon, name) in [
                        (InstanceIcon::Grass, "Grass"),
                        (InstanceIcon::Stone, "Stone"),
                        (InstanceIcon::Diamond, "Diamond"),
                    ] {
                        let (rect, response) =
                            ui.allocate_exact_size(Vec2::splat(32.0), egui::Sense::click());
                        response.widget_info(|| {
                            egui::WidgetInfo::selected(
                                egui::Role::Button,
                                ui.is_enabled(),
                                draft.icon == icon,
                                name,
                            )
                        });
                        draw_instance_icon(ui, rect, icon);
                        if draft.icon == icon {
                            ui.painter().rect_stroke(
                                rect.shrink(0.5),
                                0,
                                Stroke::new(2.0, theme::ACCENT),
                                egui::StrokeKind::Inside,
                            );
                        }
                        if response.clicked() {
                            draft.icon = icon;
                        }
                        let _ = response.on_hover_text(name);
                    }
                });
                ui.separator();
                label(ui, "NAME");
                ui.add(egui::TextEdit::singleline(&mut draft.name).desired_width(280.0));
                ui.separator();
                label(ui, "LOADER");
                let mut platform = draft.installation.platform;
                egui::ComboBox::from_id_salt("creation_platform")
                    .width(220.0)
                    .selected_text(platform.label())
                    .show_ui(ui, |ui| {
                        for option in Platform::ALL {
                            ui.selectable_value(&mut platform, option, option.label());
                        }
                    });
                draft.installation.set_platform(platform);
                ui.separator();
                label(ui, "MINECRAFT VERSION");
                *retry_versions |= super::version_selector::show(
                    ui,
                    "creation_minecraft",
                    220.0,
                    &mut draft.installation.minecraft_version,
                    versions,
                );
                if let Some(version) = draft.installation.loader_version {
                    ui.separator();
                    label(ui, "LOADER VERSION");
                    egui::ComboBox::from_id_salt("creation_loader")
                        .width(220.0)
                        .selected_text(version)
                        .show_ui(ui, |ui| {
                            for &version in platform.loader_versions() {
                                ui.selectable_value(
                                    &mut draft.installation.loader_version,
                                    Some(version),
                                    version,
                                );
                            }
                        });
                }
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        action = CreationAction::Cancel;
                    }
                    let button =
                        egui::Button::new(RichText::new("Create Instance").color(theme::ACCENT))
                            .stroke(Stroke::new(theme::BORDER_WIDTH, theme::ACCENT));
                    if ui
                        .add_enabled(
                            draft.is_valid()
                                && versions.has_release(&draft.installation.minecraft_version),
                            button,
                        )
                        .clicked()
                    {
                        action = CreationAction::Create;
                    }
                });
            });
        });
    action
}

fn label(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).small().color(theme::TEXT_SECONDARY));
}
