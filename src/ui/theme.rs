use eframe::egui::{
    self, Color32, CornerRadius, FontFamily, FontId, Margin, Shadow, Stroke, TextStyle, Vec2,
};

pub const BACKGROUND: Color32 = Color32::from_rgb(0x0b, 0x0b, 0x0b);
pub const SIDEBAR: Color32 = Color32::from_rgb(0x10, 0x10, 0x10);
pub const PANEL: Color32 = Color32::from_rgb(0x14, 0x14, 0x14);
pub const HOVER: Color32 = Color32::from_rgb(0x20, 0x20, 0x20);
pub const BORDER: Color32 = Color32::from_rgb(0x29, 0x29, 0x29);
pub const TEXT: Color32 = Color32::from_rgb(0xe5, 0xe0, 0xd6);
pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(0x96, 0x91, 0x8a);
pub const ACCENT: Color32 = Color32::from_rgb(0xed, 0x9b, 0x0e);
pub const SUCCESS: Color32 = Color32::from_rgb(0x79, 0xb8, 0x5b);
pub const ERROR: Color32 = Color32::from_rgb(0xd4, 0x5d, 0x55);

pub const SPACE: f32 = 8.0;
pub const PANEL_PADDING: i8 = 16;
pub const CONTROL_HEIGHT: f32 = 30.0;
pub const BODY_SIZE: f32 = 14.0;
pub const SMALL_SIZE: f32 = 12.0;
pub const BORDER_WIDTH: f32 = 1.0;
pub const CORNER_RADIUS: u8 = 2;
pub const SELECTION_INDICATOR_WIDTH: f32 = 2.0;
pub const NAV_PADDING: f32 = 16.0;

pub fn menu_action(ui: &mut egui::Ui, label: &str, primary: bool) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(160.0, CONTROL_HEIGHT), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), label));
    let highlighted = response.hovered() || response.has_focus();
    if highlighted {
        ui.painter().rect_filled(rect, 0, PANEL);
        ui.painter().rect_filled(
            egui::Rect::from_min_size(
                rect.min,
                Vec2::new(SELECTION_INDICATOR_WIDTH, rect.height()),
            ),
            0,
            ACCENT,
        );
    }
    ui.painter().text(
        egui::pos2(rect.left() + NAV_PADDING, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        FontId::monospace(BODY_SIZE),
        if primary || highlighted {
            ACCENT
        } else {
            TEXT_SECONDARY
        },
    );
    response
}

/// Applies the shared defaults used by all Chunk components.
pub fn apply(ctx: &egui::Context) {
    let mut style = (*ctx.style_of(egui::Theme::Dark)).clone();
    for (text_style, size) in [
        (TextStyle::Small, SMALL_SIZE),
        (TextStyle::Body, BODY_SIZE),
        (TextStyle::Button, BODY_SIZE),
        (TextStyle::Monospace, BODY_SIZE),
        (TextStyle::Heading, 16.0),
    ] {
        style
            .text_styles
            .insert(text_style, FontId::new(size, FontFamily::Monospace));
    }
    style.spacing.item_spacing = Vec2::new(SPACE, SPACE);
    style.spacing.button_padding = Vec2::new(10.0, 5.0);
    style.spacing.interact_size.y = CONTROL_HEIGHT;
    style.spacing.window_margin = Margin::same(PANEL_PADDING);

    let mut visuals = egui::Visuals::dark();
    visuals.override_text_color = None;
    visuals.weak_text_color = Some(TEXT_SECONDARY);
    visuals.panel_fill = BACKGROUND;
    visuals.window_fill = PANEL;
    visuals.extreme_bg_color = BACKGROUND;
    visuals.faint_bg_color = PANEL;
    visuals.text_edit_bg_color = Some(BACKGROUND);
    visuals.code_bg_color = PANEL;
    visuals.hyperlink_color = ACCENT;
    visuals.warn_fg_color = ACCENT;
    visuals.error_fg_color = ERROR;
    visuals.window_stroke = Stroke::new(BORDER_WIDTH, BORDER);
    visuals.window_corner_radius = CornerRadius::same(CORNER_RADIUS);
    visuals.menu_corner_radius = CornerRadius::same(CORNER_RADIUS);
    visuals.window_shadow = Shadow::NONE;
    visuals.popup_shadow = Shadow::NONE;
    visuals.selection.bg_fill = PANEL;
    visuals.selection.stroke = Stroke::new(BORDER_WIDTH, ACCENT);
    visuals.text_cursor.stroke = Stroke::new(BORDER_WIDTH, ACCENT);

    for widget in [
        &mut visuals.widgets.noninteractive,
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
        &mut visuals.widgets.open,
    ] {
        widget.bg_fill = PANEL;
        widget.weak_bg_fill = PANEL;
        widget.bg_stroke = Stroke::new(BORDER_WIDTH, BORDER);
        widget.fg_stroke = Stroke::new(BORDER_WIDTH, TEXT);
        widget.corner_radius = CornerRadius::same(CORNER_RADIUS);
        widget.expansion = 0.0;
    }
    visuals.widgets.hovered.bg_fill = HOVER;
    visuals.widgets.hovered.weak_bg_fill = visuals.widgets.hovered.bg_fill;
    visuals.widgets.active.bg_stroke = Stroke::new(BORDER_WIDTH, ACCENT);
    visuals.widgets.open.bg_stroke = Stroke::new(BORDER_WIDTH, ACCENT);
    style.visuals = visuals;
    ctx.set_style_of(egui::Theme::Dark, style);
    ctx.set_theme(egui::Theme::Dark);
}

/// A full-width, left-aligned terminal-style navigation row.
pub fn selectable_row(ui: &mut egui::Ui, selected: bool, text: &str) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(ui.available_width(), CONTROL_HEIGHT),
        egui::Sense::click(),
    );
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::Button, ui.is_enabled(), selected, text)
    });
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        if selected || response.hovered() {
            painter.rect_filled(rect, 0, if response.hovered() { HOVER } else { PANEL });
        }
        if selected {
            let indicator = egui::Rect::from_min_max(
                rect.min,
                egui::pos2(rect.left() + SELECTION_INDICATOR_WIDTH, rect.bottom()),
            );
            painter.rect_filled(indicator, 0, ACCENT);
            painter.text(
                egui::pos2(rect.left() + NAV_PADDING, rect.center().y),
                egui::Align2::LEFT_CENTER,
                ">",
                FontId::monospace(BODY_SIZE),
                ACCENT,
            );
        }
        painter.text(
            egui::pos2(rect.left() + NAV_PADDING + 16.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            text,
            FontId::monospace(BODY_SIZE),
            if selected { ACCENT } else { TEXT_SECONDARY },
        );
        if response.has_focus() {
            painter.rect_stroke(
                rect.shrink(0.5),
                0,
                Stroke::new(BORDER_WIDTH, ACCENT),
                egui::StrokeKind::Inside,
            );
        }
    }
    response
}
