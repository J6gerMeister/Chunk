use eframe::egui::{self, Align2, FontId, RichText, Stroke, Vec2};

use super::theme;
use crate::{instances::Instance, java_memory::JavaMemorySettings};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Tab {
    #[default]
    Console,
    DownloadQueue,
    Debug,
}

impl Tab {
    fn label(self) -> &'static str {
        match self {
            Self::Console => "Console",
            Self::DownloadQueue => "Download Queue",
            Self::Debug => "Debug",
        }
    }
}

#[derive(Default)]
pub struct TerminalDock {
    tab: Tab,
    collapsed: bool,
    command: String,
    diagnostics: crate::launcher_console::LauncherConsole,
}

impl TerminalDock {
    pub fn log(&mut self, level: crate::launcher_console::Level, message: impl Into<String>) {
        self.diagnostics.push(level, message);
    }
    pub fn show_queue(&mut self) {
        self.tab = Tab::DownloadQueue;
        self.collapsed = false;
    }
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        instance: &Instance,
        java: &JavaMemorySettings,
        queue_entries: &[(String, crate::installation_manager::InstallationView)],
    ) -> Option<crate::installation_manager::Command> {
        self.show_inner(ui, Some((instance, java)), queue_entries)
    }
    pub fn show_empty(
        &mut self,
        ui: &mut egui::Ui,
        queue_entries: &[(String, crate::installation_manager::InstallationView)],
    ) -> Option<crate::installation_manager::Command> {
        self.show_inner(ui, None, queue_entries)
    }
    fn show_inner(
        &mut self,
        ui: &mut egui::Ui,
        instance: Option<(&Instance, &JavaMemorySettings)>,
        queue_entries: &[(String, crate::installation_manager::InstallationView)],
    ) -> Option<crate::installation_manager::Command> {
        let mut command = None;
        let height = if self.collapsed {
            38.0
        } else {
            (ui.available_height() * 0.32).clamp(38.0, 230.0)
        };
        egui::Panel::bottom("terminal_dock")
            .exact_size(height)
            .resizable(false)
            .frame(egui::Frame::new().fill(theme::BACKGROUND))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.add_space(theme::SPACE);
                    for tab in [Tab::Console, Tab::DownloadQueue, Tab::Debug] {
                        let selected = self.tab == tab;
                        let font = FontId::monospace(theme::BODY_SIZE);
                        let width = ui.fonts_mut(|fonts| {
                            fonts
                                .layout_no_wrap(tab.label().to_owned(), font.clone(), theme::TEXT)
                                .size()
                                .x
                        }) + 12.0;
                        let (rect, response) = ui.allocate_exact_size(
                            Vec2::new(width, theme::CONTROL_HEIGHT),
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
                            self.tab = tab;
                        }
                        let color = if selected {
                            theme::ACCENT
                        } else if response.hovered() || response.has_focus() {
                            theme::TEXT
                        } else {
                            theme::TEXT_SECONDARY
                        };
                        ui.painter().text(
                            rect.center(),
                            Align2::CENTER_CENTER,
                            tab.label(),
                            font,
                            color,
                        );
                        if selected {
                            ui.painter().line_segment(
                                [rect.left_bottom(), rect.right_bottom()],
                                Stroke::new(theme::SELECTION_INDICATOR_WIDTH, theme::ACCENT),
                            );
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.add_space(theme::SPACE);
                        let text = if self.collapsed { "⌃" } else { "⌄" };
                        if ui
                            .add(egui::Button::new(text).frame(false))
                            .on_hover_text(if self.collapsed {
                                "Expand terminal"
                            } else {
                                "Collapse terminal"
                            })
                            .clicked()
                        {
                            self.collapsed = !self.collapsed;
                        }
                    });
                });
                if self.collapsed {
                    return;
                }
                ui.separator();
                if self.tab == Tab::Console {
                    egui::Panel::bottom("terminal_input")
                        .resizable(false)
                        .show_separator_line(false)
                        .frame(
                            egui::Frame::new()
                                .fill(theme::BACKGROUND)
                                .inner_margin(egui::Margin::symmetric(8, 2)),
                        )
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(">").color(theme::ACCENT));
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.command)
                                        .desired_width(ui.available_width())
                                        .hint_text("Filter launcher diagnostics")
                                        .char_limit(256)
                                        .frame(egui::Frame::NONE),
                                );
                            });
                        });
                }
                egui::CentralPanel::default()
                    .frame(
                        egui::Frame::new()
                            .fill(theme::BACKGROUND)
                            .inner_margin(egui::Margin::symmetric(12, 4)),
                    )
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .id_salt("terminal_dock_content")
                            .auto_shrink([false, false])
                            .show(ui, |ui| match self.tab {
                                Tab::Console => console(ui, &self.diagnostics, &self.command),
                                Tab::DownloadQueue => {
                                    command = queue(ui, queue_entries);
                                }
                                Tab::Debug => {
                                    if let Some((instance, java)) = instance {
                                        debug(ui, instance, java)
                                    } else {
                                        ui.label("Chunk ready · No instance selected");
                                    }
                                }
                            });
                    });
            });
        command
    }
}

