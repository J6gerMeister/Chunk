use super::theme;
use crate::instances::{Instance, InstanceIcon};
use eframe::egui::{self, Align2, FontId, RichText, Stroke, Vec2};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Section {
    #[default]
    General,
    Installation,
    JavaMemory,
    JvmArguments,
}

impl Section {
    fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Installation => "Installation",
            Self::JavaMemory => "Java & Memory",
            Self::JvmArguments => "JVM Arguments",
        }
    }
}

#[derive(Default)]
pub struct SettingsState {
    section: Section,
    editing_name: bool,
    draft: String,
    choosing_icon: bool,
    confirm_delete: bool,
    duplicate: bool,
    java: super::java_memory::PageState,
}

impl SettingsState {
    pub fn java_memory_visible(&self) -> bool {
        self.section == Section::JavaMemory
    }
    pub fn deletion_confirmation() -> Self {
        Self {
            confirm_delete: true,
            ..Default::default()
        }
    }
}

#[derive(Default)]
pub enum SettingsAction {
    #[default]
    None,
    Java(crate::java_manager::Command),
    Back,
    Duplicate,
    Delete,
}

/// Returns the requested instance-management action.
pub fn show(
    ui: &mut egui::Ui,
    instance: &mut Instance,
    state: &mut SettingsState,
    installation: &mut crate::installation::InstallationSettings,
    java_memory: &mut crate::java_memory::JavaMemorySettings,
    versions: &crate::minecraft::versions::VersionCatalog,
    retry_versions: &mut bool,
    installation_busy: bool,
    java_manager: &crate::java_manager::JavaManager,
    java_removal: &std::collections::BTreeMap<String, Option<String>>,
) -> SettingsAction {
    let mut back = false;
    let mut action = SettingsAction::None;
    egui::Panel::top("instance_settings_header")
        .resizable(false)
        .show_separator_line(false)
        .frame(
            egui::Frame::new()
                .fill(theme::BACKGROUND)
                .inner_margin(egui::Margin::symmetric(theme::PANEL_PADDING, 8)),
        )
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                back = ui.button("← Back to editor").clicked();
                ui.label(RichText::new("Instance settings").strong());
            });
            ui.separator();
        });
    egui::Panel::left("instance_settings_nav")
        .exact_size(190.0)
        .resizable(false)
        .frame(egui::Frame::new().fill(theme::SIDEBAR))
        .show(ui, |ui| {
            nav_heading(ui, "INSTANCE");
            nav_row(ui, Section::General, &mut state.section);
            nav_row(ui, Section::Installation, &mut state.section);
            nav_heading(ui, "GAME");
            nav_row(ui, Section::JavaMemory, &mut state.section);
            nav_row(ui, Section::JvmArguments, &mut state.section);
        });
    egui::CentralPanel::default()
        .frame(
            egui::Frame::new()
                .fill(theme::BACKGROUND)
                .inner_margin(theme::PANEL_PADDING),
        )
        .show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.set_max_width(580.0);
                ui.label(RichText::new(state.section.label()).strong());
                ui.add_space(theme::SPACE);
                if state.section == Section::General {
                    general(ui, instance, state);
                } else if state.section == Section::Installation {
                    ui.add_enabled_ui(!installation_busy,|ui|super::installation::show(ui, installation, versions, retry_versions));
                    if installation_busy {ui.label(RichText::new("Stop the process or installation and wait before changing its version or loader.").small().color(theme::TEXT_SECONDARY));}
                } else if state.section == Section::JavaMemory {
                    if let Some(command)=super::java_memory::show(ui,java_memory,instance,java_manager,java_removal,&mut state.java){action=SettingsAction::Java(command);}
                } else {
                    ui.label(
                        RichText::new(format!(
                            "{} settings will appear here",
                            state.section.label()
                        ))
                        .color(theme::TEXT_SECONDARY),
                    );
                }
            });
        });
    if state.confirm_delete {
        let mut confirm = false;
        let mut cancel = false;
        let modal = egui::Modal::new(egui::Id::unique("instance_delete")).show(ui.ctx(), |ui| {
            ui.label("Delete instance?");
            ui.label(instance.name.as_ref());
            ui.label(
                RichText::new("Delete this instance and its directory?")
                    .small()
                    .color(theme::TEXT_SECONDARY),
            );
            ui.horizontal(|ui| {
                cancel = ui.button("Cancel").clicked();
                confirm = ui
                    .button(RichText::new("Delete").color(theme::ERROR))
                    .clicked();
            });
        });
        if confirm {
            action = SettingsAction::Delete;
        }
        if confirm || cancel || modal.should_close() {
            state.confirm_delete = false;
        }
    }
    if state.duplicate {
        state.duplicate = false;
        action = SettingsAction::Duplicate;
    }
    if back { SettingsAction::Back } else { action }
}

