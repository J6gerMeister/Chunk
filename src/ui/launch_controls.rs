//! Shared presentation for existing instance action buttons; no service calls.
use super::theme;
use crate::{
    installation_manager::InstallationView,
    launch_manager::{self, LaunchView},
    minecraft::process::ProcessState,
};
use eframe::egui::{self, RichText};
pub enum Command {
    Accounts,
    Installation(crate::installation_manager::Command),
    Launch(launch_manager::Command),
}
pub fn color(view: &LaunchView) -> egui::Color32 {
    match view.state {
        Some(ProcessState::Failed | ProcessState::Crashed) => theme::ERROR,
        Some(ProcessState::Running) => theme::SUCCESS,
        _ => theme::TEXT_SECONDARY,
    }
}
pub fn primary_button(
    ui: &mut egui::Ui,
    installation: &InstallationView,
    launch: &LaunchView,
    width: f32,
) -> Option<Command> {
    if !launch.active() && installation.action().is_some() {
        return super::installation_progress::primary_button(ui, installation, width)
            .1
            .map(Command::Installation);
    }
    let hint = launch
        .blocked
        .as_deref()
        .unwrap_or("Launch the installed instance, or gracefully stop its running process.");
    let response = ui
        .add_enabled_ui(launch.action().is_some(), |ui| {
            ui.add_sized(
                [width, theme::CONTROL_HEIGHT],
                egui::Button::new(RichText::new(launch.button_label()).color(theme::ACCENT))
                    .stroke(egui::Stroke::new(theme::BORDER_WIDTH, theme::ACCENT)),
            )
        })
        .inner
        .on_hover_text(hint)
        .on_disabled_hover_text(hint);
    response
        .clicked()
        .then(|| launch.command())
        .flatten()
        .map(Command::Launch)
}
pub fn messages(ui: &mut egui::Ui, launch: &LaunchView) -> bool {
    if let Some(account) = &launch.account {
        ui.label(
            RichText::new(format!(
                "{} account: {}",
                if launch.active() {
                    "Using"
                } else {
                    "Last launch"
                },
                account.username
            ))
            .small()
            .color(theme::TEXT_SECONDARY),
        );
    }
    if let Some(stage) = launch.authenticating {
        ui.label(
            RichText::new(format!("Authenticating · {stage}"))
                .small()
                .color(theme::TEXT_SECONDARY),
        );
    }
    if let Some(error) = &launch.error {
        ui.label(RichText::new(error).small().color(theme::ERROR));
    }
    for warning in &launch.warnings {
        ui.label(RichText::new(warning).small().color(theme::TEXT_SECONDARY));
    }
    launch.authentication_error && ui.link("Open Accounts").clicked()
}
