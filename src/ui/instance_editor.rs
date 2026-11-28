use eframe::egui::{self, RichText};

use super::content_toolbar::ContentToolbar;
use super::theme;
use crate::instances::Instance;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum EditorTab {
    #[default]
    Content,
    Files,
    Worlds,
    Screenshots,
    Logs,
}

impl EditorTab {
    fn label(self) -> &'static str {
        match self {
            Self::Content => "Content",
            Self::Files => "Files",
            Self::Worlds => "Worlds",
            Self::Screenshots => "Screenshots",
            Self::Logs => "Logs",
        }
    }
}

pub enum EditorAction {
    Primary(super::launch_controls::Command),
    None,
    Close,
    Settings,
    Logs,
}

pub fn show(
    ui: &mut egui::Ui,
    instance: &Instance,
    active_tab: &mut EditorTab,
    content_toolbar: &mut ContentToolbar,
    installed_content: &mut Vec<crate::content::InstalledContent>,
    content_list_state: &mut super::content_list::ContentListState,
    files_state: &mut super::files_browser::FilesState,
    worlds_state: &mut super::worlds::WorldsState,
    logs_state: &mut super::logs::LogsState,
    installation: &crate::installation_manager::InstallationView,
    launch: &crate::launch_manager::LaunchView,
) -> EditorAction {
    let mut close = false;
    let mut settings = false;
    let mut install_command = None;
    let mut open_logs = false;
    let mut open_accounts = false;
    egui::Frame::new()
        .inner_margin(theme::PANEL_PADDING)
        .show(ui, |ui| {
            egui::ScrollArea::horizontal()
                .id_salt("editor_header_scroll")
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.set_min_width(570.0);
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(RichText::new(instance.name.as_ref()).strong());
                            ui.horizontal(|ui| {
                                for value in [
                                    instance.loader.as_ref(),
                                    instance.playtime.as_ref(),
                                    instance.last_played.as_ref(),
                                ] {
                                    ui.label(
                                        RichText::new(value).small().color(theme::TEXT_SECONDARY),
                                    );
                                }
                            });
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            close = icon_button(ui, Icon::Close, "Close editor").clicked();
                            let _ = icon_button(ui, Icon::More, "More");
                            settings = icon_button(ui, Icon::Settings, "Settings").clicked();
                            install_command = super::launch_controls::primary_button(
                                ui,
                                installation,
                                launch,
                                160.0,
                            );
                        });
                    });
                });
            if launch.state.is_some() {
                ui.label(
                    RichText::new(format!("Process: {}", launch.label()))
                        .small()
                        .color(super::launch_controls::color(launch)),
                );
            }
            open_accounts=super::launch_controls::messages(ui, launch);
            ui.separator();
            ui.horizontal(|ui| {
                for tab in [
                    EditorTab::Content,
                    EditorTab::Files,
                    EditorTab::Worlds,
                    EditorTab::Screenshots,
                    EditorTab::Logs,
                ] {
                    let selected = *active_tab == tab;
                    let font = egui::FontId::monospace(theme::BODY_SIZE);
                    let width = ui.fonts_mut(|fonts| {
                        fonts
                            .layout_no_wrap(tab.label().to_owned(), font.clone(), theme::TEXT)
                            .size()
                            .x
                    }) + 12.0;
                    let (rect, response) = ui.allocate_exact_size(
                        egui::vec2(width, theme::CONTROL_HEIGHT),
                        egui::Sense::click(),
                    );
                    response.widget_info(|| {
                        egui::WidgetInfo::selected(
                            egui::Role::Tab,
                            ui.is_enabled(),
                            selected,
                            tab.label(),
                        )
                    });
                    if response.clicked() {
                        *active_tab = tab;
                    }
                    let color = if selected || response.hovered() || response.has_focus() {
                        theme::TEXT
                    } else {
                        theme::TEXT_SECONDARY
                    };
                    ui.painter().text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        tab.label(),
                        font,
                        color,
                    );
                    if selected {
                        ui.painter().line_segment(
                            [rect.left_bottom(), rect.right_bottom()],
                            egui::Stroke::new(theme::SELECTION_INDICATOR_WIDTH, theme::ACCENT),
                        );
                    }
                }
            });
            ui.add_space(theme::SPACE);
            if *active_tab == EditorTab::Content {
                content_toolbar.show(ui);
                super::content_list::show(
                    ui,
                    installed_content,
                    content_toolbar,
                    content_list_state,
                );
            } else if *active_tab == EditorTab::Files {
                super::files_browser::show(ui, files_state);
            } else if *active_tab == EditorTab::Worlds {
                super::worlds::show(ui, worlds_state);
            } else if *active_tab == EditorTab::Screenshots {
                ui.label(RichText::new("Screenshots").strong());
                ui.label(RichText::new("Screenshot browsing is not connected yet.").color(theme::TEXT_SECONDARY));
                ui.label(RichText::new("Minecraft saves screenshots in this instance's .minecraft/screenshots folder.").small().color(theme::TEXT_SECONDARY));
            } else {
                open_logs = super::logs::show(
                    ui,
                    logs_state,
                    launch.process.as_ref().is_some_and(|p| p.state.is_active()),
                );
            }
        });
    if open_accounts {
        EditorAction::Primary(super::launch_controls::Command::Accounts)
    } else if close {
        EditorAction::Close
    } else if settings {
        EditorAction::Settings
    } else if open_logs {
        EditorAction::Logs
    } else if let Some(command) = install_command {
        EditorAction::Primary(command)
    } else {
        EditorAction::None
    }
}

#[derive(Clone, Copy)]
enum Icon {
    Settings,
    More,
    Close,
}

fn icon_button(ui: &mut egui::Ui, icon: Icon, label: &str) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(theme::CONTROL_HEIGHT, theme::CONTROL_HEIGHT),
        egui::Sense::click(),
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), label));
    let color = if response.hovered() || response.has_focus() {
        theme::TEXT
    } else {
        theme::TEXT_SECONDARY
    };
    let painter = ui.painter();
    let c = rect.center();
    let stroke = egui::Stroke::new(1.2, color);
    match icon {
        Icon::Close => {
            painter.line_segment(
                [c + egui::vec2(-5.0, -5.0), c + egui::vec2(5.0, 5.0)],
                stroke,
            );
            painter.line_segment(
                [c + egui::vec2(-5.0, 5.0), c + egui::vec2(5.0, -5.0)],
                stroke,
            );
        }
        Icon::More => {
            for x in [-5.0, 0.0, 5.0] {
                painter.circle_filled(c + egui::vec2(x, 0.0), 1.3, color);
            }
        }
        Icon::Settings => {
            painter.circle_stroke(c, 5.0, stroke);
            painter.circle_stroke(c, 2.0, stroke);
            for i in 0..8 {
                let angle = i as f32 * std::f32::consts::TAU / 8.0;
                let direction = egui::vec2(angle.cos(), angle.sin());
                painter.line_segment([c + direction * 5.0, c + direction * 7.0], stroke);
            }
        }
    }
    response.on_hover_text(label)
}
