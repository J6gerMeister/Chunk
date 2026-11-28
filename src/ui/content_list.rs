use eframe::egui::{self, Align2, FontId, Pos2, Rect, Sense, Stroke, Vec2};

use super::{content_toolbar::ContentToolbar, theme};
use crate::content::{ContentType, InstalledContent};
use std::collections::HashSet;

const ROW_HEIGHT: f32 = 60.0;
const MIN_WIDTH: f32 = 640.0;

/// Displays local mock content; actions do not touch the filesystem.
#[derive(Default)]
pub struct ContentListState {
    selected: HashSet<u32>,
    confirm_delete: Option<u32>,
    details: Option<u32>,
    confirm_bulk: Option<HashSet<u32>>,
}

pub fn show(
    ui: &mut egui::Ui,
    entries: &mut Vec<InstalledContent>,
    toolbar: &ContentToolbar,
    state: &mut ContentListState,
) {
    let visible: Vec<u32> = entries
        .iter()
        .filter(|entry| toolbar.matches(entry))
        .map(|entry| entry.id)
        .collect();
    list_header(ui, &visible, entries, state);
    egui::ScrollArea::both()
        .id_salt("installed_content_list")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width().max(MIN_WIDTH));
            ui.spacing_mut().item_spacing.y = 0.0;
            if visible.is_empty() {
                ui.add_space(theme::SPACE * 4.0);
                ui.vertical_centered(|ui| {
                    ui.label(
                        egui::RichText::new(toolbar.empty_message(entries))
                            .color(theme::TEXT_SECONDARY),
                    );
                    if entries.is_empty() {
                        ui.add_space(theme::SPACE);
                        ui.label(
                            egui::RichText::new("Content scanning from disk is not connected yet.")
                                .small()
                                .color(theme::TEXT_SECONDARY),
                        );
                    }
                });
            }
            for entry in entries.iter_mut().filter(|entry| toolbar.matches(entry)) {
                ui.push_id(entry.id, |ui| row(ui, entry, state));
            }
        });
    dialogs(ui, entries, state);
}

fn list_header(
    ui: &mut egui::Ui,
    visible: &[u32],
    entries: &mut [InstalledContent],
    state: &mut ContentListState,
) {
    let selected = &mut state.selected;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 30.0), Sense::hover());
    let checkbox_rect = Rect::from_center_size(
        Pos2::new(rect.left() + 14.0, rect.center().y),
        Vec2::splat(18.0),
    );
    let response = ui.interact(
        checkbox_rect,
        ui.scope_id().with("select_all"),
        Sense::click(),
    );
    let count = visible.iter().filter(|id| selected.contains(id)).count();
    let all = !visible.is_empty() && count == visible.len();
    let partial = count > 0 && !all;
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::Role::CheckBox,
            ui.is_enabled(),
            all,
            "Select all visible content",
        )
    });
    if response.clicked() && !visible.is_empty() {
        if all {
            for id in visible {
                selected.remove(id);
            }
        } else {
            selected.extend(visible.iter().copied());
        }
    }
    checkbox_visual(
        ui.painter(),
        checkbox_rect,
        all,
        partial,
        response.hovered() || response.has_focus(),
    );
    if !selected.is_empty() {
        ui.painter().text(
            Pos2::new(rect.left() + 38.0, rect.center().y),
            Align2::LEFT_CENTER,
            format!("{} selected", selected.len()),
            FontId::monospace(theme::SMALL_SIZE),
            theme::TEXT_SECONDARY,
        );
        let button_rect = Rect::from_min_max(
            Pos2::new(rect.left() + 160.0, rect.top()),
            rect.right_bottom(),
        );
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(button_rect)
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
            |ui| {
                if ui.button("Enable").clicked() {
                    for entry in entries
                        .iter_mut()
                        .filter(|entry| selected.contains(&entry.id))
                    {
                        entry.enabled = true;
                    }
                }
                if ui.button("Disable").clicked() {
                    for entry in entries
                        .iter_mut()
                        .filter(|entry| selected.contains(&entry.id))
                    {
                        entry.enabled = false;
                    }
                }
                if ui
                    .button(egui::RichText::new("Delete").color(theme::ERROR))
                    .clicked()
                {
                    state.confirm_bulk = Some(selected.clone());
                }
            },
        );
    }
    ui.painter().line_segment(
        [rect.left_bottom(), rect.right_bottom()],
        Stroke::new(theme::BORDER_WIDTH, theme::BORDER),
    );
}

