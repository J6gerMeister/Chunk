use eframe::egui;

use super::theme;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    Mods,
    Modpacks,
    ResourcePacks,
}

impl Filter {
    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Mods => "Mods",
            Self::Modpacks => "Modpacks",
            Self::ResourcePacks => "Resource Packs",
        }
    }
}

#[derive(Default)]
pub struct ContentToolbar {
    search: String,
    filter: Filter,
}

impl ContentToolbar {
    fn matches_type(&self, entry: &crate::content::InstalledContent) -> bool {
        use crate::content::ContentType;
        match self.filter {
            Filter::All => true,
            Filter::Mods => entry.kind == ContentType::Mod,
            Filter::Modpacks => entry.kind == ContentType::Modpack,
            Filter::ResourcePacks => entry.kind == ContentType::ResourcePack,
        }
    }
    pub fn empty_message(&self, entries: &[crate::content::InstalledContent]) -> &'static str {
        if entries.iter().any(|entry| self.matches_type(entry)) {
            return "No content matches your search.";
        }
        match self.filter {
            Filter::All => "No content listed for this instance.",
            Filter::Mods => "No mods listed for this instance.",
            Filter::Modpacks => "No modpacks listed for this instance.",
            Filter::ResourcePacks => "No resource packs listed for this instance.",
        }
    }
    pub fn matches(&self, entry: &crate::content::InstalledContent) -> bool {
        let query = self.search.trim().to_lowercase();
        self.matches_type(entry)
            && (entry.name.to_lowercase().contains(&query)
                || entry.creator.to_lowercase().contains(&query))
    }

    pub fn show(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::horizontal()
            .id_salt("content_toolbar_scroll")
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.set_min_width(650.0);
                ui.horizontal(|ui| {
                    egui::Frame::new()
                        .fill(theme::BACKGROUND)
                        .stroke(egui::Stroke::new(theme::BORDER_WIDTH, theme::BORDER))
                        .inner_margin(egui::Margin::symmetric(8, 0))
                        .show(ui, |ui| {
                            ui.with_layout(
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    let (rect, _) = ui.allocate_exact_size(
                                        egui::vec2(15.0, theme::CONTROL_HEIGHT - 2.0),
                                        egui::Sense::hover(),
                                    );
                                    let center = rect.center() + egui::vec2(-1.0, -1.0);
                                    let stroke = egui::Stroke::new(1.0, theme::TEXT_SECONDARY);
                                    ui.painter().circle_stroke(center, 4.0, stroke);
                                    ui.painter().line_segment(
                                        [
                                            center + egui::vec2(3.0, 3.0),
                                            center + egui::vec2(6.0, 6.0),
                                        ],
                                        stroke,
                                    );
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.search)
                                            .hint_text("Search installed content...")
                                            .desired_width(235.0)
                                            .min_size(egui::vec2(
                                                235.0,
                                                theme::CONTROL_HEIGHT - 2.0,
                                            ))
                                            .align(egui::Align2::LEFT_CENTER)
                                            .frame(egui::Frame::NONE),
                                    );
                                },
                            );
                        });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        text_action(ui, "Browse Content", true, false);
                        let _ = ui.button("↑  Upload Files");
                    });
                });
                ui.horizontal(|ui| {
                    for filter in [
                        Filter::All,
                        Filter::Mods,
                        Filter::Modpacks,
                        Filter::ResourcePacks,
                    ] {
                        let selected = self.filter == filter;
                        let font = egui::FontId::monospace(theme::BODY_SIZE);
                        let width = ui.fonts_mut(|fonts| {
                            fonts
                                .layout_no_wrap(
                                    filter.label().to_owned(),
                                    font.clone(),
                                    theme::TEXT,
                                )
                                .size()
                                .x
                        }) + 16.0;
                        let (rect, response) = ui.allocate_exact_size(
                            egui::vec2(width, theme::CONTROL_HEIGHT),
                            egui::Sense::click(),
                        );
                        response.widget_info(|| {
                            egui::WidgetInfo::selected(
                                egui::Role::Button,
                                ui.is_enabled(),
                                selected,
                                filter.label(),
                            )
                        });
                        if response.clicked() {
                            self.filter = filter;
                        }
                        let color = if selected || response.hovered() || response.has_focus() {
                            theme::TEXT
                        } else {
                            theme::TEXT_SECONDARY
                        };
                        if selected {
                            ui.painter().rect_stroke(
                                rect.shrink(0.5),
                                0,
                                egui::Stroke::new(theme::BORDER_WIDTH, theme::ACCENT),
                                egui::StrokeKind::Inside,
                            );
                        }
                        ui.painter().text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            filter.label(),
                            font,
                            color,
                        );
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        text_action(ui, "Refresh", false, true);
                    });
                });
            });
    }
}

fn text_action(ui: &mut egui::Ui, text: &str, accent: bool, refresh: bool) {
    let font = egui::FontId::monospace(theme::BODY_SIZE);
    let width = ui.fonts_mut(|fonts| {
        fonts
            .layout_no_wrap(text.to_owned(), font.clone(), theme::TEXT)
            .size()
            .x
    }) + if refresh { 24.0 } else { 8.0 };
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(width, theme::CONTROL_HEIGHT),
        egui::Sense::click(),
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), text));
    let color = if accent {
        theme::ACCENT
    } else if response.hovered() || response.has_focus() {
        theme::TEXT
    } else {
        theme::TEXT_SECONDARY
    };
    if refresh {
        let c = egui::pos2(rect.left() + 8.0, rect.center().y);
        let stroke = egui::Stroke::new(1.0, color);
        ui.painter().circle_stroke(c, 5.0, stroke);
        ui.painter().line_segment(
            [c + egui::vec2(3.0, -5.0), c + egui::vec2(6.0, -5.0)],
            stroke,
        );
        ui.painter().line_segment(
            [c + egui::vec2(6.0, -5.0), c + egui::vec2(6.0, -2.0)],
            stroke,
        );
    }
    ui.painter().text(
        egui::pos2(
            rect.left() + if refresh { 20.0 } else { 4.0 },
            rect.center().y,
        ),
        egui::Align2::LEFT_CENTER,
        text,
        font,
        color,
    );
}

#[cfg(test)]
mod tests {
    use super::{ContentToolbar, Filter};
    use crate::content::mock_content;

    #[test]
    fn search_and_type_filters_work_together() {
        let entries = mock_content();
        let mut toolbar = ContentToolbar {
            search: "COPPER".into(),
            filter: Filter::All,
        };
        let names = |toolbar: &ContentToolbar| {
            entries
                .iter()
                .filter(|entry| toolbar.matches(entry))
                .map(|entry| entry.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&toolbar), ["Cave Compass", "Copper Horizon"]);
        toolbar.filter = Filter::Modpacks;
        assert_eq!(names(&toolbar), ["Copper Horizon"]);
        toolbar.filter = Filter::Mods;
        assert_eq!(names(&toolbar), ["Cave Compass"]);
        assert_eq!(toolbar.search, "COPPER");
        assert_eq!(
            toolbar.empty_message(&[]),
            "No mods listed for this instance."
        );
        toolbar.filter = Filter::ResourcePacks;
        assert_eq!(
            toolbar.empty_message(&[]),
            "No resource packs listed for this instance."
        );
        toolbar.search = "nothing matches this".into();
        assert!(names(&toolbar).is_empty());
        assert_eq!(
            toolbar.empty_message(&entries),
            "No content matches your search."
        );
    }
}
