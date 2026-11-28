use eframe::egui::{self, RichText};

use super::theme;
use crate::instances::Instance;

pub enum DetailsAction {
    None,
    Primary(super::launch_controls::Command),
    Edit,
    OpenFolder,
    Duplicate,
    Delete,
}

pub fn show(
    ui: &mut egui::Ui,
    instance: &Instance,
    installation: &crate::installation_manager::InstallationView,
    launch: &crate::launch_manager::LaunchView,
    busy: bool,
) -> DetailsAction {
    let mut requested = DetailsAction::None;
    let mut open_accounts = false;
    egui::Panel::right("instance_details")
        .exact_size(280.0)
        .resizable(false)
        .frame(
            egui::Frame::new()
                .fill(theme::BACKGROUND)
                .inner_margin(theme::PANEL_PADDING),
        )
        .show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.label(
                    RichText::new("INSTANCE DETAILS")
                        .small()
                        .color(theme::TEXT_SECONDARY),
                );
                field(ui, "Name", instance.name.as_ref());
                field(ui, "Game directory", instance.game_directory.as_ref());
                ui.separator();
                field(ui, "Minecraft Version", instance.minecraft.as_ref());
                field(ui, "Loader", instance.loader.as_ref());
                if let Some(version) = instance.loader_version.as_deref() {
                    field(ui, "Loader version", version);
                }
                field(ui, "Installation", installation.label());
                super::installation_progress::progress(ui, installation);
                field(ui, "Process", launch.label());
                if let Some(process) = &launch.process {
                    if let Some(pid) = process.process_id.filter(|_| {
                        process.state.is_active()
                            && !matches!(
                                launch.state,
                                Some(crate::minecraft::process::ProcessState::Starting)
                            )
                    }) {
                        field(ui, "Process ID", &pid.to_string());
                    }
                }
                if let Some(result) = launch.last_result() {
                    field(ui, "Last launch", &result);
                }
                open_accounts = super::launch_controls::messages(ui, launch);
                field(ui, "Playtime", instance.playtime.as_ref());
                field(ui, "Last Played", instance.last_played.as_ref());
                ui.separator();
                let java = instance
                    .java_settings
                    .selected_executable()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "Not selected".into());
                field(ui, "Java runtime", &java);
                field(ui, "Memory allocation", instance.memory.as_ref());
                field(ui, "JVM arguments", instance.jvm_arguments.as_ref());
                ui.separator();
                requested = actions(ui, installation, launch, busy);
            });
        });
    if open_accounts {
        DetailsAction::Primary(super::launch_controls::Command::Accounts)
    } else {
        requested
    }
}

fn actions(
    ui: &mut egui::Ui,
    installation: &crate::installation_manager::InstallationView,
    launch: &crate::launch_manager::LaunchView,
    busy: bool,
) -> DetailsAction {
    let command =
        super::launch_controls::primary_button(ui, installation, launch, ui.available_width());
    if let Some(command) = command {
        return DetailsAction::Primary(command);
    }
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let edit_clicked = action(ui, ActionIcon::Edit, "Edit").clicked();
        let open_folder = action(ui, ActionIcon::Folder, "Open Folder").clicked();
        let duplicate = ui
            .add_enabled_ui(!busy, |ui| action(ui, ActionIcon::Duplicate, "Duplicate"))
            .inner
            .clicked();
        let delete = ui
            .add_enabled_ui(!busy, |ui| action(ui, ActionIcon::Delete, "Delete"))
            .inner
            .clicked();
        if edit_clicked {
            DetailsAction::Edit
        } else if open_folder {
            DetailsAction::OpenFolder
        } else if duplicate {
            DetailsAction::Duplicate
        } else if delete {
            DetailsAction::Delete
        } else {
            DetailsAction::None
        }
    })
    .inner
}

#[derive(Clone, Copy)]
enum ActionIcon {
    Edit,
    Folder,
    Duplicate,
    Delete,
}