fn nav_heading(ui: &mut egui::Ui, text: &str) {
    egui::Frame::new()
        .inner_margin(egui::Margin::symmetric(theme::PANEL_PADDING, 8))
        .show(ui, |ui| {
            ui.label(RichText::new(text).small().color(theme::TEXT_SECONDARY));
        });
}

fn nav_row(ui: &mut egui::Ui, section: Section, current: &mut Section) {
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), theme::CONTROL_HEIGHT),
        egui::Sense::click(),
    );
    let selected = *current == section;
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::Role::Button,
            ui.is_enabled(),
            selected,
            section.label(),
        )
    });
    if response.clicked() {
        *current = section;
    }
    let painter = ui.painter();
    if selected || response.hovered() {
        painter.rect_filled(rect, 0, if selected { theme::PANEL } else { theme::HOVER });
    }
    if selected {
        painter.rect_filled(
            egui::Rect::from_min_size(
                rect.min,
                Vec2::new(theme::SELECTION_INDICATOR_WIDTH, rect.height()),
            ),
            0,
            theme::ACCENT,
        );
    }
    let color = if selected {
        theme::ACCENT
    } else {
        theme::TEXT_SECONDARY
    };
    if section == Section::General {
        let center = egui::pos2(rect.left() + 17.0, rect.center().y);
        painter.circle_stroke(center, 6.0, Stroke::new(1.0, color));
        painter.text(
            center,
            Align2::CENTER_CENTER,
            "i",
            FontId::monospace(10.0),
            color,
        );
    }
    if section == Section::JavaMemory {
        let center = egui::pos2(rect.left() + 17.0, rect.center().y);
        let chip = egui::Rect::from_center_size(center, Vec2::new(12.0, 10.0));
        painter.rect_stroke(chip, 0, Stroke::new(1.0, color), egui::StrokeKind::Inside);
        for x in [-3.0, 0.0, 3.0] {
            painter.line_segment(
                [center + egui::vec2(x, -7.0), center + egui::vec2(x, -5.0)],
                Stroke::new(1.0, color),
            );
            painter.line_segment(
                [center + egui::vec2(x, 5.0), center + egui::vec2(x, 7.0)],
                Stroke::new(1.0, color),
            );
        }
    }
    painter.text(
        egui::pos2(rect.left() + 32.0, rect.center().y),
        Align2::LEFT_CENTER,
        section.label(),
        FontId::monospace(theme::BODY_SIZE),
        color,
    );
}

fn general(ui: &mut egui::Ui, instance: &mut Instance, state: &mut SettingsState) {
    label(ui, "NAME");
    if state.editing_name {
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut state.draft).desired_width(240.0));
            if ui
                .add_enabled(!state.draft.trim().is_empty(), egui::Button::new("Save"))
                .clicked()
            {
                instance.name = state.draft.trim().to_owned().into();
                state.editing_name = false;
            }
            if ui.button("Cancel").clicked() {
                state.editing_name = false;
            }
        });
    } else {
        ui.horizontal(|ui| {
            ui.label(instance.name.as_ref());
            if icon_button(ui, "Edit", SmallIcon::Pencil, theme::TEXT).clicked() {
                state.draft = instance.name.to_string();
                state.editing_name = true;
            }
        });
    }
    ui.separator();
    label(ui, "INSTANCE ICON");
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(32.0), egui::Sense::hover());
        draw_instance_icon(ui, rect, instance.icon);
        if ui.button("Change Icon").clicked() {
            state.choosing_icon = !state.choosing_icon;
        }
    });
    if state.choosing_icon {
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
                        instance.icon == icon,
                        name,
                    )
                });
                draw_instance_icon(ui, rect, icon);
                if instance.icon == icon {
                    ui.painter().rect_stroke(
                        rect.shrink(0.5),
                        0,
                        Stroke::new(2.0, theme::ACCENT),
                        egui::StrokeKind::Inside,
                    );
                }
                if response.clicked() {
                    instance.icon = icon;
                }
                let _ = response.on_hover_text(name);
            }
        });
    }
    ui.separator();
    label(ui, "DUPLICATE INSTANCE");
    if icon_button(ui, "Duplicate Instance", SmallIcon::Copy, theme::TEXT).clicked() {
        state.duplicate = true;
    }
    ui.separator();
    label(ui, "DELETE INSTANCE");
    if icon_button(ui, "Delete Instance", SmallIcon::Trash, theme::ERROR).clicked() {
        state.confirm_delete = true;
    }
}

