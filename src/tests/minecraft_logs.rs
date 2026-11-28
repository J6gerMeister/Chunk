use super::*;
use crate::minecraft::{
    launch::LaunchConfiguration,
    process::{ProcessManager, ProcessOptions},
};
use std::{
    ffi::OsString,
    fs,
    path::PathBuf,
    time::{Duration, Instant, UNIX_EPOCH},
};
struct Fixture {
    root: PathBuf,
    manager: ProcessManager,
    sources: Vec<LogSource>,
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "chunk-logs-window-test-{}",
            crate::instances::new_id()
        ));
        fs::create_dir(&root).unwrap();
        Self {
            root,
            manager: ProcessManager::with_options(ProcessOptions {
                graceful_stop_timeout: Duration::from_millis(50),
                ..Default::default()
            })
            .unwrap(),
            sources: vec![],
        }
    }
    fn start(&mut self, mode: &str) -> LogSource {
        let id = crate::instances::new_id();
        let game = self.root.join(&id);
        fs::create_dir(&game).unwrap();
        let main = "minecraft::process::tests::child_process_fixture";
        let jvm_arguments = vec![OsString::from("--exact")];
        let game_arguments = vec![
            OsString::from("--ignored"),
            "--nocapture".into(),
            "--test-threads=1".into(),
            "--skip".into(),
            serde_json::json!({"mode":mode}).to_string().into(),
        ];
        let mut arguments = jvm_arguments.clone();
        arguments.push(main.into());
        arguments.extend(game_arguments.clone());
        let configuration = LaunchConfiguration {
            instance_id: id.clone(),
            version_id: "1.21.8".into(),
            java_executable: std::env::current_exe().unwrap(),
            working_directory: game,
            native_directory: self.root.clone(),
            jvm_arguments,
            classpath_entries: vec![],
            classpath: OsString::new(),
            main_class: main.into(),
            game_arguments,
            arguments,
            warnings: vec![],
        };
        let source = LogSource {
            instance_id: id.clone(),
            name: format!("Test {id}"),
            handle: self.manager.start(configuration).unwrap(),
        };
        self.sources.push(source.clone());
        source
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        for source in &self.sources {
            let _ = source.handle.terminate();
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while self
            .sources
            .iter()
            .any(|s| s.handle.snapshot().state.is_active())
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        let root = fs::canonicalize(&self.root).unwrap();
        assert_eq!(
            root.parent(),
            Some(fs::canonicalize(std::env::temp_dir()).unwrap().as_path())
        );
        assert!(
            root.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("chunk-logs-window-test-")
        );
        fs::remove_dir_all(root).unwrap();
    }
}
fn wait(source: &LogSource, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !condition() {
        assert!(
            Instant::now() < deadline,
            "Process {:?}",
            source.handle.snapshot()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn ready(source: &LogSource) {
    wait(source, || {
        let bytes: Vec<_> = source
            .handle
            .output_since(None)
            .chunks
            .iter()
            .flat_map(|c| c.bytes.iter().copied())
            .collect();
        String::from_utf8_lossy(&bytes).contains("FIXTURE_READY")
    });
}
fn ended(source: &LogSource) {
    wait(source, || !source.handle.snapshot().state.is_active());
}

#[test]
fn real_stdout_stderr_timestamps_and_sequence_order_are_present() {
    let mut f = Fixture::new();
    let s = f.start("echo");
    ended(&s);
    let view = RunView::new(s.clone());
    let rows = view.rows();
    assert!(
        rows.lines
            .iter()
            .any(|r| r.text.contains("STDOUT_MARKER") && r.stream == OutputStream::Stdout)
    );
    assert!(
        rows.lines
            .iter()
            .any(|r| r.text.contains("STDERR_MARKER") && r.stream == OutputStream::Stderr)
    );
    assert!(
        rows.lines
            .windows(2)
            .all(|r| r[0].sequence <= r[1].sequence)
    );
    assert!(
        rows.lines
            .iter()
            .all(|r| r.timestamp >= s.handle.snapshot().requested_at)
    );
}

#[test]
fn split_utf8_lines_and_independent_streams_keep_first_byte_timestamps() {
    let t = UNIX_EPOCH + Duration::from_secs(1);
    let rows = project(&[
        OutputChunk {
            sequence: 0,
            captured_at: t,
            stream: OutputStream::Stdout,
            bytes: b"caf\xc3".to_vec(),
        },
        OutputChunk {
            sequence: 1,
            captured_at: t + Duration::from_secs(1),
            stream: OutputStream::Stderr,
            bytes: b"error\n".to_vec(),
        },
        OutputChunk {
            sequence: 2,
            captured_at: t + Duration::from_secs(2),
            stream: OutputStream::Stdout,
            bytes: b"\xa9\n".to_vec(),
        },
    ]);
    assert_eq!(rows.lines[0].text, "café");
    assert_eq!(rows.lines[0].timestamp, t);
    assert_eq!(rows.lines[1].text, "error");
}

#[test]
fn close_reopen_and_repeated_sidebar_requests_preserve_history_without_stopping() {
    let mut f = Fixture::new();
    let s = f.start("wait");
    ready(&s);
    let mut window = WindowState::default();
    window.sync(f.sources.clone());
    assert!(window.open);
    assert!(window.focus_requested);
    let count = window.runs[&s.instance_id].rows().lines.len();
    window.close();
    assert!(s.handle.snapshot().state.is_active());
    window.sync(f.sources.clone());
    assert!(
        !window.open,
        "Closing must not trigger another automatic open"
    );
    for _ in 0..5 {
        window.request_open(Some(&s.instance_id));
        assert_eq!(window.runs.len(), 1);
    }
    assert_eq!(window.runs[&s.instance_id].rows().lines.len(), count);
    assert!(s.handle.snapshot().state.is_active());
}

#[test]
fn multiple_instances_switch_without_mixing_history_or_view_controls() {
    let mut f = Fixture::new();
    let a = f.start("wait");
    let b = f.start("wait");
    ready(&a);
    ready(&b);
    let mut window = WindowState::default();
    window.sync(f.sources.clone());
    window.selected = Some(a.instance_id.clone());
    window.runs.get_mut(&a.instance_id).unwrap().search = "STDERR".into();
    window.runs.get_mut(&a.instance_id).unwrap().auto_scroll = false;
    window.request_open(Some(&b.instance_id));
    assert_eq!(window.selected.as_deref(), Some(b.instance_id.as_str()));
    let rows = window.runs[&b.instance_id].rows();
    assert!(rows.lines.iter().any(|r| r.text.contains(&b.instance_id)));
    assert!(!rows.lines.iter().any(|r| r.text.contains(&a.instance_id)));
    window.request_open(Some(&a.instance_id));
    assert_eq!(window.runs[&a.instance_id].search, "STDERR");
    assert!(!window.runs[&a.instance_id].auto_scroll);
    assert!(window.runs[&b.instance_id].auto_scroll);
    assert!(window.runs[&b.instance_id].search.is_empty());
}

#[test]
fn clear_and_search_affect_only_the_view_and_new_output_is_still_visible() {
    let mut f = Fixture::new();
    let s = f.start("wait");
    ready(&s);
    let mut view = RunView::new(s.clone());
    view.search = "stderr_marker".into();
    let rows = view.rows();
    assert_eq!(rows.lines.len(), 1);
    assert_eq!(rows.lines[0].stream, OutputStream::Stderr);
    view.search.clear();
    view.clear_visible();
    assert!(view.rows().lines.is_empty());
    assert!(!s.handle.output_since(None).chunks.is_empty());
    fs::write(f.root.join(&s.instance_id).join("release"), b"finish").unwrap();
    ended(&s);
    assert!(!view.rows().lines.is_empty());
    assert!(
        !view
            .rows()
            .lines
            .iter()
            .any(|r| r.text.contains("STDOUT_MARKER"))
    );
}

#[test]
fn no_active_process_can_open_empty_window_and_reopen_finished_history() {
    let mut window = WindowState::default();
    window.request_open(None);
    assert!(window.open);
    assert!(window.focus_requested);
    assert!(window.selected.is_none());
    let mut f = Fixture::new();
    let s = f.start("crash");
    ended(&s);
    window.sync(f.sources.clone());
    assert!(window.open);
    window.close();
    window.request_open(None);
    assert!(window.open);
    assert_eq!(window.selected.as_deref(), Some(s.instance_id.as_str()));
    assert!(!window.runs[&s.instance_id].rows().lines.is_empty());
    assert_eq!(s.handle.snapshot().state, ProcessState::Crashed);
    assert_eq!(s.handle.snapshot().exit_code, Some(23));
}

#[test]
fn renderer_displays_real_crash_exit_code_and_failure_information() {
    let mut f = Fixture::new();
    let s = f.start("crash");
    ended(&s);
    let mut window = WindowState::default();
    window.sync(f.sources.clone());
    let ctx = eframe::egui::Context::default();
    render(&mut window, &ctx, vec![]);
    let (_, text) = render(&mut window, &ctx, vec![]);
    assert!(text.iter().any(|(t, _)| t == "Crashed"));
    assert!(text.iter().any(|(t, _)| t == "Exit code: 23"));
    assert!(
        text.iter()
            .any(|(t, _)| t.contains("terminated unexpectedly"))
    );
}

#[test]
fn one_stable_native_viewport_is_registered_and_can_be_removed_and_reopened() {
    let mut f = Fixture::new();
    let s = f.start("wait");
    ready(&s);
    let window = MinecraftLogs::default();
    window.sync(f.sources.clone());
    let context = eframe::egui::Context::default();
    context.set_embed_viewports(false);
    let id = crate::ui::minecraft_logs::viewport_id();
    for _ in 0..3 {
        window.state().request_open(None);
        let mut output = context.run_ui(Default::default(), |ui| window.show(ui.ctx()).unwrap());
        assert!(output.viewport_output.contains_key(&id));
        assert_eq!(output.viewport_output.len(), 2);
        output.textures_delta.clear();
    }
    window.state().close();
    let mut output = context.run_ui(Default::default(), |ui| window.show(ui.ctx()).unwrap());
    assert!(
        output
            .viewport_output
            .get(&id)
            .is_none_or(|v| v.viewport_ui_cb.is_none())
    );
    output.textures_delta.clear();
    assert!(s.handle.snapshot().state.is_active());
    window.state().request_open(None);
    let mut output = context.run_ui(Default::default(), |ui| window.show(ui.ctx()).unwrap());
    assert!(output.viewport_output.contains_key(&id));
    output.textures_delta.clear();
}

fn render(
    window: &mut WindowState,
    ctx: &eframe::egui::Context,
    events: Vec<eframe::egui::Event>,
) -> ((), Vec<(String, eframe::egui::Pos2)>) {
    use eframe::egui;
    let mut output = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1100.0, 700.0),
            )),
            events,
            ..Default::default()
        },
        |ui| crate::ui::minecraft_logs::contents(ui, window),
    );
    fn collect(shape: &egui::Shape, result: &mut Vec<(String, egui::Pos2)>) {
        match shape {
            egui::Shape::Text(t) => result.push((
                t.galley.job.text.clone(),
                t.pos + t.galley.rect.center().to_vec2(),
            )),
            egui::Shape::Vec(v) => {
                for s in v {
                    collect(s, result)
                }
            }
            _ => (),
        }
    }
    let mut texts = vec![];
    for shape in &output.shapes {
        collect(&shape.shape, &mut texts);
    }
    output.textures_delta.clear();
    ((), texts)
}
fn click(window: &mut WindowState, ctx: &eframe::egui::Context, label: &str) {
    use eframe::egui;
    render(window, ctx, vec![]);
    let (_, text) = render(window, ctx, vec![]);
    let pos = text
        .iter()
        .find(|(t, _)| t == label)
        .unwrap_or_else(|| panic!("Missing {label}: {text:?}"))
        .1;
    render(
        window,
        ctx,
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Default::default(),
            },
        ],
    );
    render(
        window,
        ctx,
        vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        }],
    );
}

