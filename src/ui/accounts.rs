//! Account presentation only; all credential and network operations use workers.
use super::theme;
use crate::accounts::{AccountManager, Command, Stage};
use eframe::egui::{self, RichText};
const MICROSOFT_AMBER: egui::Color32 = egui::Color32::from_rgb(0xE9, 0x9A, 0x32);
pub fn sign_in_button(ui: &mut egui::Ui, width: f32) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 44.0), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Button,
            ui.is_enabled(),
            "Sign in with Microsoft",
        )
    });
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        theme::CORNER_RADIUS,
        if ui.is_enabled() {
            MICROSOFT_AMBER
        } else {
            MICROSOFT_AMBER.gamma_multiply(0.5)
        },
    );
    let origin = egui::pos2(rect.left() + 12.0, rect.center().y - 8.0);
    for y in 0..2 {
        for x in 0..2 {
            painter.rect_filled(
                egui::Rect::from_min_size(
                    origin + egui::vec2(x as f32 * 9.0, y as f32 * 9.0),
                    egui::vec2(7.0, 7.0),
                ),
                0,
                theme::BACKGROUND,
            );
        }
    }
    let label = if width < 230.0 {
        "Sign in with\nMicrosoft"
    } else {
        "Sign in with Microsoft"
    };
    painter.text(
        egui::pos2(rect.left() + 38.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::monospace(if width < 230.0 {
            theme::SMALL_SIZE
        } else {
            theme::BODY_SIZE
        }),
        theme::BACKGROUND,
    );
    response
}
fn avatar(ui: &mut egui::Ui, manager: &AccountManager, id: &str, size: f32) {
    if let Some(texture) = manager.textures.get(id) {
        ui.add(egui::Image::new((texture.id(), egui::vec2(size, size))));
    } else {
        let (rect, response) = ui.allocate_exact_size(egui::vec2(size, size), egui::Sense::hover());
        ui.painter().rect_stroke(
            rect,
            0,
            egui::Stroke::new(1.0, theme::BORDER),
            egui::StrokeKind::Inside,
        );
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "?",
            egui::FontId::monospace(theme::BODY_SIZE),
            theme::TEXT_SECONDARY,
        );
        response.on_hover_text("Official skin unavailable; no substitute skin is shown.");
    }
}
pub fn sidebar(ui: &mut egui::Ui, manager: &AccountManager) -> Option<Command> {
    if let Some(account) = manager.selected() {
        ui.horizontal(|ui| {
            avatar(ui, manager, &account.id, 24.0);
            ui.add(egui::Label::new(RichText::new(&account.username).small()).truncate());
        });
        ui.label(
            RichText::new(manager.status(account))
                .small()
                .color(theme::TEXT_SECONDARY),
        );
        None
    } else {
        ui.add_enabled_ui(!manager.busy(), |ui| {
            sign_in_button(ui, ui.available_width())
        })
        .inner
        .clicked()
        .then_some(Command::SignIn)
    }
}
pub fn show(ui: &mut egui::Ui, manager: &mut AccountManager) -> Option<Command> {
    let mut command = None;
    let mut confirm_sign_out = None;
    egui::ScrollArea::vertical().show(ui, |ui| {
        egui::Frame::new()
            .inner_margin(theme::PANEL_PADDING)
            .show(ui, |ui| {
                ui.label(RichText::new("Accounts").strong());
                ui.label(
                    RichText::new("Account selection is independent of the selected instance.")
                        .small()
                        .color(theme::TEXT_SECONDARY),
                );
                ui.add_space(theme::SPACE);
                if ui
                    .add_enabled_ui(!manager.busy(), |ui| sign_in_button(ui, 280.0))
                    .inner
                    .clicked()
                {
                    command = Some(Command::SignIn);
                }
                if let Err(reason) = &manager.client_configuration {
                    ui.label(RichText::new(reason).small().color(theme::TEXT_SECONDARY));
                }
                if manager.busy() {
                    let progress = manager.progress();
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(if manager.cancelling() {
                            "Cancelling…"
                        } else {
                            progress.stage.label()
                        });
                        if ui
                            .add_enabled(
                                !manager.cancelling() && progress.stage != Stage::Saving,
                                egui::Button::new("Cancel"),
                            )
                            .clicked()
                        {
                            command = Some(Command::Cancel);
                        }
                    });
                    if let Some(device) = progress
                        .device
                        .filter(|_| progress.stage == Stage::WaitingForBrowser)
                    {
                        ui.label("Complete sign-in in your browser. Enter this code:");
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(&device.user_code)
                                    .strong()
                                    .color(theme::ACCENT),
                            );
                            if ui.button("Copy code").clicked() {
                                ui.ctx().copy_text(device.user_code.clone());
                            }
                        });
                        if ui.link(&device.verification_uri).clicked() {
                            ui.ctx()
                                .open_url(egui::OpenUrl::new_tab(device.verification_uri));
                        }
                        ui.label(
                            RichText::new(format!(
                                "Code expires in {} seconds",
                                device.expires_at.saturating_sub(crate::accounts::now())
                            ))
                            .small()
                            .color(theme::TEXT_SECONDARY),
                        );
                    }
                }
                if let Some(message) = &manager.notice {
                    ui.label(RichText::new(message).small().color(theme::ACCENT));
                }
                if let Some(error) = &manager.error {
                    ui.colored_label(theme::ERROR, error);
                }
                for warning in &manager.warnings {
                    ui.label(RichText::new(warning).small().color(theme::TEXT_SECONDARY));
                }
                ui.separator();
                if manager.book.accounts.is_empty() && !manager.busy() {
                    ui.label(
                        RichText::new("No authenticated accounts have been saved.")
                            .color(theme::TEXT_SECONDARY),
                    );
                }
                for account in &manager.book.accounts {
                    ui.push_id(&account.id, |ui| {
                        ui.horizontal(|ui| {
                            avatar(ui, manager, &account.id, 32.0);
                            ui.vertical(|ui| {
                                ui.label(RichText::new(&account.username).strong());
                                ui.label(
                                    RichText::new(manager.status(account))
                                        .small()
                                        .color(theme::TEXT_SECONDARY),
                                );
                            });
                            if manager.book.selected_account_id.as_deref()
                                == Some(account.id.as_str())
                            {
                                ui.label(RichText::new("Selected").small().color(theme::ACCENT));
                            } else if ui
                                .add_enabled(!manager.busy(), egui::Button::new("Use account"))
                                .clicked()
                            {
                                command = Some(Command::Select(account.id.clone()));
                            }
                            if ui
                                .add_enabled(!manager.busy(), egui::Button::new("Refresh sign-in"))
                                .clicked()
                            {
                                command = Some(Command::Refresh(account.id.clone()));
                            }
                            if ui
                                .add_enabled(
                                    !manager.busy(),
                                    egui::Button::new(
                                        RichText::new("Sign out").color(theme::ERROR),
                                    ),
                                )
                                .clicked()
                            {
                                confirm_sign_out = Some(account.id.clone());
                            }
                        });
                        ui.separator();
                    });
                }
                if ui
                    .add_enabled(!manager.busy(), egui::Button::new("Reload saved accounts"))
                    .clicked()
                {
                    command = Some(Command::Reload);
                }
            });
    });
    if let Some(id) = confirm_sign_out {
        manager.confirm_sign_out = Some(id);
    }
    if let Some(id) = manager.confirm_sign_out.clone() {
        let name = manager
            .book
            .accounts
            .iter()
            .find(|a| a.id == id)
            .map(|a| a.username.as_str())
            .unwrap_or("this account");
        let mut close = false;
        egui::Modal::new(egui::Id::unique("confirm_account_sign_out")).show(ui.ctx(),|ui| {
            ui.label(RichText::new(format!("Sign out of {name}?")).strong());
            ui.label("This removes the saved account and its OS-stored refresh credential. It does not stop running games or sign out your Microsoft browser session.");
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked(){close=true;}
                if ui.add_enabled(!manager.busy(),egui::Button::new(RichText::new("Sign out").color(theme::ERROR))).clicked(){command=Some(Command::SignOut(id.clone()));close=true;}
            });
        });
        if close {
            manager.confirm_sign_out = None;
        }
    }
    command
}
