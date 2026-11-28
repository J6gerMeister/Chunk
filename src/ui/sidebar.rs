use eframe::egui::{self, RichText};

use super::theme;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Instances,
    Downloads,
    Accounts,
    Settings,
    Logs,
}

impl Page {
    const ALL: [(Self, &'static str); 5] = [
        (Self::Instances, "Instances"),
        (Self::Downloads, "Downloads"),
        (Self::Accounts, "Accounts"),
        (Self::Settings, "Settings"),
        (Self::Logs, "Logs"),
    ];
}

pub struct Sidebar {
    icon: egui::TextureHandle,
}

impl Sidebar {
    pub fn new(ctx: &egui::Context) -> Self {
        // This is the same default icon eframe uses for the native window.
        let icon = eframe::icon_data::from_png_bytes(include_bytes!("icon.png"))
            .expect("the bundled application icon is valid");
        let image = egui::ColorImage::from_rgba_unmultiplied(
            [icon.width as usize, icon.height as usize],
            &icon.rgba,
        );
        Self {
            icon: ctx.load_texture("application_icon", image, egui::TextureOptions::LINEAR),
        }
    }

    pub fn show(
        &self,
        ui: &mut egui::Ui,
        selected_page: &mut Page,
        editing_instance: &mut Option<usize>,
        instances: &[crate::instances::Instance],
        creation_name: Option<&str>,
        logs_requested: &mut bool,
        accounts: Option<&crate::accounts::AccountManager>,
        account_command: &mut Option<crate::accounts::Command>,
    ) -> bool {
        let mut navigated = false;
        egui::Panel::left("sidebar")
            .exact_size(200.0)
            .resizable(false)
            .frame(egui::Frame::new().fill(theme::SIDEBAR))
            .show(ui, |ui| {
                egui::Panel::bottom("sidebar_status")
                    .resizable(false)
                    .show_separator_line(false)
                    .frame(
                        egui::Frame::new()
                            .fill(theme::SIDEBAR)
                            .inner_margin(theme::PANEL_PADDING),
                    )
                    .show(ui, |ui| {
                        if let Some(accounts) = accounts {
                            if let Some(command) = super::accounts::sidebar(ui, accounts) {
                                *account_command = Some(command);
                                *selected_page = Page::Accounts;
                                *editing_instance = None;
                                navigated = true;
                            }
                            ui.separator();
                        }
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("●").color(theme::SUCCESS));
                            ui.label("Ready");
                        });
                        ui.label(
                            RichText::new(concat!("v", env!("CARGO_PKG_VERSION")))
                                .small()
                                .color(theme::TEXT_SECONDARY),
                        );
                    });

                egui::Frame::new()
                    .inner_margin(theme::PANEL_PADDING)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.add(egui::Image::new((self.icon.id(), egui::vec2(20.0, 20.0))));
                            ui.label(RichText::new("Chunk").strong());
                        });
                    });
                ui.spacing_mut().item_spacing.y = 0.0;
                for (page, label) in Page::ALL {
                    let is_parent = page == Page::Instances
                        && (editing_instance.is_some() || creation_name.is_some());
                    let response =
                        theme::selectable_row(ui, *selected_page == page && !is_parent, label);
                    if is_parent {
                        let center = egui::pos2(
                            response.rect.left() + theme::NAV_PADDING + 4.0,
                            response.rect.center().y,
                        );
                        ui.painter().line_segment(
                            [
                                center + egui::vec2(-3.0, -1.5),
                                center + egui::vec2(0.0, 1.5),
                            ],
                            egui::Stroke::new(1.0, theme::TEXT_SECONDARY),
                        );
                        ui.painter().line_segment(
                            [
                                center + egui::vec2(0.0, 1.5),
                                center + egui::vec2(3.0, -1.5),
                            ],
                            egui::Stroke::new(1.0, theme::TEXT_SECONDARY),
                        );
                    }
                    if response.clicked() {
                        if page == Page::Logs {
                            *logs_requested = true;
                            continue;
                        }
                        *selected_page = page;
                        *editing_instance = None;
                        navigated = true;
                    }
                    if page == Page::Instances {
                        if let Some(index) = *editing_instance {
                            nested_instance(ui, instances[index].name.as_ref());
                        } else if let Some(name) = creation_name {
                            nested_instance(
                                ui,
                                if name.trim().is_empty() {
                                    "Unnamed instance"
                                } else {
                                    name
                                },
                            );
                        }
                    }
                }
            });
        navigated
    }
}

fn nested_instance(ui: &mut egui::Ui, name: &str) {
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), theme::CONTROL_HEIGHT),
        egui::Sense::click(),
    );
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::Button, ui.is_enabled(), true, name)
    });
    ui.painter().rect_filled(
        rect,
        0,
        if response.hovered() {
            theme::HOVER
        } else {
            theme::PANEL
        },
    );
    ui.painter().rect_filled(
        egui::Rect::from_min_size(
            rect.min,
            egui::vec2(theme::SELECTION_INDICATOR_WIDTH, rect.height()),
        ),
        0,
        theme::ACCENT,
    );
    let pos = egui::pos2(rect.left() + 42.0, rect.center().y);
    ui.painter().text(
        egui::pos2(rect.left() + 26.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        ">",
        egui::FontId::monospace(theme::BODY_SIZE),
        theme::ACCENT,
    );
    let galley = ui.painter().layout_no_wrap(
        name.to_owned(),
        egui::FontId::monospace(theme::BODY_SIZE),
        theme::ACCENT,
    );
    let icon_x = (pos.x + galley.size().x + 8.0).min(rect.right() - 16.0);
    ui.painter()
        .with_clip_rect(egui::Rect::from_min_max(
            rect.min,
            egui::pos2(icon_x - 4.0, rect.bottom()),
        ))
        .galley(
            egui::pos2(pos.x, pos.y - galley.size().y / 2.0),
            galley,
            theme::ACCENT,
        );
    let stroke = egui::Stroke::new(1.0, theme::ACCENT);
    ui.painter().add(egui::Shape::line(
        vec![
            egui::pos2(icon_x, pos.y + 5.0),
            egui::pos2(icon_x + 1.0, pos.y + 2.0),
            egui::pos2(icon_x + 7.0, pos.y - 4.0),
            egui::pos2(icon_x + 9.0, pos.y - 2.0),
            egui::pos2(icon_x + 3.0, pos.y + 4.0),
            egui::pos2(icon_x, pos.y + 5.0),
        ],
        stroke,
    ));
}