#[test]
fn real_auto_scroll_and_clear_controls_update_only_selected_view() {
    let mut f = Fixture::new();
    let s = f.start("wait");
    ready(&s);
    let mut window = WindowState::default();
    window.sync(f.sources.clone());
    let ctx = eframe::egui::Context::default();
    click(&mut window, &ctx, "Auto-scroll");
    assert!(!window.runs[&s.instance_id].auto_scroll);
    click(&mut window, &ctx, "Clear visible output");
    assert!(window.runs[&s.instance_id].rows().lines.is_empty());
    assert!(s.handle.snapshot().state.is_active());
    assert!(!s.handle.output_since(None).chunks.is_empty());
}

#[test]
fn large_real_output_and_projection_both_remain_bounded() {
    let mut f = Fixture::new();
    let s = f.start("large");
    ended(&s);
    let view = RunView::new(s);
    let rows = view.rows();
    assert!(rows.dropped_bytes > 0);
    assert!(rows.lines.len() <= MAX_ROWS);
    assert!(rows.lines.iter().all(|r| r.text.len() <= MAX_LINE_BYTES));
    let rows = project(&[OutputChunk {
        sequence: 0,
        captured_at: SystemTime::now(),
        stream: OutputStream::Stdout,
        bytes: vec![b'\n'; MAX_ROWS * 2],
    }]);
    assert_eq!(rows.lines.len(), MAX_ROWS);
    assert_eq!(rows.omitted_rows, MAX_ROWS);
}

