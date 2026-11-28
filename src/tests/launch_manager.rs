use super::*;
use crate::{
    installation_manager::InstallationKey,
    minecraft::{installer::InstallationProgress, process::ProcessOptions},
};
use std::{
    collections::VecDeque,
    ffi::OsString,
    fs,
    path::PathBuf,
    sync::{
        Mutex,
        mpsc::{self, Receiver, Sender},
    },
    time::{Duration, Instant},
};
type ResultMessage = Result<LaunchConfiguration, String>;
struct Task(Receiver<ResultMessage>);
impl Preparation for Task {
    fn poll(&mut self) -> Option<ResultMessage> {
        match self.0.try_recv() {
            Ok(r) => Some(r),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(_) => Some(Err("Preparation worker stopped".into())),
        }
    }
}
#[derive(Default)]
struct Mock {
    requests: Mutex<Vec<String>>,
    options: Mutex<Vec<LaunchOptions>>,
    pending: Mutex<VecDeque<Receiver<ResultMessage>>>,
}
impl Mock {
    fn queue(&self) -> Sender<ResultMessage> {
        let (tx, rx) = mpsc::channel();
        self.pending.lock().unwrap().push_back(rx);
        tx
    }
}
impl Backend for Mock {
    fn prepare(
        &self,
        _: LauncherPaths,
        id: String,
        options: LaunchOptions,
    ) -> Result<Box<dyn Preparation>, String> {
        self.requests.lock().unwrap().push(id);
        self.options.lock().unwrap().push(options);
        Ok(Box::new(Task(
            self.pending
                .lock()
                .unwrap()
                .pop_front()
                .ok_or("Mock preparation unavailable")?,
        )))
    }
}
struct Fixture {
    root: PathBuf,
    instances: Vec<Instance>,
    manager: LaunchManager,
    backend: Arc<Mock>,
    accounts: crate::accounts::AccountManager,
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "chunk-launch-ui-test-{}",
            crate::instances::new_id()
        ));
        fs::create_dir(&root).unwrap();
        let backend = Arc::new(Mock::default());
        let mut manager = LaunchManager::new(Some(LauncherPaths::at(root.clone())));
        manager.backend = backend.clone();
        manager.processes = ProcessManager::with_options(ProcessOptions {
            graceful_stop_timeout: Duration::from_millis(50),
            ..Default::default()
        })
        .unwrap();
        let mut f = Self {
            accounts: crate::accounts::tests::launch_test_manager(LauncherPaths::at(root.clone())),
            root,
            instances: vec![],
            manager,
            backend,
        };
        f.add();
        f
    }
    fn add(&mut self) {
        let mut i = crate::instance_creation::test_draft()
            .into_instance()
            .unwrap()
            .0;
        i.id = crate::instances::new_id();
        i.minecraft = "1.21.8".into();
        i.loader = "Vanilla".into();
        fs::create_dir(self.root.join(&i.id)).unwrap();
        self.instances.push(i);
    }
    fn installation(&self, n: usize) -> InstallationView {
        let key = InstallationKey::of(&self.instances[n]);
        InstallationView {
            key: key.clone(),
            progress: InstallationProgress {
                instance_id: key.instance_id,
                version_id: Some(key.version_id),
                state: InstallationState::Completed,
                files_complete: 0,
                files_total: None,
                downloaded_bytes: 0,
                total_bytes: None,
                current_download: None,
                current_item: None,
                error: None,
                warnings: vec![],
                stages: vec![InstallationState::Completed],
            },
            checking: false,
            active: false,
            cancelling: false,
            blocked: None,
        }
    }
    fn view(&self, n: usize) -> LaunchView {
        self.manager.view(&self.instances[n], &self.installation(n))
    }
    fn execute(&mut self, n: usize) -> Result<(), String> {
        self.manager.execute(
            self.view(n).command().unwrap(),
            &self.instances,
            &self.installation(n),
            &self.accounts,
        )
    }
    fn config(&self, n: usize, mode: &str) -> LaunchConfiguration {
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
        LaunchConfiguration {
            instance_id: self.instances[n].id.clone(),
            version_id: "1.21.8".into(),
            java_executable: std::env::current_exe().unwrap(),
            working_directory: self.root.join(&self.instances[n].id),
            native_directory: self.root.clone(),
            jvm_arguments,
            classpath_entries: vec![],
            classpath: OsString::new(),
            main_class: main.into(),
            game_arguments,
            arguments,
            warnings: vec![],
        }
    }
    fn wait(&mut self, n: usize, predicate: impl Fn(&LaunchView) -> bool) -> LaunchView {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            self.manager.poll(&self.instances);
            let v = self.view(n);
            if predicate(&v) {
                return v;
            }
            assert!(
                Instant::now() < deadline,
                "State {} {:?}",
                v.label(),
                v.error
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    fn run(&mut self, n: usize, mode: &str) {
        let tx = self.backend.queue();
        self.execute(n).unwrap();
        tx.send(Ok(self.config(n, mode))).unwrap();
        self.wait(n, |v| v.state == Some(ProcessState::Running));
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        for snapshot in self.manager.processes.snapshots() {
            if snapshot.state.is_active() {
                let _ = self.manager.processes.terminate(&snapshot.instance_id);
            }
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while self
            .manager
            .processes
            .snapshots()
            .iter()
            .any(|p| p.state.is_active())
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(5));
        }
        let path = fs::canonicalize(&self.root).unwrap();
        assert_eq!(
            path.parent(),
            Some(fs::canonicalize(std::env::temp_dir()).unwrap().as_path())
        );
        assert!(
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("chunk-launch-ui-test-")
        );
        fs::remove_dir_all(path).unwrap();
    }
}

