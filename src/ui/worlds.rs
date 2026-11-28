use eframe::egui::{self, Align2, FontId, Pos2, Rect, Sense, Stroke, Vec2};

use super::theme;
use crate::mock_worlds::{self, World};

pub struct WorldsState {
    worlds: Vec<World>,
    search: String,
    selected: Option<u32>,
    confirm_delete: Option<u32>,
    details: Option<u32>,
    filter: WorldFilter,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum WorldFilter {
    #[default]
    All,
    Multiplayer,
    Singleplayer,
}

impl Default for WorldsState {
    fn default() -> Self {
        Self {
            worlds: mock_worlds::worlds(),
            search: String::new(),
            selected: None,
            confirm_delete: None,
            details: None,
            filter: WorldFilter::All,
        }
    }
}

impl WorldsState {
    pub fn empty() -> Self {
        Self {
            worlds: Vec::new(),
            ..Self::default()
        }
    }
}

pub fn show(ui: &mut egui::Ui, state: &mut WorldsState) {
    ui.label(
        egui::RichText::new(
            "World discovery is not connected yet; this view does not scan your saves.",
        )
        .small()
        .color(theme::TEXT_SECONDARY),
    );
    ui.horizontal(|ui| {
        egui::Frame::new()
            .fill(theme::BACKGROUND)
            .stroke(Stroke::new(theme::BORDER_WIDTH, theme::BORDER))
            .inner_margin(egui::Margin::symmetric(8, 0))
            .show(ui, |ui| {
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let (rect, _) = ui.allocate_exact_size(
                        Vec2::new(15.0, theme::CONTROL_HEIGHT - 2.0),
                        Sense::hover(),
                    );
                    let center = rect.center() + egui::vec2(-1.0, -1.0);
                    let stroke = Stroke::new(1.0, theme::TEXT_SECONDARY);
                    ui.painter().circle_stroke(center, 4.0, stroke);
                    ui.painter().line_segment(
                        [center + egui::vec2(3.0, 3.0), center + egui::vec2(6.0, 6.0)],
                        stroke,
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut state.search)
                            .hint_text("Search worlds...")
                            .desired_width(235.0)
                            .min_size(Vec2::new(235.0, theme::CONTROL_HEIGHT - 2.0))
                            .align(Align2::LEFT_CENTER)
                            .frame(egui::Frame::NONE),
                    );
                });
            });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let _ = ui.add(egui::Button::new("↻ Refresh").frame(false));
        });
    });
    ui.horizontal(|ui| {
        for (filter, label) in [
            (WorldFilter::All, "All"),
            (WorldFilter::Multiplayer, "Multiplayer"),
            (WorldFilter::Singleplayer, "Singleplayer"),
        ] {
            let selected = state.filter == filter;
            let font = FontId::monospace(theme::BODY_SIZE);
            let width = ui.fonts_mut(|fonts| {
                fonts
                    .layout_no_wrap(label.to_owned(), font.clone(), theme::TEXT)
                    .size()
                    .x
            }) + 16.0;
            let (rect, response) =
                ui.allocate_exact_size(Vec2::new(width, theme::CONTROL_HEIGHT), Sense::click());
            response.widget_info(|| {
                egui::WidgetInfo::selected(egui::Role::Button, ui.is_enabled(), selected, label)
            });
            if response.clicked() {
                state.filter = filter;
            }
            if selected {
                ui.painter().rect_stroke(
                    rect.shrink(0.5),
                    0,
                    Stroke::new(theme::BORDER_WIDTH, theme::ACCENT),
                    egui::StrokeKind::Inside,
                );
            }
            let color = if selected || response.hovered() || response.has_focus() {
                theme::TEXT
            } else {
                theme::TEXT_SECONDARY
            };
            ui.painter()
                .text(rect.center(), Align2::CENTER_CENTER, label, font, color);
        }
    });
    let query = state.search.trim().to_lowercase();
    egui::ScrollArea::both()
        .id_salt("worlds_list")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width().max(640.0));
            ui.spacing_mut().item_spacing.y = 0.0;
            for world in state.worlds.iter().filter(|world| {
                world.name.to_lowercase().contains(&query)
                    && match state.filter {
                        WorldFilter::All => true,
                        WorldFilter::Multiplayer => world.multiplayer,
                        WorldFilter::Singleplayer => !world.multiplayer,
                    }
            }) {
                ui.push_id(world.id, |ui| {
                    row(
                        ui,
                        world,
                        &mut state.selected,
                        &mut state.confirm_delete,
                        &mut state.details,
                    )
                });
            }
        });
    dialogs(ui, state);
}