fn console(ui: &mut egui::Ui, console: &crate::launcher_console::LauncherConsole, filter: &str) {
    let filter = filter.to_lowercase();
    ui.spacing_mut().item_spacing.y = 1.0;
    for entry in console
        .entries()
        .filter(|e| e.message.to_lowercase().contains(&filter))
    {
        let time = crate::launcher_console::timestamp(entry.time);
        let (level, color) = match entry.level {
            crate::launcher_console::Level::Info => ("INFO", theme::TEXT),
            crate::launcher_console::Level::Error => ("ERROR", theme::ERROR),
        };
        let mut job = egui::text::LayoutJob::default();
        let format = |color| egui::TextFormat {
            font_id: FontId::monospace(theme::SMALL_SIZE),
            color,
            ..Default::default()
        };
        job.append(&format!("[{time}] "), 0.0, format(theme::TEXT_SECONDARY));
        job.append(&format!("{level:<5} "), 0.0, format(color));
        job.append(&entry.message, 0.0, format(color));
        ui.add(egui::Label::new(job).wrap());
    }
}

fn queue(
    ui: &mut egui::Ui,
    entries: &[(String, crate::installation_manager::InstallationView)],
) -> Option<crate::installation_manager::Command> {
    let mut command = None;
    ui.spacing_mut().item_spacing.y = 2.0;
    if entries.is_empty() {
        ui.label(
            RichText::new("No installations in the download queue")
                .small()
                .color(theme::TEXT_SECONDARY),
        );
    }
    for (name, view) in entries {
        ui.push_id((&view.key.instance_id, &view.key.version_id), |ui| {
            ui.horizontal(|ui| {
                // Reserve the action first so long instance names cannot push
                // cancellation or retry outside the visible dock.
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if let Some(action) =
                        super::installation_progress::primary_button(ui, view, 160.0).1
                    {
                        command = Some(action);
                    }
                    ui.label(
                        RichText::new(view.label())
                            .small()
                            .color(super::installation_progress::color(view)),
                    );
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("{name}  ·  {}", view.key.version_id)).small(),
                        )
                        .truncate(),
                    );
                });
            });
            super::installation_progress::progress(ui, view);
            ui.separator();
        });
    }
    command
}

fn debug(ui: &mut egui::Ui, instance: &Instance, java: &JavaMemorySettings) {
    ui.spacing_mut().item_spacing.y = 1.0;
    for (label, value) in [
        ("Launcher status", "Ready".to_owned()),
        ("Selected instance", instance.name.to_string()),
        (
            "Java runtime",
            java.selected_executable()
                .map_or_else(|| "Not selected".into(), |path| path.display().to_string()),
        ),
        ("Memory allocation", format!("{} MB", java.memory_mb)),
        ("Application version", env!("CARGO_PKG_VERSION").to_owned()),
    ] {
        let mut job = egui::text::LayoutJob::default();
        let format = |color| egui::TextFormat {
            font_id: FontId::monospace(theme::SMALL_SIZE),
            color,
            ..Default::default()
        };
        job.append(&format!("{label:<20} "), 0.0, format(theme::TEXT_SECONDARY));
        job.append(&value, 0.0, format(theme::TEXT));
        ui.add(egui::Label::new(job).wrap());
    }
}