#[test]
fn launch_action_prepares_then_starts_real_test_process_and_stop_is_single_request() {
    let mut f = Fixture::new();
    let tx = f.backend.queue();
    assert_eq!(f.view(0).button_label(), "Launch");
    f.execute(0).unwrap();
    assert_eq!(f.view(0).label(), "Starting");
    assert!(f.view(0).action().is_none());
    let backend = f.backend.clone();
    f.wait(0, |_| !backend.requests.lock().unwrap().is_empty());
    assert_eq!(
        *f.backend.requests.lock().unwrap(),
        vec![f.instances[0].id.clone()]
    );
    tx.send(Ok(f.config(0, "wait"))).unwrap();
    f.wait(0, |v| v.state == Some(ProcessState::Running));
    let options = f.backend.options.lock().unwrap()[0].clone();
    assert_eq!(options.player_name, "FirstPlayer");
    assert_eq!(options.access_token, "minecraft-access-secret");
    assert_eq!(
        f.view(0).process.unwrap().account.unwrap().username,
        "FirstPlayer"
    );
    assert_eq!(f.view(0).button_label(), "Stop");
    f.execute(0).unwrap();
    assert!(matches!(
        f.view(0).state,
        Some(ProcessState::Stopping | ProcessState::Exited)
    ));
    assert!(f.manager.stop(&f.instances[0].id).is_err());
    let v = f.wait(0, |v| v.state == Some(ProcessState::Exited));
    assert_eq!(v.button_label(), "Launch");
    assert!(v.last_result().is_some());
}

#[test]
fn incomplete_checking_and_wrong_version_installations_block_launch() {
    let mut f = Fixture::new();
    for status in [
        InstallationState::NotInstalled,
        InstallationState::Preparing,
        InstallationState::Failed,
    ] {
        let mut i = f.installation(0);
        i.progress.state = status;
        assert!(f.manager.view(&f.instances[0], &i).action().is_none());
        let command = Command {
            instance_id: f.instances[0].id.clone(),
            version_id: "1.21.8".into(),
            action: Action::Launch,
        };
        assert!(
            f.manager
                .execute(command, &f.instances, &i, &f.accounts)
                .is_err()
        );
    }
    assert!(f.backend.requests.lock().unwrap().is_empty());
    let mut i = f.installation(0);
    i.checking = true;
    assert!(f.manager.view(&f.instances[0], &i).blocked.is_some());
    i.checking = false;
    i.key.version_id = "different".into();
    assert!(f.manager.view(&f.instances[0], &i).blocked.is_some());
}

#[test]
fn preparation_errors_including_java_compatibility_are_visible_and_retryable() {
    let mut f = Fixture::new();
    for error in [
        "Java compatibility: Minecraft requires Java 21; Java 17 is not accepted",
        "Selected Java runtime is unavailable",
        "Required client JAR is missing",
        "Launch preparation failed",
    ] {
        let tx = f.backend.queue();
        f.execute(0).unwrap();
        tx.send(Err(error.into())).unwrap();
        let v = f.wait(0, |v| v.state == Some(ProcessState::Failed));
        assert_eq!(v.error.as_deref(), Some(error));
        assert_eq!(v.button_label(), "Retry launch");
    }
    let tx = f.backend.queue();
    f.execute(0).unwrap();
    assert!(f.view(0).error.is_none());
    tx.send(Ok(f.config(0, "echo"))).unwrap();
    f.wait(0, |v| v.state == Some(ProcessState::Exited));
}