fn checkbox_visual(
    painter: &egui::Painter,
    rect: Rect,
    selected: bool,
    partial: bool,
    highlighted: bool,
) {
    painter.rect_filled(
        rect,
        0,
        if selected {
            theme::ACCENT
        } else {
            theme::BACKGROUND
        },
    );
    painter.rect_stroke(
        rect,
        0,
        Stroke::new(
            theme::BORDER_WIDTH,
            if selected || partial || highlighted {
                theme::ACCENT
            } else {
                theme::BORDER
            },
        ),
        egui::StrokeKind::Inside,
    );
    if partial {
        painter.line_segment(
            [
                rect.center() + egui::vec2(-4.0, 0.0),
                rect.center() + egui::vec2(4.0, 0.0),
            ],
            Stroke::new(2.0, theme::ACCENT),
        );
    }
}

fn row(ui: &mut egui::Ui, entry: &mut InstalledContent, state: &mut ContentListState) {
    let (rect, _) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW_HEIGHT), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let painter = ui.painter().clone();
    let y = rect.center().y;
    let checkbox_rect = Rect::from_center_size(Pos2::new(rect.left() + 14.0, y), Vec2::splat(18.0));
    let checkbox = ui.interact(
        checkbox_rect,
        ui.scope_id().with("selected"),
        Sense::click(),
    );
    checkbox.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::Role::CheckBox,
            ui.is_enabled(),
            state.selected.contains(&entry.id),
            format!("Select {}", entry.name),
        )
    });
    if checkbox.clicked() {
        if !state.selected.insert(entry.id) {
            state.selected.remove(&entry.id);
        }
    }
    checkbox_visual(
        &painter,
        checkbox_rect,
        state.selected.contains(&entry.id),
        false,
        checkbox.hovered() || checkbox.has_focus(),
    );

    let thumbnail = Rect::from_center_size(Pos2::new(rect.left() + 55.0, y), Vec2::splat(34.0));
    painter.rect_filled(thumbnail, 0, theme::PANEL);
    painter.rect_stroke(
        thumbnail,
        0,
        Stroke::new(theme::BORDER_WIDTH, theme::BORDER),
        egui::StrokeKind::Inside,
    );
    let mark = match entry.kind {
        ContentType::Mod => "M",
        ContentType::Modpack => "P",
        ContentType::ResourcePack => "R",
    };
    let primary_color = if entry.enabled {
        theme::TEXT
    } else {
        theme::TEXT_SECONDARY.gamma_multiply(0.65)
    };
    let secondary_color = if entry.enabled {
        theme::TEXT_SECONDARY
    } else {
        theme::TEXT_SECONDARY.gamma_multiply(0.55)
    };
    painter.text(
        thumbnail.center(),
        Align2::CENTER_CENTER,
        mark,
        FontId::monospace(theme::SMALL_SIZE),
        secondary_color,
    );

    let name_x = rect.left() + 80.0;
    let version_x = rect.left() + rect.width() * 0.49;
    let action_x = rect.right() - 126.0;
    let left_clip = Rect::from_min_max(
        Pos2::new(name_x, rect.top()),
        Pos2::new(version_x - 8.0, rect.bottom()),
    );
    let center_clip = Rect::from_min_max(
        Pos2::new(version_x, rect.top()),
        Pos2::new(action_x - 8.0, rect.bottom()),
    );
    let paint_pair = |clip: Rect, x: f32, primary: &str, secondary: &str| {
        let clipped = painter.with_clip_rect(clip);
        clipped.text(
            Pos2::new(x, y - 9.0),
            Align2::LEFT_CENTER,
            primary,
            FontId::monospace(theme::BODY_SIZE),
            primary_color,
        );
        clipped.text(
            Pos2::new(x, y + 10.0),
            Align2::LEFT_CENTER,
            secondary,
            FontId::monospace(theme::SMALL_SIZE),
            secondary_color,
        );
    };
    paint_pair(left_clip, name_x, entry.name, entry.creator);
    paint_pair(center_clip, version_x, entry.version, entry.filename);

    let toggle_rect =
        Rect::from_center_size(Pos2::new(rect.right() - 105.0, y), Vec2::new(36.0, 20.0));
    let toggle = ui.interact(toggle_rect, ui.scope_id().with("enabled"), Sense::click());
    toggle.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::Role::CheckBox,
            ui.is_enabled(),
            entry.enabled,
            format!("Enable {}", entry.name),
        )
    });
    if toggle.clicked() {
        entry.enabled = !entry.enabled;
    }
    painter.rect_filled(
        toggle_rect,
        10,
        if entry.enabled {
            theme::SUCCESS
        } else {
            theme::BORDER
        },
    );
    let knob_x = if entry.enabled {
        toggle_rect.right() - 10.0
    } else {
        toggle_rect.left() + 10.0
    };
    painter.circle_filled(
        Pos2::new(knob_x, y),
        6.0,
        if entry.enabled {
            theme::BACKGROUND
        } else {
            theme::TEXT_SECONDARY
        },
    );
    let _ = toggle.on_hover_text(if entry.enabled { "Enabled" } else { "Disabled" });

    if icon_action(ui, Pos2::new(rect.right() - 57.0, y), "Delete", true).clicked() {
        state.confirm_delete = Some(entry.id);
    }
    let more = icon_action(ui, Pos2::new(rect.right() - 20.0, y), "More", false);
    egui::Popup::menu(&more).show(|ui| {
        if ui.button("View Details").clicked() {
            state.details = Some(entry.id);
            ui.close();
        }
        if ui.button("Open File Location").clicked() {
            ui.close();
        }
        if ui.button("Copy File Name").clicked() {
            ui.close();
        }
    });
    painter.line_segment(
        [rect.left_bottom(), rect.right_bottom()],
        Stroke::new(theme::BORDER_WIDTH, theme::BORDER),
    );
}

