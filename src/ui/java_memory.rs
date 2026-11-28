use super::theme;
use crate::java_memory::{
    DEFAULT_MEMORY_MB, JavaMemorySettings, MAX_MEMORY_MB, MEMORY_STEP_MB, MIN_MEMORY_MB,
};
use eframe::egui::{self, Align2, FontId, RichText, Stroke, Vec2};

#[derive(Default)]
pub struct PageState {
    browse: bool,
    path: String,
    remove: Option<String>,
    major: Option<u32>,
}

pub fn show(
    ui: &mut egui::Ui,
    settings: &mut JavaMemorySettings,
    instance: &crate::instances::Instance,
    manager: &crate::java_manager::JavaManager,
    removal: &std::collections::BTreeMap<String, Option<String>>,
    state: &mut PageState,
) -> Option<crate::java_manager::Command> {
    ui.label(
        RichText::new("MEMORY ALLOCATION")
            .small()
            .color(theme::TEXT_SECONDARY),
    );
    ui.horizontal(|ui| {
        ui.label(format!("Minimum: {MIN_MEMORY_MB} MB"));
        ui.label(format!("Maximum: {MAX_MEMORY_MB} MB"));
    });
    ui.label(format!("Currently allocated: {} MB", settings.memory_mb));

    let slider_width = ui.available_width().min(480.0);
    let response = ui
        .scope(|ui| {
            ui.spacing_mut().slider_width = slider_width;
            let visuals = ui.visuals_mut();
            visuals.selection.bg_fill = theme::ACCENT;
            visuals.widgets.inactive.bg_fill = theme::BORDER;
            visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, theme::ACCENT);
            for widget in [&mut visuals.widgets.hovered, &mut visuals.widgets.active] {
                widget.bg_fill = theme::ACCENT;
                widget.fg_stroke = Stroke::new(1.0, theme::ACCENT);
            }
            ui.add_sized(
                [slider_width, 24.0],
                egui::Slider::new(&mut settings.memory_mb, MIN_MEMORY_MB..=MAX_MEMORY_MB)
                    .step_by(MEMORY_STEP_MB as f64)
                    .handle_shape(egui::style::HandleShape::Circle)
                    .show_value(false)
                    .trailing_fill(true),
            )
        })
        .inner;
    let (markers, _) = ui.allocate_exact_size(Vec2::new(slider_width, 20.0), egui::Sense::hover());
    let radius = response.rect.height() / 2.5;
    let start = response.rect.left() + radius;
    let end = response.rect.right() - radius;
    for value in [2048_u32, 4096, 8064] {
        let fraction = (value - MIN_MEMORY_MB) as f32 / (MAX_MEMORY_MB - MIN_MEMORY_MB) as f32;
        let x = egui::lerp(start..=end, fraction);
        ui.painter().line_segment(
            [
                egui::pos2(x, markers.top()),
                egui::pos2(x, markers.top() + 3.0),
            ],
            Stroke::new(1.0, theme::BORDER),
        );
        ui.painter().text(
            egui::pos2(x, markers.top() + 4.0),
            Align2::CENTER_TOP,
            format!("{value} MB"),
            FontId::monospace(theme::SMALL_SIZE),
            theme::TEXT_SECONDARY,
        );
    }
    ui.horizontal(|ui| {
        ui.add(
            egui::DragValue::new(&mut settings.memory_mb)
                .range(MIN_MEMORY_MB..=MAX_MEMORY_MB)
                .speed(MEMORY_STEP_MB as f64)
                .suffix(" MB"),
        );
        if ui.button("Reset").clicked() {
            settings.memory_mb = DEFAULT_MEMORY_MB;
        }
    });
    settings.memory_mb = settings.memory_mb.clamp(MIN_MEMORY_MB, MAX_MEMORY_MB);
    ui.separator();

    ui.label(
        RichText::new("JAVA INSTALLATION")
            .small()
            .color(theme::TEXT_SECONDARY),
    );
    use crate::java_manager::{Command, Compatibility};
    let mut command = None;
    let selected = settings.selected_executable();
    let current = selected.as_ref().and_then(|path| manager.runtime_for(path));
    let selected_label = current
        .map(crate::java_manager::runtime_label)
        .unwrap_or_else(|| {
            selected.as_ref().map_or_else(
                || "No runtime selected".into(),
                |p| format!("Unavailable: {}", p.display()),
            )
        });
    egui::ComboBox::from_id_salt(("java_runtime", &instance.id))
        .width(220.0)
        .selected_text(selected_label)
        .show_ui(ui, |ui| {
            for runtime in &manager.runtimes {
                let managed = manager.managed_for(runtime).is_some();
                let compatibility = match manager.compatibility(runtime, &instance.minecraft) {
                    Compatibility::Compatible => "Compatible",
                    Compatibility::Checking => "Checking",
                    Compatibility::Warning(_) => "Not compatible",
                };
                let label = format!(
                    "{} · {} · {compatibility}",
                    crate::java_manager::runtime_label(runtime),
                    if managed { "Managed" } else { "External" }
                );
                let chosen = current.is_some_and(|r| r.executable == runtime.executable);
                let response = ui
                    .add_enabled_ui(manager.can_select(runtime), |ui| {
                        ui.selectable_label(chosen, label)
                    })
                    .inner
                    .on_hover_text(runtime.executable.display().to_string());
                if response.clicked() {
                    command = Some(Command::Select {
                        instance_id: instance.id.clone(),
                        path: runtime.executable.clone(),
                    });
                }
            }
            if manager.runtimes.is_empty() {
                ui.label("No runtimes detected");
            }
        });
    if let Some(runtime) = current {
        field(
            ui,
            "Version",
            runtime
                .version
                .as_ref()
                .map_or("Unknown", |v| v.raw.as_str()),
        );
        field(ui, "Vendor", runtime.vendor.as_deref().unwrap_or("Unknown"));
        field(
            ui,
            "Architecture",
            &crate::java_manager::architecture_label(runtime),
        );
        field(
            ui,
            "Installation",
            if manager.managed_for(runtime).is_some() {
                "Chunk-managed"
            } else {
                "External"
            },
        );
        field(
            ui,
            "Executable path",
            &selected.as_ref().unwrap().display().to_string(),
        );
        match manager.compatibility(runtime, &instance.minecraft) {
            Compatibility::Compatible => {
                ui.colored_label(
                    theme::SUCCESS,
                    "Compatible with the selected Minecraft version",
                );
            }
            Compatibility::Checking => {
                ui.label("Checking Minecraft Java requirements…");
            }
            Compatibility::Warning(warning) => {
                ui.colored_label(theme::ACCENT, warning);
            }
        }
    } else if let Some(path) = &selected {
        field(ui, "Executable path", &path.display().to_string());
        ui.colored_label(theme::ACCENT,if manager.discovery_active(){"Checking the saved runtime. The selection is preserved."}else{"The saved runtime is missing or unavailable. Select another runtime or refresh detection."});
    }
    if selected.is_none() && settings.runtime_index.is_some() {
        ui.colored_label(theme::ACCENT,"The saved legacy runtime could not be resolved. Its setting is preserved until you select a Java executable.");
    }
    if let Some(required) = manager.required_major(&instance.minecraft) {
        field(ui, "Minecraft requirement", &format!("Java {required}"));
    }
    if matches!(
        manager.requirement_status(&instance.minecraft),
        Compatibility::Warning(_)
    ) {
        if current.is_none() {
            if let Compatibility::Warning(message) = manager.requirement_status(&instance.minecraft)
            {
                ui.colored_label(theme::ACCENT, message);
            }
        }
        if ui.button("Retry requirement check").clicked() {
            command = Some(Command::RetryRequirements(instance.minecraft.to_string()));
        }
    }
    ui.horizontal(|ui| {
        if ui
            .button("Browse")
            .on_hover_text("Enter the path to an external Java executable")
            .clicked()
        {
            state.browse = true;
            state.path = selected
                .as_ref()
                .map_or(String::new(), |p| p.display().to_string());
        }
        if ui
            .add_enabled(
                !manager.discovery_active(),
                egui::Button::new(if manager.discovery_active() {
                    "Detecting…"
                } else {
                    "Detect / Refresh"
                }),
            )
            .clicked()
        {
            command = Some(Command::Refresh);
        }
    });
    if let Some(error) = &manager.discovery_error {
        ui.colored_label(theme::ERROR, error);
    }
    for warning in &manager.discovery_warnings {
        ui.label(RichText::new(warning).small().color(theme::TEXT_SECONDARY));
    }
    ui.separator();
    ui.label(
        RichText::new("INSTALL ECLIPSE TEMURIN")
            .small()
            .color(theme::TEXT_SECONDARY),
    );
    let mut major = state.major.unwrap_or_else(|| {
        manager
            .required_major(&instance.minecraft)
            .filter(|m| crate::minecraft::java_install::SUPPORTED_MAJORS.contains(m))
            .unwrap_or(21)
    });
    ui.horizontal(|ui| {
        egui::ComboBox::from_id_salt("temurin_major")
            .width(100.0)
            .selected_text(format!("Java {major}"))
            .show_ui(ui, |ui| {
                for &version in crate::minecraft::java_install::SUPPORTED_MAJORS {
                    if ui
                        .selectable_value(&mut major, version, format!("Java {version}"))
                        .changed()
                    {
                        state.major = Some(major);
                    }
                }
            });
        if ui
            .add_enabled(
                !manager.install_active() && manager.removing_id.is_none(),
                egui::Button::new("Download & install"),
            )
            .clicked()
        {
            command = Some(Command::Install(major));
        }
        if manager.install_active()
            && ui
                .add_enabled(
                    !manager.cancelling,
                    egui::Button::new(if manager.cancelling {
                        "Cancelling…"
                    } else {
                        "Cancel"
                    }),
                )
                .clicked()
        {
            command = Some(Command::CancelInstall);
        }
    });
    if let Some(required) = manager.required_major(&instance.minecraft) {
        if !crate::minecraft::java_install::SUPPORTED_MAJORS.contains(&required) {
            ui.colored_label(theme::ACCENT,format!("Minecraft requires Java {required}; managed installation currently supports Java 8, 17 and 21."));
        } else if major != required {
            ui.colored_label(
                theme::ACCENT,
                format!("The selected Minecraft version requires Java {required}."),
            );
        }
    }
    if let Some(progress) = &manager.install_progress {
        field(
            ui,
            "Installation stage",
            &format!(
                "Java {} · {:?}",
                manager.install_major.unwrap_or(major),
                progress.phase
            ),
        );
        if let Some(total) = progress.download.total_bytes {
            field(
                ui,
                "Archive bytes",
                &format!("{} / {total}", progress.download.downloaded_bytes),
            );
            if total > 0 {
                ui.add(
                    egui::ProgressBar::new(
                        (progress.download.downloaded_bytes as f64 / total as f64).clamp(0.0, 1.0)
                            as f32,
                    )
                    .text("Archive transfer / verification")
                    .desired_width(440.0),
                );
            }
        }
        if progress.extracted_files > 0 {
            field(
                ui,
                "Extracted files",
                &format!(
                    "{} ({} bytes)",
                    progress.extracted_files, progress.extracted_bytes
                ),
            );
        }
        if let Some(error) = &progress.error {
            if manager.operation_error.as_deref() != Some(error) {
                ui.colored_label(theme::ERROR, error);
            }
        }
        if matches!(
            progress.phase,
            crate::minecraft::java_install::Phase::Failed
                | crate::minecraft::java_install::Phase::Cancelled
        ) && !manager.install_active()
        {
            if ui
                .button(format!(
                    "Retry Java {} installation",
                    manager.install_major.unwrap_or(major)
                ))
                .clicked()
            {
                command = Some(Command::RetryInstall);
            }
        }
    }
    if let Some(error) = &manager.operation_error {
        ui.colored_label(theme::ERROR, error);
    }
    if let Some(notice) = &manager.notice {
        ui.label(RichText::new(notice).color(theme::TEXT_SECONDARY));
    }
    if manager.probe_active() {
        ui.label("Validating Java executable…");
    }
    if !manager.managed.is_empty() {
        ui.separator();
        ui.label(
            RichText::new("MANAGED RUNTIMES")
                .small()
                .color(theme::TEXT_SECONDARY),
        );
        for runtime in &manager.managed {
            ui.push_id(&runtime.id, |ui| {
                ui.label(format!(
                    "Temurin {} · {}",
                    runtime.release.java_version,
                    crate::java_manager::architecture_label(&runtime.runtime)
                ));
                ui.add(
                    egui::Label::new(
                        RichText::new(runtime.root.display().to_string())
                            .small()
                            .color(theme::TEXT_SECONDARY),
                    )
                    .wrap(),
                );
                let reason = removal.get(&runtime.id).and_then(|r| r.as_deref());
                let response = ui.add_enabled(
                    reason.is_none(),
                    egui::Button::new(if manager.removing_id.as_ref() == Some(&runtime.id) {
                        "Removing…"
                    } else {
                        "Remove"
                    }),
                );
                if response.clicked() {
                    state.remove = Some(runtime.id.clone());
                }
                if let Some(reason) = reason {
                    response.on_disabled_hover_text(reason);
                    ui.label(RichText::new(reason).small().color(theme::TEXT_SECONDARY));
                }
            });
        }
    }
    if state.browse {
        let mut close = false;
        let modal =
            egui::Modal::new(egui::Id::unique("java_executable_path")).show(ui.ctx(), |ui| {
                ui.label("Java executable path");
                ui.add(egui::TextEdit::singleline(&mut state.path).desired_width(480.0));
                ui.label(
                    RichText::new(
                        "Validate the executable, then select it from the runtime dropdown.",
                    )
                    .small()
                    .color(theme::TEXT_SECONDARY),
                );
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        close = true;
                    }
                    if ui
                        .add_enabled(
                            !manager.probe_active() && !state.path.trim().is_empty(),
                            egui::Button::new("Validate and add"),
                        )
                        .clicked()
                    {
                        command = Some(Command::ProbePath(std::path::PathBuf::from(
                            state.path.trim(),
                        )));
                        close = true;
                    }
                });
            });
        if close || modal.should_close() {
            state.browse = false;
        }
    }
    if let Some(id) = state.remove.clone() {
        let mut close = false;
        let modal =
            egui::Modal::new(egui::Id::unique("remove_managed_java")).show(ui.ctx(), |ui| {
                ui.set_max_width(520.0);
                ui.label("Remove managed Java runtime?");
                if let Some(runtime) = manager.managed.iter().find(|r| r.id == id) {
                    ui.label(format!("Eclipse Temurin {}", runtime.release.java_version));
                    ui.add(egui::Label::new(runtime.root.display().to_string()).wrap());
                }
                let reason = removal.get(&id).and_then(|r| r.as_deref());
                if let Some(reason) = reason {
                    ui.colored_label(theme::ACCENT, reason);
                }
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        close = true;
                    }
                    if ui
                        .add_enabled(
                            removal.contains_key(&id) && reason.is_none(),
                            egui::Button::new(RichText::new("Remove").color(theme::ERROR)),
                        )
                        .clicked()
                    {
                        command = Some(Command::Remove(id.clone()));
                        close = true;
                    }
                });
            });
        if close || modal.should_close() {
            state.remove = None;
        }
    }
    command
}

fn field(ui: &mut egui::Ui, label: &str, value: &str) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("{label}:"))
                .small()
                .color(theme::TEXT_SECONDARY),
        );
        ui.add(egui::Label::new(value).wrap()).on_hover_text(value);
    });
}