#[test]
fn process_startup_failure_and_crash_are_visible_and_retry_uses_new_attempt() {
    let mut f = Fixture::new();
    let tx = f.backend.queue();
    f.execute(0).unwrap();
    let mut c = f.config(0, "echo");
    c.java_executable = f.root.join("missing.exe");
    tx.send(Ok(c)).unwrap();
    let v = f.wait(0, |v| v.state == Some(ProcessState::Failed));
    assert!(v.error.unwrap().contains("unavailable"));
    let tx = f.backend.queue();
    f.execute(0).unwrap();
    tx.send(Ok(f.config(0, "crash"))).unwrap();
    let v = f.wait(0, |v| v.state == Some(ProcessState::Crashed));
    assert_eq!(v.process.unwrap().exit_code, Some(23));
    assert!(v.error.is_some());
    let tx = f.backend.queue();
    f.execute(0).unwrap();
    tx.send(Ok(f.config(0, "echo"))).unwrap();
    assert!(
        f.wait(0, |v| v.state == Some(ProcessState::Exited))
            .error
            .is_none()
    );
}

#[test]
fn duplicate_preparation_and_process_launches_are_rejected() {
    let mut f = Fixture::new();
    let tx = f.backend.queue();
    f.execute(0).unwrap();
    let c = Command {
        instance_id: f.instances[0].id.clone(),
        version_id: "1.21.8".into(),
        action: Action::Launch,
    };
    assert!(
        f.manager
            .execute(c.clone(), &f.instances, &f.installation(0), &f.accounts)
            .is_err()
    );
    tx.send(Ok(f.config(0, "wait"))).unwrap();
    f.wait(0, |v| v.state == Some(ProcessState::Running));
    assert!(
        f.manager
            .execute(c, &f.instances, &f.installation(0), &f.accounts)
            .is_err()
    );
    assert_eq!(f.backend.requests.lock().unwrap().len(), 1);
}

#[test]
fn navigation_reordering_and_multiple_instances_keep_independent_process_state() {
    let mut f = Fixture::new();
    f.add();
    f.run(0, "wait");
    f.run(1, "wait");
    let first = f.instances[0].id.clone();
    let second = f.instances[1].id.clone();
    // Viewing another page does not transfer or clear ownership. Polling continues globally.
    for _ in 0..3 {
        f.manager.poll(&f.instances);
        assert_eq!(f.view(1).label(), "Running");
        assert_eq!(f.view(0).label(), "Running");
    }
    f.instances.swap(0, 1);
    assert_eq!(f.view(0).instance_id, second);
    assert_eq!(f.view(1).instance_id, first);
    f.manager.stop(&first).unwrap();
    f.wait(1, |v| v.state == Some(ProcessState::Exited));
    assert_eq!(f.view(0).label(), "Running");
}

#[test]
fn missing_instances_changed_settings_and_mismatched_preparations_never_start() {
    let mut f = Fixture::new();
    let command = Command {
        instance_id: "missing".into(),
        version_id: "1.21.8".into(),
        action: Action::Launch,
    };
    assert!(
        f.manager
            .execute(command, &f.instances, &f.installation(0), &f.accounts)
            .unwrap_err()
            .contains("missing")
    );
    let tx = f.backend.queue();
    f.execute(0).unwrap();
    let c = f.config(0, "echo");
    f.instances[0].java_settings.memory_mb = 2048;
    tx.send(Ok(c)).unwrap();
    assert!(
        f.wait(0, |v| v.state == Some(ProcessState::Failed))
            .error
            .unwrap()
            .contains("settings changed")
    );
    let tx = f.backend.queue();
    f.execute(0).unwrap();
    let mut c = f.config(0, "echo");
    c.instance_id = "wrong".into();
    tx.send(Ok(c)).unwrap();
    assert!(
        f.wait(0, |v| v.state == Some(ProcessState::Failed))
            .error
            .unwrap()
            .contains("different instance")
    );
}

#[test]
fn unsupported_loaders_are_blocked_without_preparation() {
    let mut f = Fixture::new();
    f.instances[0].loader = "Fabric".into();
    assert!(f.view(0).blocked.unwrap().contains("Vanilla"));
    assert!(f.backend.requests.lock().unwrap().is_empty());
}