fn label(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).small().color(theme::TEXT_SECONDARY));
}

pub(crate) fn draw_instance_icon(ui: &egui::Ui, rect: egui::Rect, icon: InstanceIcon) {
    let p = ui.painter();
    p.rect_filled(rect, 0, theme::PANEL);
    let color = match icon {
        InstanceIcon::Grass => theme::SUCCESS,
        InstanceIcon::Stone => theme::TEXT_SECONDARY,
        InstanceIcon::Diamond => theme::TEXT,
    };
    match icon {
        InstanceIcon::Grass => {
            p.rect_filled(
                egui::Rect::from_min_max(
                    egui::pos2(rect.left() + 4.0, rect.center().y),
                    rect.right_bottom() - Vec2::splat(4.0),
                ),
                0,
                color.gamma_multiply(0.7),
            );
        }
        InstanceIcon::Stone => {
            p.rect_filled(rect.shrink(7.0), 0, color.gamma_multiply(0.7));
        }
        InstanceIcon::Diamond => {
            let c = rect.center();
            p.add(egui::Shape::convex_polygon(
                vec![
                    c + egui::vec2(0.0, -9.0),
                    c + egui::vec2(8.0, 0.0),
                    c + egui::vec2(0.0, 9.0),
                    c + egui::vec2(-8.0, 0.0),
                ],
                color.gamma_multiply(0.8),
                Stroke::NONE,
            ));
        }
    }
    p.rect_stroke(
        rect,
        0,
        Stroke::new(theme::BORDER_WIDTH, theme::BORDER),
        egui::StrokeKind::Inside,
    );
}

#[derive(Clone, Copy)]
enum SmallIcon {
    Pencil,
    Copy,
    Trash,
}

fn icon_button(
    ui: &mut egui::Ui,
    text: &str,
    icon: SmallIcon,
    color: egui::Color32,
) -> egui::Response {
    let response = ui.add(egui::Button::new(
        RichText::new(format!("    {text}")).color(color),
    ));
    let c = egui::pos2(response.rect.left() + 12.0, response.rect.center().y);
    let p = |x, y| c + egui::vec2(x, y);
    let stroke = Stroke::new(1.0, color);
    match icon {
        SmallIcon::Pencil => {
            ui.painter().add(egui::Shape::line(
                vec![
                    p(-5.0, 5.0),
                    p(-4.0, 2.0),
                    p(3.0, -5.0),
                    p(5.0, -3.0),
                    p(-2.0, 4.0),
                    p(-5.0, 5.0),
                ],
                stroke,
            ));
        }
        SmallIcon::Copy => {
            ui.painter().rect_stroke(
                egui::Rect::from_min_max(p(-3.0, -3.0), p(5.0, 5.0)),
                0,
                stroke,
                egui::StrokeKind::Inside,
            );
            ui.painter().add(egui::Shape::line(
                vec![p(-5.0, 2.0), p(-5.0, -5.0), p(2.0, -5.0)],
                stroke,
            ));
        }
        SmallIcon::Trash => {
            ui.painter()
                .line_segment([p(-5.0, -5.0), p(5.0, -5.0)], stroke);
            ui.painter().add(egui::Shape::line(
                vec![p(-4.0, -4.0), p(-3.0, 5.0), p(3.0, 5.0), p(4.0, -4.0)],
                stroke,
            ));
        }
    }
    response
}
