//! UI-facing lifecycle only. The installer remains the owner of installation work
//! and progress; receipt reads run on workers, never during rendering.
use crate::{
    instances::Instance,
    minecraft::installer::{
        self, InstallationError, InstallationProgress, InstallationRecord, InstallationState,
        InstallationTask,
    },
    storage::paths::LauncherPaths,
};
use std::{
    collections::{BTreeMap, HashSet},
    sync::{
        Arc,
        mpsc::{self, Receiver, Sender},
    },
};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InstallationKey {
    pub instance_id: String,
    pub version_id: String,
}
impl InstallationKey {
    pub fn of(instance: &Instance) -> Self {
        Self {
            instance_id: instance.id.clone(),
            version_id: instance.minecraft.to_string(),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Start,
    Cancel,
}
#[derive(Clone, Debug)]
pub struct Command {
    pub key: InstallationKey,
    pub action: Action,
}
#[derive(Clone, Debug)]
pub struct InstallationView {
    pub key: InstallationKey,
    pub progress: InstallationProgress,
    pub checking: bool,
    pub active: bool,
    pub cancelling: bool,
    pub blocked: Option<String>,
}
impl InstallationView {
    pub fn label(&self) -> &'static str {
        if self.checking {
            "Checking installation"
        } else if self.cancelling {
            "Cancelling"
        } else if self.blocked.is_some() && !self.active {
            "Installation unavailable"
        } else {
            stage_label(self.progress.state)
        }
    }
    pub fn action(&self) -> Option<Action> {
        if self.active {
            (!self.cancelling).then_some(Action::Cancel)
        } else if self.checking || self.blocked.is_some() {
            None
        } else if matches!(
            self.progress.state,
            InstallationState::NotInstalled
                | InstallationState::Failed
                | InstallationState::Cancelled
        ) {
            Some(Action::Start)
        } else {
            None
        }
    }
    pub fn button_label(&self) -> &'static str {
        match self.action() {
            Some(Action::Cancel) => "Cancel installation",
            Some(Action::Start) if self.progress.state == InstallationState::NotInstalled => {
                "Install"
            }
            Some(Action::Start) => "Retry installation",
            _ if self.checking => "Checking installation…",
            _ if self.cancelling => "Cancelling…",
            _ if self.progress.state == InstallationState::Completed && self.blocked.is_none() => {
                "Launch"
            }
            _ => "Install",
        }
    }
    /// Overall work is not known in advance. Only completion is a reliable overall percentage.
    pub fn overall_fraction(&self) -> Option<f32> {
        (self.progress.state == InstallationState::Completed && self.blocked.is_none())
            .then_some(1.0)
    }
    pub fn stage_fraction(&self) -> Option<f32> {
        if let Some(done) = self.overall_fraction() {
            return Some(done);
        }
        if !self.active
            || matches!(
                self.progress.state,
                InstallationState::Preparing
                    | InstallationState::ExtractingNatives
                    | InstallationState::Verifying
            )
        {
            return None;
        }
        if self.progress.state == InstallationState::DownloadingClient {
            if let Some(download) = &self.progress.current_download {
                return download.total_bytes.filter(|n| *n > 0).map(|total| {
                    (download.downloaded_bytes as f64 / total as f64).clamp(0.0, 1.0) as f32
                });
            }
        }
        self.progress.files_total.filter(|n| *n > 0).map(|total| {
            (self.progress.files_complete as f64 / total as f64).clamp(0.0, 1.0) as f32
        })
    }
    // Download Queue controls only install/cancel; instance launch uses LaunchManager.
    pub fn launch_enabled(&self) -> bool {
        false
    }
    pub fn command(&self) -> Option<Command> {
        self.action().map(|action| Command {
            key: self.key.clone(),
            action,
        })
    }
}
pub fn stage_label(state: InstallationState) -> &'static str {
    use InstallationState::*;
    match state {
        NotInstalled => "Not installed",
        Preparing => "Preparing",
        DownloadingClient => "Downloading client",
        DownloadingLibraries => "Downloading libraries",
        DownloadingNatives => "Downloading natives",
        ExtractingNatives => "Extracting natives",
        DownloadingAssets => "Downloading assets",
        Verifying => "Verifying",
        Completed => "Installed",
        Failed => "Installation failed",
        Cancelled => "Installation cancelled",
    }
}
fn initial(key: &InstallationKey) -> InstallationProgress {
    InstallationProgress {
        instance_id: key.instance_id.clone(),
        version_id: Some(key.version_id.clone()),
        state: InstallationState::NotInstalled,
        files_complete: 0,
        files_total: None,
        downloaded_bytes: 0,
        total_bytes: None,
        current_download: None,
        current_item: None,
        error: None,
        warnings: Vec::new(),
        stages: vec![InstallationState::NotInstalled],
    }
}
trait RunningInstallation: Send {
    fn progress(&self) -> InstallationProgress;
    fn poll(&mut self) -> Option<Result<(), InstallationError>>;
    fn cancel(&self) -> bool;
}
impl RunningInstallation for InstallationTask {
    fn progress(&self) -> InstallationProgress {
        InstallationTask::progress(self)
    }
    fn poll(&mut self) -> Option<Result<(), InstallationError>> {
        self.try_complete().map(|r| r.map(|_| ()))
    }
    fn cancel(&self) -> bool {
        InstallationTask::cancel(self)
    }
}
trait Backend: Send + Sync + 'static {
    fn load(
        &self,
        paths: &LauncherPaths,
        key: &InstallationKey,
    ) -> Result<Option<InstallationRecord>, String>;
    fn start(
        &self,
        paths: LauncherPaths,
        key: &InstallationKey,
    ) -> Result<Box<dyn RunningInstallation>, String>;
}
struct OfficialBackend;
impl Backend for OfficialBackend {
    fn load(
        &self,
        paths: &LauncherPaths,
        key: &InstallationKey,
    ) -> Result<Option<InstallationRecord>, String> {
        installer::load_installation_record(paths, &key.instance_id, &key.version_id)
    }
    fn start(
        &self,
        paths: LauncherPaths,
        key: &InstallationKey,
    ) -> Result<Box<dyn RunningInstallation>, String> {
        Ok(Box::new(installer::request_installation(
            paths,
            key.instance_id.clone(),
        )?))
    }
}
struct Entry {
    progress: InstallationProgress,
    task: Option<Box<dyn RunningInstallation>>,
    checking: bool,
    cancelling: bool,
    attempted: bool,
    token: u64,
}
struct Loaded {
    key: InstallationKey,
    token: u64,
    result: Result<Option<InstallationRecord>, String>,
}
pub struct InstallationManager {
    paths: Option<LauncherPaths>,
    backend: Arc<dyn Backend>,
    entries: BTreeMap<InstallationKey, Entry>,
    sender: Sender<Loaded>,
    receiver: Receiver<Loaded>,
    next_token: u64,
}
impl InstallationManager {
    pub fn new(paths: Option<LauncherPaths>) -> Self {
        Self::with_backend(paths, Arc::new(OfficialBackend))
    }
    fn with_backend(paths: Option<LauncherPaths>, backend: Arc<dyn Backend>) -> Self {
        let (sender, receiver) = mpsc::channel();
        Self {
            paths,
            backend,
            entries: BTreeMap::new(),
            sender,
            receiver,
            next_token: 0,
        }
    }
    /// Call after application-model changes. Resolving keys and spawning receipt
    /// checks is cheap; no directory scans, JSON reads or downloads occur here.
    pub fn sync_instances(&mut self, instances: &[Instance]) {
        let current = instances
            .iter()
            .map(InstallationKey::of)
            .collect::<HashSet<_>>();
        self.entries
            .retain(|key, entry| current.contains(key) || entry.task.is_some());
        let mut pending = Vec::new();
        for key in current {
            if self.entries.contains_key(&key) {
                continue;
            }
            self.next_token += 1;
            let token = self.next_token;
            self.entries.insert(
                key.clone(),
                Entry {
                    progress: initial(&key),
                    task: None,
                    checking: self.paths.is_some(),
                    cancelling: false,
                    attempted: false,
                    token,
                },
            );
            if self.paths.is_some() {
                pending.push((key, token));
            }
        }
        if pending.is_empty() {
            return;
        }
        let paths = self.paths.clone().unwrap();
        let backend = self.backend.clone();
        let sender = self.sender.clone();
        let failure_keys = pending.clone();
        if let Err(error) = std::thread::Builder::new()
            .name("chunk-installation-status".into())
            .spawn(move || {
                for (key, token) in pending {
                    let result = backend.load(&paths, &key);
                    if sender.send(Loaded { key, token, result }).is_err() {
                        break;
                    }
                }
            })
        {
            for (key, _) in failure_keys {
                self.report_start_error(
                    &key,
                    format!("Could not check installation status: {error}"),
                );
            }
        }
    }
    pub fn poll(&mut self) {
        while let Ok(loaded) = self.receiver.try_recv() {
            let Some(entry) = self.entries.get_mut(&loaded.key) else {
                continue;
            };
            if entry.token != loaded.token || !entry.checking || entry.attempted {
                continue;
            }
            entry.checking = false;
            match loaded.result {
                Ok(None) => {}
                Ok(Some(record)) => {
                    entry.progress.state = record.state;
                    entry.progress.error = record.error;
                    if !matches!(
                        record.state,
                        InstallationState::Completed
                            | InstallationState::Failed
                            | InstallationState::Cancelled
                            | InstallationState::NotInstalled
                    ) {
                        entry.progress.state = InstallationState::Cancelled;
                        entry.progress.error=Some(InstallationError{stage:record.state,message:"A previous installation was interrupted. Retry to reuse verified files.".into()});
                    }
                }
                Err(message) => set_error(
                    entry,
                    format!("Could not read installation status: {message}"),
                ),
            }
        }
        for entry in self.entries.values_mut() {
            let Some(task) = entry.task.as_mut() else {
                continue;
            };
            entry.progress = task.progress();
            if let Some(result) = task.poll() {
                entry.progress = task.progress();
                if let Err(error) = result {
                    // The coordinator publishes the canonical terminal state and stage error.
                    entry.progress.error = Some(error);
                    if entry.progress.state != InstallationState::Cancelled {
                        entry.progress.state = InstallationState::Failed;
                    }
                }
                entry.task = None;
                entry.cancelling = false;
            }
        }
    }
    pub fn view(&self, instance: &Instance) -> InstallationView {
        let key = InstallationKey::of(instance);
        let entry = self.entries.get(&key);
        let active = entry.is_some_and(|e| e.task.is_some());
        let blocked = if !instance.loader.eq_ignore_ascii_case("vanilla") {
            Some(format!(
                "{} installation is not supported. Only Vanilla instances can be installed.",
                instance.loader
            ))
        } else if self.paths.is_none() {
            Some("Instance storage is unavailable.".into())
        } else if self.entries.iter().any(|(other, e)| {
            other.instance_id == key.instance_id && other != &key && e.task.is_some()
        }) {
            Some("Another version of this instance is still installing. Cancel it in Download Queue and wait before retrying.".into())
        } else {
            None
        };
        InstallationView {
            key: key.clone(),
            progress: entry.map_or_else(|| initial(&key), |e| e.progress.clone()),
            checking: entry.is_none_or(|e| e.checking),
            active,
            cancelling: entry.is_some_and(|e| e.cancelling),
            blocked,
        }
    }
    pub fn execute(&mut self, command: Command, instances: &[Instance]) -> Result<(), String> {
        match command.action {
            Action::Cancel => {
                self.cancel(&command.key);
                Ok(())
            }
            Action::Start => {
                let instance = instances
                    .iter()
                    .find(|i| InstallationKey::of(i) == command.key)
                    .ok_or("Instance selection changed; choose the instance and try again")?;
                self.start(instance)
            }
        }
    }
    pub fn start(&mut self, instance: &Instance) -> Result<(), String> {
        let view = self.view(instance);
        if let Some(reason) = &view.blocked {
            return Err(reason.clone());
        }
        if view.action() != Some(Action::Start) {
            return Err("This instance is already installed, installing, or still checking its saved status.".into());
        }
        let paths = self
            .paths
            .clone()
            .ok_or("Instance storage is unavailable")?;
        let task = self.backend.start(paths, &view.key);
        let entry = self
            .entries
            .get_mut(&view.key)
            .ok_or("Instance status is unavailable")?;
        entry.attempted = true;
        entry.cancelling = false;
        match task {
            Ok(task) => {
                entry.progress = initial(&view.key);
                entry.progress.state = InstallationState::Preparing;
                entry.task = Some(task);
                Ok(())
            }
            Err(error) => {
                set_error(entry, error.clone());
                Err(error)
            }
        }
    }
    pub fn cancel(&mut self, key: &InstallationKey) {
        if let Some(entry) = self.entries.get_mut(key) {
            if let Some(task) = &entry.task {
                entry.cancelling |= task.cancel();
            }
        }
    }
    pub fn report_start_error(&mut self, key: &InstallationKey, message: String) {
        if let Some(entry) = self.entries.get_mut(key) {
            if entry.task.is_none() {
                entry.checking = false;
                entry.attempted = true;
                set_error(entry, message);
            }
        }
    }
    pub fn is_active(&self, id: &str) -> bool {
        self.entries
            .iter()
            .any(|(key, e)| key.instance_id == id && e.task.is_some())
    }
    pub fn is_pending(&self) -> bool {
        self.entries
            .values()
            .any(|e| e.task.is_some() || e.checking)
    }
    pub fn has_attempts(&self) -> bool {
        self.entries.values().any(|e| e.attempted)
    }
    pub fn queue(&self, instances: &[Instance]) -> Vec<(String, InstallationView)> {
        self.entries
            .iter()
            .filter(|(_, e)| e.attempted || e.task.is_some())
            .map(|(key, e)| {
                let instance = instances.iter().find(|i| i.id == key.instance_id);
                let name = instance.map_or_else(|| key.instance_id.clone(), |i| i.name.to_string());
                let mut view = instance
                    .map(|i| self.view(i))
                    .unwrap_or_else(|| InstallationView {
                        key: key.clone(),
                        progress: e.progress.clone(),
                        checking: false,
                        active: e.task.is_some(),
                        cancelling: e.cancelling,
                        blocked: None,
                    });
                // An old-version task remains independently addressable after an external edit.
                if view.key != *key {
                    view = InstallationView {
                        key: key.clone(),
                        progress: e.progress.clone(),
                        checking: false,
                        active: e.task.is_some(),
                        cancelling: e.cancelling,
                        blocked: None,
                    };
                }
                (name, view)
            })
            .collect()
    }
}
fn set_error(entry: &mut Entry, message: String) {
    eprintln!("{message}");
    entry.progress.state = InstallationState::Failed;
    entry.progress.error = Some(InstallationError {
        stage: InstallationState::Preparing,
        message,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::minecraft::download::{DownloadPhase, DownloadProgress};
    use eframe::egui;
    use std::{
        fs,
        sync::Mutex,
        thread,
        time::{Duration, Instant},
    };

    struct TaskState {
        progress: InstallationProgress,
        result: Option<Result<(), InstallationError>>,
        cancel_requested: bool,
    }
    struct MockTask(Arc<Mutex<TaskState>>);
    impl RunningInstallation for MockTask {
        fn progress(&self) -> InstallationProgress {
            self.0.lock().unwrap().progress.clone()
        }
        fn poll(&mut self) -> Option<Result<(), InstallationError>> {
            self.0.lock().unwrap().result.take()
        }
        fn cancel(&self) -> bool {
            let mut state = self.0.lock().unwrap();
            if state.cancel_requested {
                false
            } else {
                state.cancel_requested = true;
                true
            }
        }
    }
    type Gate = (Sender<()>, Receiver<()>);
    #[derive(Default)]
    struct MockBackend {
        saved: Mutex<BTreeMap<InstallationKey, Result<Option<InstallationRecord>, String>>>,
        starts: Mutex<Vec<InstallationKey>>,
        tasks: Mutex<BTreeMap<InstallationKey, Arc<Mutex<TaskState>>>>,
        start_error: Mutex<Option<String>>,
        load_gate: Mutex<Option<Gate>>,
        load_threads: Mutex<Vec<thread::ThreadId>>,
    }
    impl Backend for MockBackend {
        fn load(
            &self,
            _: &LauncherPaths,
            key: &InstallationKey,
        ) -> Result<Option<InstallationRecord>, String> {
            self.load_threads
                .lock()
                .unwrap()
                .push(thread::current().id());
            let gate = self.load_gate.lock().unwrap().take();
            if let Some((entered, release)) = gate {
                entered.send(()).unwrap();
                release.recv_timeout(Duration::from_secs(5)).unwrap();
            }
            self.saved
                .lock()
                .unwrap()
                .get(key)
                .cloned()
                .unwrap_or(Ok(None))
        }
        fn start(
            &self,
            _: LauncherPaths,
            key: &InstallationKey,
        ) -> Result<Box<dyn RunningInstallation>, String> {
            self.starts.lock().unwrap().push(key.clone());
            if let Some(error) = self.start_error.lock().unwrap().take() {
                return Err(error);
            }
            let mut progress = initial(key);
            progress.state = InstallationState::Preparing;
            let state = Arc::new(Mutex::new(TaskState {
                progress,
                result: None,
                cancel_requested: false,
            }));
            self.tasks
                .lock()
                .unwrap()
                .insert(key.clone(), state.clone());
            Ok(Box::new(MockTask(state)))
        }
    }
    impl MockBackend {
        fn update(&self, key: &InstallationKey, update: impl FnOnce(&mut InstallationProgress)) {
            let task = self.tasks.lock().unwrap().get(key).unwrap().clone();
            update(&mut task.lock().unwrap().progress);
        }
        fn finish(&self, key: &InstallationKey, state: InstallationState) {
            let task = self.tasks.lock().unwrap().get(key).unwrap().clone();
            let mut task = task.lock().unwrap();
            task.progress.state = state;
            task.result = Some(if state == InstallationState::Completed {
                Ok(())
            } else {
                let error = InstallationError {
                    stage: InstallationState::DownloadingAssets,
                    message: if state == InstallationState::Cancelled {
                        "Cancelled".into()
                    } else {
                        "Mock offline error".into()
                    },
                };
                task.progress.error = Some(error.clone());
                Err(error)
            });
        }
        fn gate(&self) -> (Receiver<()>, Sender<()>) {
            let (entered, wait) = mpsc::channel();
            let (release, receiver) = mpsc::channel();
            *self.load_gate.lock().unwrap() = Some((entered, receiver));
            (wait, release)
        }
    }
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "chunk-installation-ui-test-{}",
                crate::instances::new_id()
            ));
            fs::create_dir(&root).unwrap();
            Self(root)
        }
    }
    use std::path::PathBuf;
    impl Drop for Temp {
        fn drop(&mut self) {
            let root = fs::canonicalize(&self.0).unwrap();
            assert_eq!(
                root.parent(),
                Some(fs::canonicalize(std::env::temp_dir()).unwrap().as_path())
            );
            assert!(
                root.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("chunk-installation-ui-test-")
            );
            fs::remove_dir_all(root).unwrap();
        }
    }
    struct Fixture {
        manager: InstallationManager,
        backend: Arc<MockBackend>,
        instances: Vec<Instance>,
        _temp: Temp,
    }
    fn instance(id: &str) -> Instance {
        let mut instance = crate::instance_creation::test_draft()
            .into_instance()
            .unwrap()
            .0;
        instance.id = id.into();
        instance.name = "Same display name".into();
        instance.loader = "Vanilla".into();
        instance.minecraft = "1.21.8".into();
        instance
    }
    impl Fixture {
        fn new() -> Self {
            let temp = Temp::new();
            let backend = Arc::new(MockBackend::default());
            let manager = InstallationManager::with_backend(
                Some(LauncherPaths::at(temp.0.clone())),
                backend.clone(),
            );
            Self {
                manager,
                backend,
                instances: vec![instance("first-id"), instance("second-id")],
                _temp: temp,
            }
        }
        fn ready(&mut self) {
            self.manager.sync_instances(&self.instances);
            settle(&mut self.manager);
        }
        fn key(&self, index: usize) -> InstallationKey {
            InstallationKey::of(&self.instances[index])
        }
        fn view(&self, index: usize) -> InstallationView {
            self.manager.view(&self.instances[index])
        }
        fn start(&mut self, index: usize) {
            let command = self.view(index).command().unwrap();
            self.manager.execute(command, &self.instances).unwrap();
        }
    }
    fn settle(manager: &mut InstallationManager) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            manager.poll();
            if !manager.entries.values().any(|e| e.checking) {
                return;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(2));
        }
    }
    fn record(key: &InstallationKey, state: InstallationState) -> InstallationRecord {
        InstallationRecord {
            instance_id: key.instance_id.clone(),
            version_id: key.version_id.clone(),
            state,
            error: None,
            native_directory: Some(PathBuf::from("unused-native-path")),
        }
    }

    fn button_frame(
        context: &egui::Context,
        view: &InstallationView,
        events: Vec<egui::Event>,
    ) -> (egui::Response, Option<Command>) {
        let mut rendered = None;
        let mut command = None;
        let mut output = context.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(900.0, 600.0),
                )),
                events,
                ..Default::default()
            },
            |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    let (response, action) =
                        crate::ui::installation_progress::primary_button(ui, view, 240.0);
                    rendered = Some(response);
                    if action.is_some() {
                        command = action;
                    }
                });
            },
        );
        output.textures_delta.clear();
        (rendered.unwrap(), command)
    }
    fn click(view: &InstallationView) -> Option<Command> {
        let context = egui::Context::default();
        let (response, _) = button_frame(&context, view, vec![]);
        let pos = response.rect.center();
        button_frame(
            &context,
            view,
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
        button_frame(
            &context,
            view,
            vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: Default::default(),
            }],
        )
        .1
    }

    #[test]
    fn install_button_starts_selected_stable_id_and_rejects_duplicate_requests() {
        let mut f = Fixture::new();
        f.ready();
        let selected = 1;
        let view = f.view(selected);
        assert_eq!(view.button_label(), "Install");
        assert!(!view.launch_enabled());
        let command = click(&view).expect("Install click must return an installation command");
        assert_eq!(command.key, f.key(selected));
        f.manager.execute(command.clone(), &f.instances).unwrap();
        assert_eq!(*f.backend.starts.lock().unwrap(), vec![f.key(selected)]);
        assert!(f.manager.execute(command, &f.instances).is_err());
        assert_eq!(f.backend.starts.lock().unwrap().len(), 1);
        assert!(f.view(selected).active);
        assert_eq!(f.view(selected).button_label(), "Cancel installation");
        assert_eq!(f.view(0).progress.state, InstallationState::NotInstalled);
    }
    #[test]
    fn progress_and_success_are_shared_by_details_list_and_queue_without_launching() {
        let mut f = Fixture::new();
        f.ready();
        f.start(0);
        let key = f.key(0);
        f.backend.update(&key, |p| {
            p.state = InstallationState::DownloadingLibraries;
            p.files_complete = 3;
            p.files_total = Some(10);
            p.downloaded_bytes = 2048;
            p.total_bytes = Some(8192);
            p.current_item = Some("official-library.jar".into());
        });
        f.manager.poll();
        let view = f.view(0);
        assert_eq!(view.label(), "Downloading libraries");
        assert_eq!(view.stage_fraction(), Some(0.3));
        assert_eq!(view.overall_fraction(), None);
        let rows = f.manager.queue(&f.instances);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].1.key, key);
        assert_eq!(rows[0].1.progress.downloaded_bytes, 2048);
        assert_eq!(
            rows[0].1.progress.current_item.as_deref(),
            Some("official-library.jar")
        );
        assert!(!view.launch_enabled());
        // Render the actual panels together with the same manager snapshots.
        let context = egui::Context::default();
        let mut dock = crate::ui::terminal_dock::TerminalDock::default();
        dock.show_queue();
        let mut selected = 0;
        let mut output = context.run_ui(Default::default(), |ui| {
            dock.show(
                ui,
                &f.instances[selected],
                &f.instances[selected].java_settings,
                &rows,
            );
            let launches = crate::launch_manager::LaunchManager::new(None);
            crate::ui::instance_details::show(
                ui,
                &f.instances[selected],
                &view,
                &launches.view(&f.instances[selected], &view),
                true,
            );
            egui::CentralPanel::default().show(ui, |ui| {
                crate::ui::instances::show(ui, &mut selected, &f.instances, &f.manager, &launches);
            });
        });
        output.textures_delta.clear();
        f.backend.finish(&key, InstallationState::Completed);
        f.manager.poll();
        let view = f.view(0);
        assert_eq!(view.label(), "Installed");
        assert_eq!(view.overall_fraction(), Some(1.0));
        assert!(!view.active);
        assert_eq!(view.action(), None);
        assert!(!view.launch_enabled());
        assert!(click(&view).is_none());
        assert!(f.manager.start(&f.instances[0]).is_err());
        assert_eq!(f.backend.starts.lock().unwrap().len(), 1);
    }
    #[test]
    fn cancel_button_waits_for_backend_cleanup_before_enabling_retry() {
        let mut f = Fixture::new();
        f.ready();
        f.start(0);
        let key = f.key(0);
        let command = click(&f.view(0)).unwrap();
        assert_eq!(command.action, Action::Cancel);
        f.manager.execute(command, &f.instances).unwrap();
        assert!(f.view(0).cancelling);
        assert_eq!(f.view(0).label(), "Cancelling");
        assert!(f.view(0).active);
        assert_eq!(f.view(0).action(), None);
        assert!(f.manager.start(&f.instances[0]).is_err());
        assert!(
            f.backend.tasks.lock().unwrap()[&key]
                .lock()
                .unwrap()
                .cancel_requested
        );
        f.backend.finish(&key, InstallationState::Cancelled);
        f.manager.poll();
        let view = f.view(0);
        assert_eq!(view.label(), "Installation cancelled");
        assert!(!view.active);
        assert_eq!(view.button_label(), "Retry installation");
        let retry = click(&view).unwrap();
        f.manager.execute(retry, &f.instances).unwrap();
        assert_eq!(f.backend.starts.lock().unwrap().len(), 2);
        assert!(f.view(0).progress.error.is_none());
    }
    #[test]
    fn failures_show_the_original_stage_and_retry_uses_the_same_backend() {
        let mut f = Fixture::new();
        f.ready();
        f.start(0);
        let key = f.key(0);
        f.backend.finish(&key, InstallationState::Failed);
        f.manager.poll();
        let view = f.view(0);
        assert_eq!(view.label(), "Installation failed");
        assert_eq!(
            view.progress.error.as_ref().unwrap().stage,
            InstallationState::DownloadingAssets
        );
        assert!(
            view.progress
                .error
                .as_ref()
                .unwrap()
                .message
                .contains("offline")
        );
        assert_eq!(view.action(), Some(Action::Start));
        f.start(0);
        assert_eq!(
            f.backend.starts.lock().unwrap().as_slice(),
            &[key.clone(), key.clone()]
        );
        assert!(f.view(0).progress.error.is_none());
        f.backend.finish(&key, InstallationState::Completed);
        f.manager.poll();
        assert_eq!(f.view(0).label(), "Installed");
    }
    #[test]
    fn switching_and_reordering_instances_do_not_redirect_progress_or_cancel() {
        let mut f = Fixture::new();
        f.ready();
        f.start(0);
        let key = f.key(0);
        f.instances.swap(0, 1);
        f.manager.sync_instances(&f.instances);
        f.backend
            .update(&key, |p| p.state = InstallationState::ExtractingNatives);
        f.manager.poll();
        assert_eq!(f.view(0).progress.state, InstallationState::NotInstalled);
        assert_eq!(f.view(1).label(), "Extracting natives");
        assert_eq!(f.manager.queue(&f.instances)[0].1.key, key);
        let command = f.manager.queue(&f.instances)[0].1.command().unwrap();
        f.manager.execute(command, &f.instances).unwrap();
        assert!(f.view(1).cancelling);
        assert!(!f.view(0).cancelling);
        f.backend.finish(&key, InstallationState::Cancelled);
        f.manager.poll();
        assert_eq!(f.view(1).progress.state, InstallationState::Cancelled);
        assert_eq!(f.view(0).progress.state, InstallationState::NotInstalled);
    }
    #[test]
    fn completed_receipts_are_restored_as_installed_and_never_automatically_reinstalled() {
        let mut f = Fixture::new();
        let key = f.key(0);
        f.backend.saved.lock().unwrap().insert(
            key.clone(),
            Ok(Some(record(&key, InstallationState::Completed))),
        );
        f.ready();
        assert_eq!(f.view(0).label(), "Installed");
        assert_eq!(f.view(0).action(), None);
        assert!(f.backend.starts.lock().unwrap().is_empty());
        assert_eq!(f.view(1).action(), Some(Action::Start));
        for _ in 0..3 {
            f.manager.sync_instances(&f.instances);
            f.manager.poll();
        }
        assert!(f.backend.starts.lock().unwrap().is_empty());
    }
    #[test]
    fn interrupted_or_unreadable_receipts_offer_retry_instead_of_sticking_as_active() {
        let mut f = Fixture::new();
        let first = f.key(0);
        let second = f.key(1);
        f.backend.saved.lock().unwrap().insert(
            first.clone(),
            Ok(Some(record(&first, InstallationState::Preparing))),
        );
        f.backend
            .saved
            .lock()
            .unwrap()
            .insert(second, Err("malformed JSON".into()));
        f.ready();
        assert_eq!(f.view(0).progress.state, InstallationState::Cancelled);
        assert!(
            f.view(0)
                .progress
                .error
                .as_ref()
                .unwrap()
                .message
                .contains("interrupted")
        );
        assert_eq!(f.view(0).action(), Some(Action::Start));
        assert_eq!(f.view(1).progress.state, InstallationState::Failed);
        assert!(
            f.view(1)
                .progress
                .error
                .as_ref()
                .unwrap()
                .message
                .contains("malformed")
        );
        f.start(1);
        assert!(f.view(1).active);
    }
    #[test]
    fn unsupported_loaders_and_unavailable_storage_cannot_start_vanilla_tasks() {
        let mut f = Fixture::new();
        f.ready();
        for loader in ["Fabric", "Forge", "Quilt", "NeoForge"] {
            f.instances[0].loader = loader.into();
            assert_eq!(f.view(0).action(), None);
            assert!(click(&f.view(0)).is_none());
            assert!(
                f.manager
                    .start(&f.instances[0])
                    .unwrap_err()
                    .contains("Only Vanilla")
            );
        }
        assert!(f.backend.starts.lock().unwrap().is_empty());
        let mut manager = InstallationManager::with_backend(None, f.backend.clone());
        manager.sync_instances(&f.instances);
        assert_eq!(manager.view(&f.instances[1]).action(), None);
        assert!(
            manager
                .start(&f.instances[1])
                .unwrap_err()
                .contains("storage")
        );
    }
    #[test]
    fn status_loading_does_not_block_rendering_and_stale_responses_cannot_overwrite_new_state() {
        let mut f = Fixture::new();
        f.ready();
        let key = f.key(0);
        let old_token = f.manager.entries[&key].token;
        f.manager.sync_instances(&[]);
        let (entered, release) = f.backend.gate();
        f.manager.sync_instances(&f.instances[..1]);
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        let view = f.view(0);
        assert!(view.checking);
        assert_eq!(view.action(), None);
        assert!(
            !button_frame(&egui::Context::default(), &view, vec![])
                .0
                .enabled()
        );
        f.manager
            .sender
            .send(Loaded {
                key: key.clone(),
                token: old_token,
                result: Ok(Some(record(&key, InstallationState::Completed))),
            })
            .unwrap();
        f.manager.poll();
        assert!(f.view(0).checking);
        assert_eq!(f.view(0).progress.state, InstallationState::NotInstalled);
        release.send(()).unwrap();
        settle(&mut f.manager);
        assert_eq!(f.view(0).action(), Some(Action::Start));
        assert!(
            f.backend
                .load_threads
                .lock()
                .unwrap()
                .iter()
                .all(|id| *id != thread::current().id())
        );
    }
    #[test]
    fn a_changed_version_cannot_inherit_an_old_versions_progress_or_completion() {
        let mut f = Fixture::new();
        f.ready();
        f.start(0);
        let old = f.key(0);
        f.instances[0].minecraft = "1.21.7".into();
        f.manager.sync_instances(&f.instances);
        settle(&mut f.manager);
        assert_ne!(f.view(0).key, old);
        assert_eq!(f.view(0).action(), None);
        assert_eq!(f.view(0).progress.state, InstallationState::NotInstalled);
        let queued = f.manager.queue(&f.instances);
        assert_eq!(queued[0].1.key, old);
        assert_eq!(queued[0].1.action(), Some(Action::Cancel));
        f.backend.finish(&old, InstallationState::Completed);
        f.manager.poll();
        f.manager.sync_instances(&f.instances);
        assert_eq!(f.view(0).action(), Some(Action::Start));
        assert_eq!(f.view(0).progress.state, InstallationState::NotInstalled);
    }
    #[test]
    fn backend_start_and_save_errors_are_visible_and_retryable() {
        let mut f = Fixture::new();
        f.ready();
        *f.backend.start_error.lock().unwrap() = Some("worker unavailable".into());
        assert!(f.manager.start(&f.instances[0]).is_err());
        assert_eq!(f.view(0).progress.state, InstallationState::Failed);
        assert!(
            f.view(0)
                .progress
                .error
                .as_ref()
                .unwrap()
                .message
                .contains("worker unavailable")
        );
        f.manager
            .report_start_error(&f.key(0), "Could not save instance metadata".into());
        assert!(
            f.view(0)
                .progress
                .error
                .as_ref()
                .unwrap()
                .message
                .contains("save")
        );
        assert_eq!(f.view(0).action(), Some(Action::Start));
        f.start(0);
        assert!(f.view(0).active);
    }
    #[test]
    fn progress_is_per_stage_and_unknown_work_never_becomes_a_fake_overall_percentage() {
        let mut f = Fixture::new();
        f.ready();
        f.start(0);
        let key = f.key(0);
        f.backend.update(&key, |p| {
            p.state = InstallationState::DownloadingClient;
            p.current_download = Some(DownloadProgress {
                phase: DownloadPhase::Downloading,
                downloaded_bytes: 25,
                total_bytes: Some(100),
            });
        });
        f.manager.poll();
        assert_eq!(f.view(0).stage_fraction(), Some(0.25));
        assert_eq!(f.view(0).overall_fraction(), None);
        for stage in [
            InstallationState::Preparing,
            InstallationState::ExtractingNatives,
            InstallationState::Verifying,
        ] {
            f.backend.update(&key, |p| {
                p.state = stage;
                p.files_complete = 10;
                p.files_total = Some(10);
            });
            f.manager.poll();
            assert_eq!(f.view(0).stage_fraction(), None);
            assert_eq!(f.view(0).overall_fraction(), None);
            assert!(!f.view(0).launch_enabled());
        }
    }
}
