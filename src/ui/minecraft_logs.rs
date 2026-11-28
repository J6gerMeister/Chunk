//! Native egui viewport presentation. No launching, stopping or output collection.
use super::theme;
use crate::{
    launcher_console::timestamp,
    minecraft::process::OutputStream,
    minecraft_logs::{MinecraftLogs, WindowState},
};
use eframe::egui::{self, RichText};
use std::time::Duration;
pub fn viewport_id() -> egui::ViewportId {
    egui::ViewportId::from_hash_of("chunk.minecraft.logs")
}
impl MinecraftLogs {
    /// Only register a native viewport. Do not silently embed game output in the
    /// main launcher if an unsupported backend cannot create native windows.
    pub fn show(&self, ctx: &egui::Context) -> Result<(), String> {
        let mut state = self.state();
        if !state.open {
            return Ok(());
        }
        if ctx.embed_viewports() {
            state.close();
            return Err(
                "The current graphics backend does not support a separate Minecraft Logs window."
                    .into(),
            );
        }
        let focus = std::mem::take(&mut state.focus_requested);
        drop(state);
        let window = self.clone();
        ctx.show_viewport_deferred(
            viewport_id(),
            egui::ViewportBuilder::default()
                .with_title("Minecraft Logs — Chunk")
                .with_inner_size([1000.0, 650.0])
                .with_min_inner_size([600.0, 320.0]),
            move |ui, _| {
                let mut state = window.state();
                if ui.ctx().input(|i| i.viewport().close_requested()) {
                    state.close();
                    ui.ctx().request_repaint_of(egui::ViewportId::ROOT);
                    return;
                }
                let was_active = state.has_active();
                contents(ui, &mut state);
                if was_active || state.has_active() {
                    ui.ctx().request_repaint_after(Duration::from_millis(100));
                }
            },
        );
        if focus {
            ctx.send_viewport_cmd_to(viewport_id(), egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd_to(viewport_id(), egui::ViewportCommand::Focus);
        }
        Ok(())
    }
}
pub fn contents(ui: &mut egui::Ui, state: &mut WindowState) {
    egui::Panel::top("minecraft_logs_header").frame(egui::Frame::new().fill(theme::BACKGROUND).inner_margin(12)).show(ui,|ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new("MINECRAFT LOGS").small().color(theme::ACCENT));
            if !state.runs.is_empty() {
            let name=state.selected.as_ref().and_then(|id|state.runs.get(id)).map(|r|r.source.name.as_str()).unwrap_or("No process");
            egui::ComboBox::from_id_salt("minecraft_logs_instance").selected_text(name).width(260.0).show_ui(ui,|ui| {
                for (id,run) in &state.runs {ui.selectable_value(&mut state.selected,Some(id.clone()),format!("{} · {}",run.source.name,run.source.handle.snapshot().version_id));}
            });
            }
        });
        if let Some(run)=state.selected.as_ref().and_then(|id|state.runs.get_mut(id)) {
            let p=run.source.handle.snapshot();
            ui.horizontal_wrapped(|ui| {
                let color=match p.state {crate::minecraft::process::ProcessState::Running=>theme::SUCCESS,crate::minecraft::process::ProcessState::Crashed|crate::minecraft::process::ProcessState::Failed=>theme::ERROR,_=>theme::ACCENT};
                ui.label(RichText::new(format!("{:?}",p.state)).color(color));
                ui.label(RichText::new(format!("{} · {}",p.instance_id,p.version_id)).small().color(theme::TEXT_SECONDARY));
                if let Some(pid)=p.process_id {ui.label(RichText::new(format!("PID {pid}")).small());}
                if let Some(code)=p.exit_code {ui.label(RichText::new(format!("Exit code: {code}")).small());}
                if let Some(signal)=p.exit_signal {ui.label(RichText::new(format!("Signal: {signal}")).small());}
            });
            if let Some(error)=p.error {ui.colored_label(theme::ERROR,error);}
            ui.horizontal(|ui| {
                ui.checkbox(&mut run.auto_scroll,"Auto-scroll");
                if ui.button("Clear visible output").on_hover_text("Hide current output in this window; captured history is retained by the process service.").clicked(){run.clear_visible();}
                ui.add(egui::TextEdit::singleline(&mut run.search).hint_text("Search output").char_limit(256).desired_width(250.0));
            });
        }
    });
    egui::CentralPanel::default().frame(egui::Frame::new().fill(theme::BACKGROUND).inner_margin(12)).show(ui,|ui| {
        let Some(run)=state.selected.as_ref().and_then(|id|state.runs.get(id)) else {empty_state(ui);return;};
        let rows=run.rows();
        if rows.dropped_bytes>0 || rows.omitted_rows>0 {
            ui.label(RichText::new(format!("Bounded history · {} bytes evicted by capture · {} rows omitted from this view",rows.dropped_bytes,rows.omitted_rows)).small().color(theme::ACCENT));
        }
        ui.label(RichText::new("UTC timestamps · stdout / stderr · long lines split near 4096 bytes").small().color(theme::TEXT_SECONDARY));
        ui.separator();
        let height=ui.text_style_height(&egui::TextStyle::Small);
        egui::ScrollArea::both().id_salt(("minecraft_output",&run.source.instance_id,run.clear_before))
            .auto_shrink([false,false]).stick_to_bottom(run.auto_scroll)
            .show_rows(ui,height,rows.lines.len(),|ui,range| {
                for line in &rows.lines[range] {
                    let (label,color)=match line.stream {OutputStream::Stdout=>("OUT",theme::TEXT),OutputStream::Stderr=>("ERR",theme::ERROR)};
                    let mut job=egui::text::LayoutJob::default();
                    let format=|color|egui::TextFormat{font_id:egui::FontId::monospace(theme::SMALL_SIZE),color,..Default::default()};
                    job.append(&format!("[{}] {label}  ",timestamp(line.timestamp)),0.0,format(if line.stream==OutputStream::Stderr {theme::ERROR}else{theme::TEXT_SECONDARY}));
                    job.append(&line.text,0.0,format(color));
                    ui.add(egui::Label::new(job).wrap_mode(egui::TextWrapMode::Extend));
                }
            });
    });
}

pub(super) const EMPTY_ART: &str = "+----------------------+\n| >_                   |\n|                      |\n+----------------------+";

fn empty_state(ui: &mut egui::Ui) {
    let height = ui.text_style_height(&egui::TextStyle::Monospace);
    let block_height = height * 7.0 + theme::SPACE * 4.0;
    ui.add_space(((ui.available_height() - block_height) / 2.0).max(0.0));
    ui.vertical_centered(|ui| {
        ui.add(
            egui::Label::new(
                RichText::new(EMPTY_ART)
                    .monospace()
                    .color(theme::TEXT_SECONDARY),
            )
            .halign(egui::Align::LEFT)
            .wrap_mode(egui::TextWrapMode::Extend),
        );
        ui.add_space(theme::SPACE);
        ui.label(
            RichText::new("RUN AN INSTANCE FIRST")
                .monospace()
                .strong()
                .color(theme::ACCENT),
        );
        ui.label(
            RichText::new("Minecraft output will appear here after you launch an instance.")
                .monospace()
                .small()
                .color(theme::TEXT_SECONDARY),
        );
        ui.add_space(theme::SPACE);
        ui.label(
            RichText::new("> _")
                .monospace()
                .small()
                .color(theme::TEXT_SECONDARY),
        );
    });
}