#[test]
fn launcher_console_never_receives_the_real_game_streams() {
    let mut f = Fixture::new();
    let s = f.start("echo");
    ended(&s);
    let mut dock = crate::ui::terminal_dock::TerminalDock::default();
    dock.log(
        crate::launcher_console::Level::Info,
        "Launcher diagnostic event",
    );
    let instance = crate::instance_creation::test_draft()
        .into_instance()
        .unwrap()
        .0;
    let context = eframe::egui::Context::default();
    let mut output = context.run_ui(Default::default(), |ui| {
        dock.show(ui, &instance, &instance.java_settings, &[]);
    });
    fn all_text(shape: &eframe::egui::Shape, result: &mut String) {
        match shape {
            eframe::egui::Shape::Text(t) => result.push_str(&t.galley.job.text),
            eframe::egui::Shape::Vec(v) => {
                for s in v {
                    all_text(s, result)
                }
            }
            _ => (),
        }
    }
    let mut text = String::new();
    for shape in &output.shapes {
        all_text(&shape.shape, &mut text);
    }
    output.textures_delta.clear();
    assert!(text.contains("Launcher diagnostic event"));
    assert!(!text.contains("STDOUT_MARKER"));
    assert!(!text.contains("STDERR_MARKER"));
}

#[test]
fn native_close_event_only_closes_the_viewport() {
    use eframe::egui;
    let mut f = Fixture::new();
    let s = f.start("wait");
    ready(&s);
    let window = MinecraftLogs::default();
    window.sync(f.sources.clone());
    let ctx = egui::Context::default();
    ctx.set_embed_viewports(false);
    let id = crate::ui::minecraft_logs::viewport_id();
    let mut output = ctx.run_ui(Default::default(), |ui| window.show(ui.ctx()).unwrap());
    let callback = output.viewport_output[&id].viewport_ui_cb.clone().unwrap();
    output.textures_delta.clear();
    let mut input = egui::RawInput {
        viewport_id: id,
        ..Default::default()
    };
    input.viewports.insert(
        id,
        egui::ViewportInfo {
            parent: Some(egui::ViewportId::ROOT),
            events: vec![egui::ViewportEvent::Close],
            ..Default::default()
        },
    );
    let mut output = ctx.run_ui(input, |ui| callback(ui));
    output.textures_delta.clear();
    assert!(!window.state().open);
    assert!(s.handle.snapshot().state.is_active());
    assert!(!s.handle.snapshot().stop_requested);
}

