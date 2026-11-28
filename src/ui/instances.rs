use eframe::egui::{self, Align2, FontId, Pos2, Rect, Sense, Stroke, Vec2};

use super::theme;
use crate::instances::Instance;

const MIN_LIST_WIDTH: f32 = 680.0;
const ROW_HEIGHT: f32 = 36.0;
const HEADER_HEIGHT: f32 = 30.0;
const COLUMN_POSITIONS: [f32; 4] = [0.0, 0.34, 0.55, 0.72];

pub enum InstanceAction {
    Primary(super::launch_controls::Command),
    Edit(usize),
    Logs(usize),
    OpenFolder(String),
}

pub fn show(
    ui: &mut egui::Ui,
    selected_instance: &mut usize,
    instances: &[Instance],
    installations: &crate::installation_manager::InstallationManager,
    launches: &crate::launch_manager::LaunchManager,
) -> Option<InstanceAction> {
    let mut edit_instance = None;
    egui::ScrollArea::both()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width().max(MIN_LIST_WIDTH));
            ui.spacing_mut().item_spacing.y = 0.0;
            let (header, _) = ui.allocate_exact_size(
                Vec2::new(ui.available_width(), HEADER_HEIGHT),
                Sense::hover(),
            );
            paint_columns(
                ui,
                header,
                ["NAME", "MINECRAFT", "LOADER", "LAST PLAYED"],
                theme::SMALL_SIZE,
                [theme::TEXT_SECONDARY; 4],
            );
            separator(ui, header);

            for (index, instance) in instances.iter().enumerate() {
                let installation = installations.view(instance);
                let launch = launches.view(instance, &installation);
                let selected = *selected_instance == index;
                let (rect, response) = ui.allocate_exact_size(
                    Vec2::new(ui.available_width(), ROW_HEIGHT),
                    Sense::click(),
                );
                response.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::Role::Button,
                        ui.is_enabled(),
                        selected,
                        instance.name.as_ref(),
                    )
                });
                if response.clicked() || response.secondary_clicked() {
                    *selected_instance = index;
                }
                let response = response.on_hover_text(launch.error.clone().unwrap_or_else(|| {
                    installation.progress.error.as_ref().map_or_else(
                        || {
                            if launch.state.is_some() {
                                launch.label().to_owned()
                            } else {
                                installation.label().to_owned()
                            }
                        },
                        ToString::to_string,
                    )
                }));
                response.context_menu(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    if super::launch_controls::primary_button(ui, &installation, &launch, 180.0)
                        .is_some_and(|command| {
                            edit_instance = Some(InstanceAction::Primary(command));
                            true
                        })
                    {
                        ui.close();
                    }
                    if theme::menu_action(ui, "Edit Instance", false).clicked() {
                        *selected_instance = index;
                        edit_instance = Some(InstanceAction::Edit(index));
                        ui.close();
                    }
                    if theme::menu_action(ui, "Open Folder", false).clicked() {
                        edit_instance = Some(InstanceAction::OpenFolder(instance.id.clone()));
                        ui.close();
                    }
                    if theme::menu_action(ui, "View logs", false).clicked() {
                        *selected_instance = index;
                        edit_instance = Some(InstanceAction::Logs(index));
                        ui.close();
                    }
                });
                if ui.is_rect_visible(rect) {
                    let painter = ui.painter();
                    if selected || response.hovered() {
                        painter.rect_filled(
                            rect,
                            0,
                            if response.hovered() && !selected {
                                theme::HOVER
                            } else {
                                theme::PANEL
                            },
                        );
                    }
                    if selected {
                        painter.rect_filled(
                            Rect::from_min_size(
                                rect.min,
                                Vec2::new(theme::SELECTION_INDICATOR_WIDTH, rect.height()),
                            ),
                            0,
                            theme::ACCENT,
                        );
                    }
                    if response.has_focus() {
                        painter.rect_stroke(
                            rect.shrink(0.5),
                            0,
                            Stroke::new(theme::BORDER_WIDTH, theme::ACCENT),
                            egui::StrokeKind::Inside,
                        );
                    }
                    paint_columns(
                        ui,
                        rect,
                        [
                            "",
                            instance.minecraft.as_ref(),
                            instance.loader.as_ref(),
                            instance.last_played.as_ref(),
                        ],
                        theme::BODY_SIZE,
                        [
                            if selected { theme::ACCENT } else { theme::TEXT },
                            theme::TEXT_SECONDARY,
                            theme::TEXT_SECONDARY,
                            theme::TEXT_SECONDARY,
                        ],
                    );
                    let clip = Rect::from_min_max(
                        rect.min,
                        egui::pos2(
                            rect.left() + rect.width() * COLUMN_POSITIONS[1],
                            rect.bottom(),
                        ),
                    );
                    let painter = ui.painter().with_clip_rect(clip);
                    painter.text(
                        egui::pos2(rect.left() + theme::NAV_PADDING, rect.center().y - 6.0),
                        Align2::LEFT_CENTER,
                        instance.name.as_ref(),
                        FontId::monospace(theme::BODY_SIZE),
                        if selected { theme::ACCENT } else { theme::TEXT },
                    );
                    painter.text(
                        egui::pos2(rect.left() + theme::NAV_PADDING, rect.center().y + 8.0),
                        Align2::LEFT_CENTER,
                        if launch.state.is_some() {
                            launch.label()
                        } else {
                            installation.label()
                        },
                        FontId::monospace(theme::SMALL_SIZE),
                        if launch.state.is_some() {
                            super::launch_controls::color(&launch)
                        } else {
                            super::installation_progress::color(&installation)
                        },
                    );
                    separator(ui, rect);
                }
            }
        });
    edit_instance
}

