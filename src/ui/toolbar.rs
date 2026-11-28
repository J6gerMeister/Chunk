use eframe::egui;

use super::theme;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum SortOrder {
    #[default]
    LastPlayed,
    Name,
    MinecraftVersion,
}

impl SortOrder {
    fn label(self) -> &'static str {
        match self {
            Self::LastPlayed => "Last Played",
            Self::Name => "Name",
            Self::MinecraftVersion => "Minecraft Version",
        }
    }
}

#[derive(Default)]
pub struct Toolbar {
    search: String,
    sort: SortOrder,
}

impl Toolbar {
    pub fn show(&mut self, ui: &mut egui::Ui, enable_new: bool) -> bool {
        let mut create_clicked = false;
        egui::Panel::top("workspace_toolbar")
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(theme::BACKGROUND)
                    .inner_margin(egui::Margin::symmetric(theme::PANEL_PADDING, 8)),
            )
            .show(ui, |ui| {
                egui::ScrollArea::horizontal()
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        // A narrow window can scroll the controls instead of clipping them.
                        ui.set_min_width(720.0);
                        ui.horizontal(|ui| {
                            create_clicked = ui
                                .add_enabled(enable_new, egui::Button::new("New Instance"))
                                .clicked();
                            ui.add_enabled(false, egui::Button::new("Import"));
                            ui.add_enabled(false, egui::Button::new("Folders"));

                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    egui::ComboBox::from_id_salt("instance_sort")
                                        .selected_text(self.sort.label())
                                        .width(160.0)
                                        .show_ui(ui, |ui| {
                                            for order in [
                                                SortOrder::LastPlayed,
                                                SortOrder::Name,
                                                SortOrder::MinecraftVersion,
                                            ] {
                                                ui.selectable_value(
                                                    &mut self.sort,
                                                    order,
                                                    order.label(),
                                                );
                                            }
                                        });
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.search)
                                            .hint_text("Search instances")
                                            .desired_width(180.0),
                                    );
                                },
                            );
                        });
                    });
            });
        create_clicked
    }
}