#[test]
fn sidebar_logs_click_preserves_navigation_without_active_processes() {
    use crate::ui::sidebar::{Page, Sidebar};
    use eframe::egui;
    let mut window = WindowState::default();
    let ctx = egui::Context::default();
    let sidebar = Sidebar::new(&ctx);
    let instance = crate::instance_creation::test_draft()
        .into_instance()
        .unwrap()
        .0;
    let mut page = Page::Instances;
    let mut editing = Some(0);
    let mut clicked = false;
    let mut frame = |events: Vec<egui::Event>| {
        let mut output = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1100.0, 700.0),
                )),
                events,
                ..Default::default()
            },
            |ui| {
                let navigated = sidebar.show(
                    ui,
                    &mut page,
                    &mut editing,
                    std::slice::from_ref(&instance),
                    None,
                    &mut clicked,
                    None,
                    &mut None,
                );
                assert!(!navigated);
                assert!(page == Page::Instances);
                assert_eq!(editing, Some(0));
            },
        );
        fn position(shape: &egui::Shape) -> Option<egui::Pos2> {
            match shape {
                egui::Shape::Text(t) if t.galley.job.text == "Logs" => {
                    Some(t.pos + t.galley.rect.center().to_vec2())
                }
                egui::Shape::Vec(v) => v.iter().find_map(position),
                _ => None,
            }
        }
        let pos = output.shapes.iter().find_map(|s| position(&s.shape));
        output.textures_delta.clear();
        pos
    };
    let pos = frame(vec![]).unwrap();
    for _ in 0..3 {
        frame(vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Default::default(),
            },
        ]);
        frame(vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        }]);
    }
    drop(frame);
    assert!(clicked);
    window.request_open(None);
    assert!(window.open);
    assert!(window.runs.is_empty());
}