fn row(
    ui: &mut egui::Ui,
    world: &World,
    selected: &mut Option<u32>,
    confirm_delete: &mut Option<u32>,
    details: &mut Option<u32>,
) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 60.0), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let hit = Rect::from_min_max(rect.min, Pos2::new(rect.right() - 36.0, rect.bottom()));
    let response = ui.interact(hit, ui.scope_id().with("world_row"), Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::Role::Button,
            ui.is_enabled(),
            *selected == Some(world.id),
            world.name,
        )
    });
    if response.clicked() || response.secondary_clicked() {
        *selected = Some(world.id);
    }
    response.context_menu(|ui| world_menu(ui, world.id, confirm_delete, details));
    let is_selected = *selected == Some(world.id);
    let painter = ui.painter();
    if is_selected || response.hovered() {
        painter.rect_filled(
            rect,
            0,
            if is_selected {
                theme::PANEL
            } else {
                theme::HOVER
            },
        );
    }
    if is_selected {
        painter.rect_filled(
            Rect::from_min_size(
                rect.min,
                Vec2::new(theme::SELECTION_INDICATOR_WIDTH, rect.height()),
            ),
            0,
            theme::ACCENT,
        );
    }
    let thumbnail = Rect::from_center_size(
        Pos2::new(rect.left() + 25.0, rect.center().y),
        Vec2::splat(34.0),
    );
    painter.rect_filled(thumbnail, 0, theme::HOVER);
    painter.rect_filled(
        Rect::from_min_max(
            Pos2::new(thumbnail.left(), thumbnail.center().y + 3.0),
            thumbnail.max,
        ),
        0,
        theme::SUCCESS.gamma_multiply(0.55),
    );
    painter.rect_stroke(
        thumbnail,
        0,
        Stroke::new(theme::BORDER_WIDTH, theme::BORDER),
        egui::StrokeKind::Inside,
    );
    let y = rect.center().y;
    let name_x = rect.left() + 54.0;
    let middle_x = rect.left() + rect.width() * 0.45;
    let right_x = rect.left() + rect.width() * 0.72;
    let pair = |left: f32, right: f32, top: &str, bottom: &str, top_color: egui::Color32| {
        let clip = Rect::from_min_max(Pos2::new(left, rect.top()), Pos2::new(right, rect.bottom()));
        let p = painter.with_clip_rect(clip);
        p.text(
            Pos2::new(left, y - 9.0),
            Align2::LEFT_CENTER,
            top,
            FontId::monospace(theme::BODY_SIZE),
            top_color,
        );
        p.text(
            Pos2::new(left, y + 10.0),
            Align2::LEFT_CENTER,
            bottom,
            FontId::monospace(theme::SMALL_SIZE),
            theme::TEXT_SECONDARY,
        );
    };
    pair(
        name_x,
        middle_x - 8.0,
        world.name,
        world.mode,
        if is_selected {
            theme::ACCENT
        } else {
            theme::TEXT
        },
    );
    pair(
        middle_x,
        right_x - 8.0,
        world.version,
        world.size,
        theme::TEXT,
    );
    let date_clip = Rect::from_min_max(
        Pos2::new(right_x, rect.top()),
        Pos2::new(rect.right() - 40.0, rect.bottom()),
    );
    painter.with_clip_rect(date_clip).text(
        Pos2::new(right_x, y),
        Align2::LEFT_CENTER,
        world.last_played,
        FontId::monospace(theme::BODY_SIZE),
        theme::TEXT_SECONDARY,
    );
    let menu_rect = Rect::from_center_size(
        Pos2::new(rect.right() - 18.0, y),
        Vec2::splat(theme::CONTROL_HEIGHT),
    );
    let menu = ui.interact(menu_rect, ui.scope_id().with("world_menu"), Sense::click());
    menu.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Button,
            ui.is_enabled(),
            format!("Actions for {}", world.name),
        )
    });
    let color = if menu.hovered() || menu.has_focus() {
        theme::TEXT
    } else {
        theme::TEXT_SECONDARY
    };
    for x in [-5.0, 0.0, 5.0] {
        painter.circle_filled(menu_rect.center() + egui::vec2(x, 0.0), 1.2, color);
    }
    if menu.clicked() {
        *selected = Some(world.id);
    }
    egui::Popup::menu(&menu).show(|ui| world_menu(ui, world.id, confirm_delete, details));
    painter.line_segment(
        [rect.left_bottom(), rect.right_bottom()],
        Stroke::new(theme::BORDER_WIDTH, theme::BORDER),
    );
}

fn world_menu(
    ui: &mut egui::Ui,
    id: u32,
    confirm_delete: &mut Option<u32>,
    details: &mut Option<u32>,
) {
    ui.spacing_mut().item_spacing.y = 0.0;
    if theme::menu_action(ui, "Play world", true).clicked() {
        ui.close();
    }
    if theme::menu_action(ui, "Refresh", false).clicked() {
        ui.close();
    }
    if theme::menu_action(ui, "Edit", false).clicked() {
        ui.close();
    }
    if theme::menu_action(ui, "Open Folder", false).clicked() {
        ui.close();
    }
    if theme::menu_action(ui, "View Details", false).clicked() {
        *details = Some(id);
        ui.close();
    }
    if theme::menu_action(ui, "Delete", false).clicked() {
        *confirm_delete = Some(id);
        ui.close();
    }
}

fn dialogs(ui: &egui::Ui, state: &mut WorldsState) {
    if let Some(id) = state.confirm_delete {
        if let Some(world) = state.worlds.iter().find(|world| world.id == id) {
            let mut delete = false;
            let mut cancel = false;
            let modal =
                egui::Modal::new(egui::Id::unique("delete_mock_world")).show(ui.ctx(), |ui| {
                    ui.label("Remove world?");
                    ui.label(world.name);
                    ui.label(
                        egui::RichText::new("Removes this mock world only.")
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
                state.worlds.retain(|world| world.id != id);
                if state.selected == Some(id) {
                    state.selected = None;
                }
            }
            if delete || cancel || modal.should_close() {
                state.confirm_delete = None;
            }
        } else {
            state.confirm_delete = None;
        }
    }
    if let Some(id) = state.details {
        if let Some(world) = state.worlds.iter().find(|world| world.id == id) {
            let mut close = false;
            let modal =
                egui::Modal::new(egui::Id::unique("mock_world_details")).show(ui.ctx(), |ui| {
                    ui.label(world.name);
                    ui.label("World details will appear here.");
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