fn paint_columns(
    ui: &egui::Ui,
    rect: Rect,
    values: [&str; 4],
    font_size: f32,
    colors: [egui::Color32; 4],
) {
    for (index, text) in values.into_iter().enumerate() {
        let left = rect.left() + rect.width() * COLUMN_POSITIONS[index];
        let right = if index + 1 < COLUMN_POSITIONS.len() {
            rect.left() + rect.width() * COLUMN_POSITIONS[index + 1]
        } else {
            rect.right()
        };
        let clip = Rect::from_min_max(Pos2::new(left, rect.top()), Pos2::new(right, rect.bottom()));
        ui.painter().with_clip_rect(clip).text(
            Pos2::new(left + theme::NAV_PADDING, rect.center().y),
            Align2::LEFT_CENTER,
            text,
            FontId::monospace(font_size),
            colors[index],
        );
    }
}

fn separator(ui: &egui::Ui, rect: Rect) {
    ui.painter().line_segment(
        [rect.left_bottom(), rect.right_bottom()],
        Stroke::new(theme::BORDER_WIDTH, theme::BORDER),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn context_menu_open_folder_targets_the_right_clicked_instance() {
        let mut first = crate::instance_creation::test_draft()
            .into_instance()
            .unwrap()
            .0;
        first.name = "First test instance".into();
        let mut second = first.clone();
        second.id = crate::instances::new_id();
        second.name = "Second test instance".into();
        let instances = vec![first, second];
        let mut selected = 0;
        let installations = crate::installation_manager::InstallationManager::new(None);
        let launches = crate::launch_manager::LaunchManager::new(None);
        let ctx = egui::Context::default();
        let mut frame = |events: Vec<egui::Event>| {
            let mut action = None;
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1100.0, 700.0))),
                    events,
                    ..Default::default()
                },
                |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        action = show(ui, &mut selected, &instances, &installations, &launches);
                    });
                },
            );
            fn text(shape: &egui::Shape, labels: &mut Vec<(String, Pos2)>) {
                match shape {
                    egui::Shape::Text(t) => labels.push((
                        t.galley.job.text.clone(),
                        t.pos + t.galley.rect.center().to_vec2(),
                    )),
                    egui::Shape::Vec(v) => {
                        for s in v {
                            text(s, labels)
                        }
                    }
                    _ => (),
                }
            }
            let mut labels = vec![];
            for shape in &output.shapes {
                text(&shape.shape, &mut labels);
            }
            output.textures_delta.clear();
            (action, labels)
        };
        let (_, labels) = frame(vec![]);
        let row = labels
            .iter()
            .find(|(t, _)| t == "Second test instance")
            .unwrap()
            .1;
        let button = |pos, button, pressed| egui::Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers: Default::default(),
        };
        frame(vec![
            egui::Event::PointerMoved(row),
            button(row, egui::PointerButton::Secondary, true),
        ]);
        frame(vec![button(row, egui::PointerButton::Secondary, false)]);
        let (_, labels) = frame(vec![]);
        let open = labels
            .iter()
            .find(|(t, _)| t == "Open Folder")
            .expect("Context menu action")
            .1;
        frame(vec![
            egui::Event::PointerMoved(open),
            button(open, egui::PointerButton::Primary, true),
        ]);
        let (action, _) = frame(vec![button(open, egui::PointerButton::Primary, false)]);
        assert!(matches!(action,Some(InstanceAction::OpenFolder(id)) if id==instances[1].id));
    }
}