fn details_frame(
    f: &Fixture,
    n: usize,
    context: &eframe::egui::Context,
    events: Vec<eframe::egui::Event>,
) -> (
    Option<crate::ui::launch_controls::Command>,
    Vec<(String, eframe::egui::Pos2)>,
) {
    use eframe::egui;
    let mut command = None;
    let mut output = context.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1100.0, 1500.0),
            )),
            events,
            ..Default::default()
        },
        |ui| {
            if let crate::ui::instance_details::DetailsAction::Primary(action) =
                crate::ui::instance_details::show(
                    ui,
                    &f.instances[n],
                    &f.installation(n),
                    &f.view(n),
                    f.manager.is_active(&f.instances[n].id),
                )
            {
                command = Some(action);
            }
        },
    );
    fn text(shape: &egui::Shape, result: &mut Vec<(String, egui::Pos2)>) {
        match shape {
            egui::Shape::Text(t) => result.push((
                t.galley.job.text.clone(),
                t.pos + t.galley.rect.center().to_vec2(),
            )),
            egui::Shape::Vec(v) => {
                for s in v {
                    text(s, result)
                }
            }
            _ => (),
        }
    }
    let mut rendered = vec![];
    for shape in &output.shapes {
        text(&shape.shape, &mut rendered);
    }
    output.textures_delta.clear();
    (command, rendered)
}
fn click_details(
    f: &Fixture,
    n: usize,
    label: &str,
) -> Option<crate::ui::launch_controls::Command> {
    use eframe::egui;
    let context = egui::Context::default();
    let (_, rendered) = details_frame(f, n, &context, vec![]);
    let pos = rendered
        .iter()
        .find(|(text, _)| text == label)
        .unwrap_or_else(|| panic!("Missing {label}: {rendered:?}"))
        .1;
    details_frame(
        f,
        n,
        &context,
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
    details_frame(
        f,
        n,
        &context,
        vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        }],
    )
    .0
}

#[test]
fn actual_details_launch_and_stop_buttons_dispatch_to_the_existing_services() {
    use crate::ui::launch_controls::Command as UiCommand;
    let mut f = Fixture::new();
    let tx = f.backend.queue();
    let UiCommand::Launch(command) = click_details(&f, 0, "Launch").unwrap() else {
        panic!("Wrong action")
    };
    f.manager
        .execute(command, &f.instances, &f.installation(0), &f.accounts)
        .unwrap();
    assert!(click_details(&f, 0, "Starting…").is_none());
    tx.send(Ok(f.config(0, "wait"))).unwrap();
    f.wait(0, |v| v.state == Some(ProcessState::Running));
    let UiCommand::Launch(command) = click_details(&f, 0, "Stop").unwrap() else {
        panic!("Wrong action")
    };
    f.manager
        .execute(command, &f.instances, &f.installation(0), &f.accounts)
        .unwrap();
    // The child may already have exited before the next UI frame.
    assert!(f.manager.stop(&f.instances[0].id).is_err());
    f.wait(0, |v| v.state == Some(ProcessState::Exited));
}

#[test]
fn errors_and_java_selection_are_rendered_in_the_details_interface() {
    let mut f = Fixture::new();
    let java = f.root.join("Java with spaces/java.exe");
    f.instances[0].java_settings.select_executable(&java);
    let tx = f.backend.queue();
    f.execute(0).unwrap();
    tx.send(Err(
        "Java compatibility: selected runtime is incompatible".into()
    ))
    .unwrap();
    f.wait(0, |v| {
        v.error
            .as_deref()
            .is_some_and(|e| e.contains("selected runtime is incompatible"))
    });
    let (_, text) = details_frame(&f, 0, &eframe::egui::Context::default(), vec![]);
    assert!(
        text.iter()
            .any(|(s, _)| s.contains("selected runtime is incompatible"))
    );
    assert!(text.iter().any(|(s, _)| s == "Failed"));
    assert!(text.iter().any(|(s, _)| s == "Retry launch"));
    assert!(text.iter().any(|(s, _)| s == &java.display().to_string()));
}

#[test]
fn launch_without_account_is_blocked_and_offers_accounts_navigation() {
    let mut f = Fixture::new();
    f.accounts = crate::accounts::AccountManager::new(None);
    assert!(f.execute(0).unwrap_err().contains("Accounts"));
    assert!(f.backend.requests.lock().unwrap().is_empty());
    let view = f.view(0);
    assert_eq!(view.state, Some(ProcessState::Failed));
    assert!(view.authentication_error);
    assert!(matches!(
        click_details(&f, 0, "Open Accounts"),
        Some(crate::ui::launch_controls::Command::Accounts)
    ));
}
