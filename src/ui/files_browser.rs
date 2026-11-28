use super::theme;
use crate::mock_files::{self, FileEntry};
use eframe::egui::{self, Align2, FontId, Pos2, Rect, Sense, Stroke, Vec2};

pub struct FilesState {
    current: u32,
    selected: Option<u32>,
}

impl Default for FilesState {
    fn default() -> Self {
        Self {
            current: 1,
            selected: None,
        }
    }
}

impl FilesState {
    fn navigate(&mut self, id: u32) {
        if mock_files::get(id).is_some_and(|entry| entry.folder) {
            self.current = id;
            self.selected = None;
        }
    }
}

pub fn show(ui: &mut egui::Ui, state: &mut FilesState) {
    ui.label(
        egui::RichText::new("Preview: sample files, not this instance's actual files.")
            .small()
            .color(theme::TEXT_SECONDARY),
    );
    ui.horizontal(|ui| {
        let parent = mock_files::get(state.current).and_then(|entry| entry.parent);
        if ui
            .add_enabled(parent.is_some(), egui::Button::new("← Back"))
            .clicked()
        {
            if let Some(id) = parent {
                state.navigate(id);
            }
        }
        let mut path = Vec::new();
        let mut cursor = Some(state.current);
        while let Some(id) = cursor {
            if let Some(entry) = mock_files::get(id) {
                path.push(entry);
                cursor = entry.parent;
            } else {
                break;
            }
        }
        path.reverse();
        for (index, entry) in path.iter().enumerate() {
            if index > 0 {
                ui.label(egui::RichText::new(">").color(theme::TEXT_SECONDARY));
            }
            if ui.add(egui::Button::new(entry.name).frame(false)).clicked() {
                state.navigate(entry.id);
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let _ = ui.add(egui::Button::new("↻ Refresh").frame(false));
        });
    });
    let mut open_folder = None;
    egui::ScrollArea::both()
        .id_salt(("mock_file_list", state.current))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width().max(640.0));
            ui.spacing_mut().item_spacing.y = 0.0;
            let (header, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 30.0), Sense::hover());
            columns(ui, header, ["NAME", "TYPE", "SIZE", "LAST MODIFIED"], true);
            separator(ui, header);
            for entry in mock_files::children(state.current) {
                ui.push_id(entry.id, |ui| {
                    if file_row(
                        ui,
                        entry,
                        state.selected == Some(entry.id),
                        &mut state.selected,
                    ) {
                        open_folder = Some(entry.id);
                    }
                });
            }
        });
    if let Some(id) = open_folder {
        state.navigate(id);
    }
}

fn file_row(
    ui: &mut egui::Ui,
    entry: &FileEntry,
    selected: bool,
    selection: &mut Option<u32>,
) -> bool {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 36.0), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return false;
    }
    let hit = Rect::from_min_max(rect.min, Pos2::new(rect.right() - 36.0, rect.bottom()));
    let response = ui.interact(hit, ui.scope_id().with("row"), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::Button, ui.is_enabled(), selected, entry.name)
    });
    if response.clicked() || response.double_clicked() || response.secondary_clicked() {
        *selection = Some(entry.id);
    }
    response.context_menu(file_menu);
    if selected || response.hovered() {
        ui.painter()
            .rect_filled(rect, 0, if selected { theme::PANEL } else { theme::HOVER });
    }
    if selected {
        ui.painter().rect_filled(
            Rect::from_min_size(
                rect.min,
                Vec2::new(theme::SELECTION_INDICATOR_WIDTH, rect.height()),
            ),
            0,
            theme::ACCENT,
        );
    }
    draw_icon(
        ui,
        Pos2::new(rect.left() + 14.0, rect.center().y),
        entry.folder,
    );
    columns(
        ui,
        rect,
        [entry.name, entry.kind, entry.size, entry.modified],
        false,
    );
    let menu_rect = Rect::from_center_size(
        Pos2::new(rect.right() - 18.0, rect.center().y),
        Vec2::splat(theme::CONTROL_HEIGHT),
    );
    let menu = ui.interact(menu_rect, ui.scope_id().with("more"), Sense::click());
    menu.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Button,
            ui.is_enabled(),
            format!("Actions for {}", entry.name),
        )
    });
    let color = if menu.hovered() || menu.has_focus() {
        theme::TEXT
    } else {
        theme::TEXT_SECONDARY
    };
    for x in [-5.0, 0.0, 5.0] {
        ui.painter()
            .circle_filled(menu_rect.center() + egui::vec2(x, 0.0), 1.2, color);
    }
    if menu.clicked() {
        *selection = Some(entry.id);
    }
    egui::Popup::menu(&menu).show(file_menu);
    separator(ui, rect);
    entry.folder && response.double_clicked()
}

fn file_menu(ui: &mut egui::Ui) {
    ui.spacing_mut().item_spacing.y = 0.0;
    for label in [
        "Rename",
        "Copy filename",
        "Copy Path",
        "Open in Folder",
        "Delete",
    ] {
        if theme::menu_action(ui, label, false).clicked() {
            ui.close();
        }
    }
}

fn columns(ui: &egui::Ui, rect: Rect, values: [&str; 4], header: bool) {
    let positions = [0.0, 0.48, 0.62, 0.74];
    for (index, value) in values.into_iter().enumerate() {
        let left = rect.left() + rect.width() * positions[index];
        let right = if index < 3 {
            rect.left() + rect.width() * positions[index + 1]
        } else {
            rect.right() - 36.0
        };
        let clip = Rect::from_min_max(Pos2::new(left, rect.top()), Pos2::new(right, rect.bottom()));
        ui.painter().with_clip_rect(clip).text(
            Pos2::new(left + if index == 0 { 36.0 } else { 8.0 }, rect.center().y),
            Align2::LEFT_CENTER,
            value,
            FontId::monospace(if header {
                theme::SMALL_SIZE
            } else {
                theme::BODY_SIZE
            }),
            if header || index > 0 {
                theme::TEXT_SECONDARY
            } else {
                theme::TEXT
            },
        );
    }
}

fn draw_icon(ui: &egui::Ui, center: Pos2, folder: bool) {
    let p = |x, y| center + egui::vec2(x, y);
    let stroke = Stroke::new(1.0, theme::TEXT_SECONDARY);
    let points = if folder {
        vec![
            p(-6.0, 5.0),
            p(-6.0, -5.0),
            p(-2.0, -5.0),
            p(0.0, -3.0),
            p(6.0, -3.0),
            p(6.0, 5.0),
            p(-6.0, 5.0),
        ]
    } else {
        vec![
            p(-5.0, -7.0),
            p(2.0, -7.0),
            p(5.0, -4.0),
            p(5.0, 7.0),
            p(-5.0, 7.0),
            p(-5.0, -7.0),
        ]
    };
    ui.painter().add(egui::Shape::line(points, stroke));
}

fn separator(ui: &egui::Ui, rect: Rect) {
    ui.painter().line_segment(
        [rect.left_bottom(), rect.right_bottom()],
        Stroke::new(theme::BORDER_WIDTH, theme::BORDER),
    );
}