fn action(ui: &mut egui::Ui, icon: ActionIcon, label: &str) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 26.0), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), label));
    if ui.is_rect_visible(rect) {
        let highlighted = response.hovered() || response.has_focus();
        let color = if matches!(icon, ActionIcon::Edit) {
            theme::ACCENT
        } else if highlighted {
            if matches!(icon, ActionIcon::Delete) {
                theme::ERROR
            } else {
                theme::TEXT
            }
        } else {
            theme::TEXT_SECONDARY
        };
        let origin = egui::pos2(rect.left() + 6.0, rect.center().y - 7.0);
        let p = |x: f32, y: f32| origin + egui::vec2(x, y);
        let painter = ui.painter();
        let stroke = egui::Stroke::new(1.0, color);
        let line = |a, b| {
            painter.line_segment([a, b], stroke);
        };
        match icon {
            ActionIcon::Edit => {
                painter.add(egui::Shape::line(
                    vec![
                        p(2.0, 12.0),
                        p(3.0, 9.0),
                        p(10.0, 2.0),
                        p(12.0, 4.0),
                        p(5.0, 11.0),
                        p(2.0, 12.0),
                    ],
                    stroke,
                ));
                line(p(8.5, 3.5), p(10.5, 5.5));
            }
            ActionIcon::Folder => {
                painter.add(egui::Shape::line(
                    vec![
                        p(1.0, 12.0),
                        p(1.0, 3.0),
                        p(5.0, 3.0),
                        p(6.5, 5.0),
                        p(13.0, 5.0),
                        p(13.0, 12.0),
                        p(1.0, 12.0),
                    ],
                    stroke,
                ));
            }
            ActionIcon::Duplicate => {
                line(p(3.0, 10.0), p(1.0, 10.0));
                line(p(1.0, 10.0), p(1.0, 1.0));
                line(p(1.0, 1.0), p(10.0, 1.0));
                line(p(10.0, 1.0), p(10.0, 3.0));
                painter.rect_stroke(
                    egui::Rect::from_min_max(p(4.0, 4.0), p(13.0, 13.0)),
                    0,
                    stroke,
                    egui::StrokeKind::Inside,
                );
            }
            ActionIcon::Delete => {
                line(p(2.0, 3.0), p(12.0, 3.0));
                line(p(5.0, 1.0), p(9.0, 1.0));
                painter.add(egui::Shape::line(
                    vec![p(3.0, 4.0), p(4.0, 13.0), p(10.0, 13.0), p(11.0, 4.0)],
                    stroke,
                ));
                line(p(6.0, 6.0), p(6.0, 11.0));
                line(p(8.0, 6.0), p(8.0, 11.0));
            }
        }
        painter.text(
            egui::pos2(origin.x + 22.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            egui::FontId::monospace(theme::BODY_SIZE),
            color,
        );
    }
    response
}

fn field(ui: &mut egui::Ui, label: &str, value: &str) {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 20.0), egui::Sense::hover());
    let label_width = 140.0_f32.min(rect.width() * 0.58);
    let value_rect =
        egui::Rect::from_min_max(egui::pos2(rect.left() + label_width, rect.top()), rect.max);
    let font = egui::FontId::monospace(theme::SMALL_SIZE);
    ui.painter().text(
        egui::pos2(rect.left(), rect.center().y),
        egui::Align2::LEFT_CENTER,
        format!("{label}:"),
        font.clone(),
        theme::TEXT_SECONDARY,
    );
    let galley = ui
        .painter()
        .layout_no_wrap(value.to_owned(), font.clone(), theme::TEXT);
    let clipped = galley.size().x > value_rect.width();
    let max_text_x = if clipped {
        value_rect.right() - 12.0
    } else {
        value_rect.right()
    };
    let text_clip = egui::Rect::from_min_max(
        value_rect.min,
        egui::pos2(max_text_x.max(value_rect.left()), value_rect.bottom()),
    );
    ui.painter().with_clip_rect(text_clip).text(
        egui::pos2(value_rect.left(), rect.center().y),
        egui::Align2::LEFT_CENTER,
        value,
        font.clone(),
        theme::TEXT,
    );
    if clipped {
        ui.painter().text(
            egui::pos2(value_rect.right(), rect.center().y),
            egui::Align2::RIGHT_CENTER,
            "…",
            font,
            theme::TEXT_SECONDARY,
        );
        response.on_hover_text(value);
    }
}