fn icon_action(ui: &mut egui::Ui, center: Pos2, label: &str, trash: bool) -> egui::Response {
    let rect = Rect::from_center_size(center, Vec2::splat(theme::CONTROL_HEIGHT));
    let response = ui.interact(rect, ui.scope_id().with(label), Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), label));
    let color = if response.hovered() || response.has_focus() {
        theme::TEXT
    } else {
        theme::TEXT_SECONDARY
    };
    let painter = ui.painter();
    if trash {
        let stroke = Stroke::new(1.0, color);
        let p = |x, y| center + egui::vec2(x, y);
        painter.line_segment([p(-5.0, -5.0), p(5.0, -5.0)], stroke);
        painter.line_segment([p(-2.0, -7.0), p(2.0, -7.0)], stroke);
        painter.add(egui::Shape::line(
            vec![p(-4.0, -4.0), p(-3.0, 6.0), p(3.0, 6.0), p(4.0, -4.0)],
            stroke,
        ));
    } else {
        for x in [-5.0, 0.0, 5.0] {
            painter.circle_filled(center + egui::vec2(x, 0.0), 1.2, color);
        }
    }
    response.on_hover_text(label)
}

fn dialogs(ui: &egui::Ui, entries: &mut Vec<InstalledContent>, state: &mut ContentListState) {
    if let Some(ids) = &state.confirm_bulk {
        let mut delete = false;
        let mut cancel = false;
        let modal =
            egui::Modal::new(egui::Id::unique("bulk_delete_mock_content")).show(ui.ctx(), |ui| {
                ui.label(format!("Remove {} selected entries?", ids.len()));
                ui.label(
                    egui::RichText::new(
                        "Removes mock entries only, including any hidden by filters.",
                    )
                    .small()
                    .color(theme::TEXT_SECONDARY),
                );
                ui.horizontal(|ui| {
                    cancel = ui.button("Cancel").clicked();
                    delete = ui
                        .button(egui::RichText::new("Delete").color(theme::ERROR))
                        .clicked();
                });
            });
        if delete {
            entries.retain(|entry| !ids.contains(&entry.id));
            state.selected.retain(|id| !ids.contains(id));
        }
        if delete || cancel || modal.should_close() {
            state.confirm_bulk = None;
        }
    }
    if let Some(id) = state.confirm_delete {
        if let Some(entry) = entries.iter().find(|entry| entry.id == id) {
            let mut delete = false;
            let mut cancel = false;
            let modal =
                egui::Modal::new(egui::Id::unique("delete_mock_content")).show(ui.ctx(), |ui| {
                    ui.label("Remove installed content?");
                    ui.label(entry.name);
                    ui.label(
                        egui::RichText::new("Removes this mock entry only.")
                            .small()
                            .color(theme::TEXT_SECONDARY),
                    );
                    ui.horizontal(|ui| {
                        cancel = ui.button("Cancel").clicked();
                        delete = ui
                            .button(egui::RichText::new("Delete").color(theme::ERROR))
                            .clicked();
                    });
                });
            if delete {
                entries.retain(|entry| entry.id != id);
                state.selected.remove(&id);
            }
            if delete || cancel || modal.should_close() {
                state.confirm_delete = None;
            }
        } else {
            state.confirm_delete = None;
        }
    }
    if let Some(id) = state.details {
        if let Some(entry) = entries.iter().find(|entry| entry.id == id) {
            let mut close = false;
            let modal =
                egui::Modal::new(egui::Id::unique("mock_content_details")).show(ui.ctx(), |ui| {
                    ui.label(entry.name);
                    ui.label("Content details will appear here.");
                    close = ui.button("Close").clicked();
                });
            if close || modal.should_close() {
                state.details = None;
            }
        } else {
            state.details = None;
        }
    }
}