#[test]
fn editor_logs_tab_links_to_the_native_window_without_sample_game_output() {
    let context = eframe::egui::Context::default();
    let mut state = crate::ui::logs::LogsState;
    let mut output = context.run_ui(Default::default(), |ui| {
        crate::ui::logs::show(ui, &mut state, false);
    });
    fn text(shape: &eframe::egui::Shape, result: &mut String) {
        match shape {
            eframe::egui::Shape::Text(t) => result.push_str(&t.galley.job.text),
            eframe::egui::Shape::Vec(v) => {
                for s in v {
                    text(s, result)
                }
            }
            _ => (),
        }
    }
    let mut rendered = String::new();
    for shape in &output.shapes {
        text(&shape.shape, &mut rendered);
    }
    output.textures_delta.clear();
    assert!(rendered.contains("separate Logs window"));
    assert!(!rendered.contains("Birch Valley"));
    assert!(!rendered.contains("Starting game client"));
}

#[test]
fn empty_window_renders_centered_ascii_message_and_terminal_prompt() {
    let mut window = WindowState::default();
    window.request_open(None);
    let ctx = eframe::egui::Context::default();
    render(&mut window, &ctx, vec![]);
    let (_, text) = render(&mut window, &ctx, vec![]);
    let (art, art_pos) = text
        .iter()
        .find(|(t, _)| t.starts_with("+---"))
        .expect("ASCII terminal");
    assert!(art.is_ascii());
    let widths: Vec<_> = art.lines().map(str::len).collect();
    assert_eq!(widths.len(), 4);
    assert!(widths.iter().all(|w| *w == widths[0]));
    let (_, message_pos) = text
        .iter()
        .find(|(t, _)| t == "RUN AN INSTANCE FIRST")
        .expect("Empty message");
    assert!((art_pos.x - 550.0).abs() < 2.0);
    assert!((message_pos.x - 550.0).abs() < 2.0);
    assert!(
        message_pos.y > 200.0 && message_pos.y < 500.0,
        "Message should be visually centered: {message_pos:?}"
    );
    assert!(text.iter().any(|(t, _)| {
        t.contains("Minecraft output will appear here after you launch an instance.")
    }));
    assert!(text.iter().any(|(t, _)| t == "> _"));
    assert!(!text.iter().any(|(t, _)| t == "Auto-scroll"));
}

#[test]
fn already_open_empty_window_transitions_to_live_output_then_retains_exit_history() {
    let mut f = Fixture::new();
    let mut window = WindowState::default();
    window.request_open(None);
    let ctx = eframe::egui::Context::default();
    let (_, text) = render(&mut window, &ctx, vec![]);
    assert!(text.iter().any(|(t, _)| t == "RUN AN INSTANCE FIRST"));
    let source = f.start("wait");
    ready(&source);
    window.sync(f.sources.clone());
    let (_, text) = render(&mut window, &ctx, vec![]);
    assert!(!text.iter().any(|(t, _)| t == "RUN AN INSTANCE FIRST"));
    assert!(window.open);
    assert!(
        window.runs[&source.instance_id]
            .rows()
            .lines
            .iter()
            .any(|r| r.text.contains("STDOUT_MARKER"))
    );
    fs::write(f.root.join(&source.instance_id).join("release"), b"done").unwrap();
    ended(&source);
    window.sync(f.sources.clone());
    window.close();
    window.request_open(None);
    let (_, text) = render(&mut window, &ctx, vec![]);
    assert!(text.iter().any(|(t, _)| t == "Exited"));
    assert!(text.iter().any(|(t, _)| t == "Exit code: 0"));
    assert!(!text.iter().any(|(t, _)| t == "RUN AN INSTANCE FIRST"));
    window.runs.get_mut(&source.instance_id).unwrap().search = "a query with no matches".into();
    let (_, text) = render(&mut window, &ctx, vec![]);
    assert!(!text.iter().any(|(t, _)| t == "RUN AN INSTANCE FIRST"));
}

#[test]
fn repeated_empty_window_requests_register_only_one_native_viewport() {
    let window = MinecraftLogs::default();
    let ctx = eframe::egui::Context::default();
    ctx.set_embed_viewports(false);
    let id = crate::ui::minecraft_logs::viewport_id();
    for _ in 0..5 {
        window.state().request_open(None);
        let mut output = ctx.run_ui(Default::default(), |ui| window.show(ui.ctx()).unwrap());
        assert_eq!(output.viewport_output.len(), 2);
        assert!(output.viewport_output.contains_key(&id));
        output.textures_delta.clear();
        assert!(window.state().runs.is_empty());
    }
    window.state().close();
    window.state().request_open(None);
    let mut output = ctx.run_ui(Default::default(), |ui| window.show(ui.ctx()).unwrap());
    assert!(output.viewport_output.contains_key(&id));
    output.textures_delta.clear();
}
