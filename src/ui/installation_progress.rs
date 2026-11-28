//! Presentation shared by details and the existing Download Queue dock.
use super::theme;
use crate::installation_manager::{Command, InstallationView};
use crate::minecraft::installer::InstallationState;
use eframe::egui::{self, RichText};

pub fn color(view: &InstallationView) -> egui::Color32 {
    if view.blocked.is_some() && !view.active {
        theme::TEXT_SECONDARY
    } else {
        match view.progress.state {
            InstallationState::Failed => theme::ERROR,
            InstallationState::Completed => theme::SUCCESS,
            _ => theme::TEXT_SECONDARY,
        }
    }
}
pub fn primary_button(
    ui: &mut egui::Ui,
    view: &InstallationView,
    width: f32,
) -> (egui::Response, Option<Command>) {
    let response = ui
        .add_enabled_ui(view.action().is_some() || view.launch_enabled(), |ui| {
            ui.add_sized(
                [width, theme::CONTROL_HEIGHT],
                egui::Button::new(RichText::new(view.button_label()).color(theme::ACCENT))
                    .stroke(egui::Stroke::new(theme::BORDER_WIDTH, theme::ACCENT)),
            )
        })
        .inner;
    let command = if response.clicked() {
        view.command()
    } else {
        None
    };
    let hint = view.blocked.as_deref().unwrap_or(match view.action() {
        Some(crate::installation_manager::Action::Cancel) => {
            "Cancel installation. Verified files will be preserved."
        }
        _ if view.progress.state == InstallationState::Completed => {
            "Installed. Launch from the instance details, editor or instance menu."
        }
        _ if view.checking => "Checking saved installation status.",
        _ => "Install Vanilla Minecraft. Existing verified files will be reused.",
    });
    let response = response.on_hover_text(hint).on_disabled_hover_text(hint);
    (response, command)
}
pub fn progress(ui: &mut egui::Ui, view: &InstallationView) {
    let p = &view.progress;
    if let Some(item) = &p.current_item {
        ui.add(
            egui::Label::new(RichText::new(item).small().color(theme::TEXT_SECONDARY)).truncate(),
        )
        .on_hover_text(item);
    }
    if view.active {
        let files = p
            .files_total
            .map(|total| format!("{} / {total} files", p.files_complete));
        let bytes = match p.total_bytes {
            Some(total) => format!(
                "{} / {} downloaded",
                format_bytes(p.downloaded_bytes),
                format_bytes(total)
            ),
            None => format!("{} downloaded", format_bytes(p.downloaded_bytes)),
        };
        ui.label(
            RichText::new(match files {
                Some(files) => format!("{files}  ·  {bytes}"),
                None => bytes,
            })
            .small()
            .color(theme::TEXT_SECONDARY),
        );
    }
    if let Some(fraction) = view.stage_fraction() {
        let (rect, _) = ui.allocate_exact_size(
            egui::vec2(ui.available_width().min(440.0), 12.0),
            egui::Sense::hover(),
        );
        let bar = egui::Rect::from_min_size(
            rect.left_top() + egui::vec2(0.0, 3.0),
            egui::vec2((rect.width() - 96.0).max(8.0), 6.0),
        );
        ui.painter().rect_filled(bar, 0, theme::BORDER);
        ui.painter().rect_filled(
            egui::Rect::from_min_size(bar.min, egui::vec2(bar.width() * fraction, bar.height())),
            0,
            if view.overall_fraction().is_some() {
                theme::SUCCESS
            } else {
                theme::ACCENT
            },
        );
        ui.painter().text(
            egui::pos2(bar.right() + 8.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            if view.overall_fraction().is_some() {
                "Installed".into()
            } else {
                format!("Stage {:.0}%", fraction * 100.0)
            },
            egui::FontId::monospace(theme::SMALL_SIZE),
            theme::TEXT_SECONDARY,
        );
    }
    if let Some(error) = &p.error {
        ui.label(RichText::new(error.to_string()).small().color(theme::ERROR));
    }
    for warning in &p.warnings {
        ui.label(RichText::new(warning).small().color(theme::TEXT_SECONDARY));
    }
    if let Some(reason) = &view.blocked {
        ui.label(RichText::new(reason).small().color(theme::TEXT_SECONDARY));
    }
}
fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.1} GiB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else if bytes >= 1024 * 1024 {
        format!("{:.1} MiB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}
