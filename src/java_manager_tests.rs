use super::*;
use crate::{
    java_memory::JavaMemorySettings,
    minecraft::{
        java::{DetectionSource, JavaArchitecture},
        java_install::{TemurinPackage, TemurinRelease},
        version_manifest::ManifestSource,
    },
};
use eframe::egui;
use std::{
    fs,
    sync::{Mutex, atomic::AtomicUsize},
};

struct State<T> {
    result: Option<Result<T, String>>,
    progress: Option<RuntimeProgress>,
    cancelled: bool,
}
struct FakeJob<T>(Arc<Mutex<State<T>>>);
impl<T: Send> Job<T> for FakeJob<T> {
    fn poll(&mut self) -> Option<Result<T, String>> {
        self.0.lock().unwrap().result.take()
    }
    fn progress(&self) -> Option<RuntimeProgress> {
        self.0.lock().unwrap().progress.clone()
    }
    fn cancel(&self) -> bool {
        let mut state = self.0.lock().unwrap();
        if state.cancelled {
            false
        } else {
            state.cancelled = true;
            true
        }
    }
}
fn job<T: Send + 'static>(
    result: Option<Result<T, String>>,
    progress: Option<RuntimeProgress>,
) -> (Box<dyn Job<T>>, Arc<Mutex<State<T>>>) {
    let state = Arc::new(Mutex::new(State {
        result,
        progress,
        cancelled: false,
    }));
    (Box::new(FakeJob(state.clone())), state)
}
fn progress(phase: Phase) -> RuntimeProgress {
    RuntimeProgress {
        phase,
        download: crate::minecraft::download::DownloadProgress {
            phase: crate::minecraft::download::DownloadPhase::Downloading,
            downloaded_bytes: 25,
            total_bytes: Some(100),
        },
        extracted_files: 12,
        extracted_bytes: 256,
        error: None,
    }
}
#[derive(Default)]
struct Mock {
    runtimes: Mutex<Vec<RuntimeInfo>>,
    managed: Mutex<Vec<ManagedRuntime>>,
    refreshes: AtomicUsize,
    hold_refresh: AtomicBool,
    refresh_jobs: Mutex<Vec<(Vec<Reference>, Arc<Mutex<State<Catalog>>>)>>,
    refresh_error: Mutex<Option<String>>,
    metadata: Mutex<BTreeMap<String, Arc<Mutex<State<MetadataResult>>>>>,
    majors: Mutex<BTreeMap<String, u32>>,
    installs: Mutex<Vec<(u32, Arc<Mutex<State<java_install::InstallResult>>>)>>,
    removes: Mutex<Vec<(String, Vec<Reference>, Arc<Mutex<State<()>>>)>>,
    probes: Mutex<Vec<(PathBuf, Arc<Mutex<State<RuntimeInfo>>>)>>,
}
impl Mock {
    fn catalog(&self, selected: &[Reference]) -> Catalog {
        let managed = self.managed.lock().unwrap().clone();
        let mut identities = selected
            .iter()
            .map(|r| (key(&r.path), canonical_key(&r.path)))
            .collect::<BTreeMap<_, _>>();
        for m in &managed {
            identities.insert(key(&m.root), canonical_key(&m.root));
        }
        Catalog {
            runtimes: Some(self.runtimes.lock().unwrap().clone()),
            managed: Some(managed),
            identities,
            warnings: Vec::new(),
            error: None,
        }
    }
    fn complete_refresh(&self, index: usize) {
        let jobs = self.refresh_jobs.lock().unwrap();
        let (selected, state) = &jobs[index];
        state.lock().unwrap().result = Some(Ok(self.catalog(selected)));
    }
    fn finish_install(&self, result: Result<java_install::InstallResult, String>, phase: Phase) {
        let jobs = self.installs.lock().unwrap();
        let state = &jobs.last().unwrap().1;
        let mut state = state.lock().unwrap();
        state.progress = Some(progress(phase));
        state.result = Some(result);
    }
}
impl Backend for Mock {
    fn refresh(
        &self,
        _: LauncherPaths,
        selected: Vec<Reference>,
        _: Vec<PathBuf>,
    ) -> Result<Box<dyn Job<Catalog>>, String> {
        self.refreshes.fetch_add(1, Ordering::SeqCst);
        let result = if self.hold_refresh.load(Ordering::SeqCst) {
            None
        } else {
            Some(match self.refresh_error.lock().unwrap().take() {
                Some(error) => Err(error),
                None => Ok(self.catalog(&selected)),
            })
        };
        let (job, state) = job(result, None);
        self.refresh_jobs.lock().unwrap().push((selected, state));
        Ok(job)
    }
    fn requirements(
        &self,
        _: LauncherPaths,
        version: &str,
        _: &VersionCatalog,
    ) -> Result<Box<dyn Job<MetadataResult>>, String> {
        let major = self
            .majors
            .lock()
            .unwrap()
            .get(version)
            .copied()
            .unwrap_or(21);
        let mut metadata = crate::minecraft::version_metadata::parse_metadata(
            include_bytes!("minecraft/fixtures/version_metadata_modern.json"),
            "1.21.8",
        )
        .unwrap();
        metadata.id = version.into();
        metadata.java_version.as_mut().unwrap().major_version = major;
        let (job, state) = job(
            Some(Ok(MetadataResult {
                metadata,
                source: ManifestSource::Cache,
                warning: None,
            })),
            None,
        );
        self.metadata.lock().unwrap().insert(version.into(), state);
        Ok(job)
    }
    fn install(
        &self,
        _: LauncherPaths,
        major: u32,
    ) -> Result<Box<dyn Job<java_install::InstallResult>>, String> {
        let (job, state) = job(None, Some(progress(Phase::Resolving)));
        self.installs.lock().unwrap().push((major, state));
        Ok(job)
    }
    fn remove(
        &self,
        _: LauncherPaths,
        id: &str,
        selected: Vec<Reference>,
    ) -> Result<Box<dyn Job<()>>, String> {
        let (job, state) = job(None, None);
        self.removes
            .lock()
            .unwrap()
            .push((id.into(), selected, state));
        Ok(job)
    }
    fn probe(&self, path: PathBuf) -> Result<Box<dyn Job<RuntimeInfo>>, String> {
        let (job, state) = job(None, None);
        self.probes.lock().unwrap().push((path, state));
        Ok(job)
    }
}
struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "chunk-java-settings-test-{}",
            crate::instances::new_id()
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
    fn paths(&self) -> LauncherPaths {
        LauncherPaths::at(self.0.join("Chunk"))
    }
}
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
                .starts_with("chunk-java-settings-test-")
        );
        fs::remove_dir_all(root).unwrap();
    }
}
fn runtime(path: PathBuf, major: u32) -> RuntimeInfo {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(&path, b"mock executable, never run").unwrap();
    RuntimeInfo {
        executable: path.clone(),
        probe_executable: path.clone(),
        aliases: vec![path],
        version: Some(java::parse_java_version(&format!("{major}.0.5")).unwrap()),
        vendor: Some("Actual Test Vendor".into()),
        architecture: JavaArchitecture::parse(std::env::consts::ARCH),
        usable: true,
        sources: vec![DetectionSource::Explicit],
        error: None,
    }
}
fn instance(id: &str) -> Instance {
    let mut i = crate::instance_creation::test_draft()
        .into_instance()
        .unwrap()
        .0;
    i.id = id.into();
    i.name = format!("Instance {id}").into();
    i.minecraft = "1.21.8".into();
    i.java_settings = JavaMemorySettings::default();
    i
}
struct Fixture {
    manager: JavaManager,
    backend: Arc<Mock>,
    instances: Vec<Instance>,
    temp: Temp,
}
impl Fixture {
    fn new() -> Self {
        let temp = Temp::new();
        let backend = Arc::new(Mock::default());
        let a = runtime(temp.0.join("external-21/bin/java"), 21);
        let b = runtime(temp.0.join("external-17/bin/java"), 17);
        *backend.runtimes.lock().unwrap() = vec![a, b];
        let manager = JavaManager::with_backend(Some(temp.paths()), backend.clone());
        Self {
            manager,
            backend,
            instances: vec![instance("first"), instance("second")],
            temp,
        }
    }
    fn ready(&mut self) {
        self.manager.ensure_loaded(&self.instances);
        self.manager
            .ensure_requirements("1.21.8", &VersionCatalog::default());
        self.manager.poll(&self.instances);
    }
    fn external(&self, index: usize) -> PathBuf {
        self.backend.runtimes.lock().unwrap()[index]
            .executable
            .clone()
    }
    fn select(&mut self, index: usize, path: &Path) {
        self.manager
            .select(&self.instances[index].id.clone(), path, &mut self.instances)
            .unwrap();
        self.manager.sync_instances(&self.instances);
        self.manager.poll(&self.instances);
    }
    fn managed(&self) -> ManagedRuntime {
        let root = self
            .temp
            .paths()
            .managed_java("temurin-21-fixture")
            .unwrap();
        let mut runtime = runtime(root.join("payload/jdk/bin/java"), 21);
        runtime.sources = vec![DetectionSource::ChunkManaged];
        let request = RuntimeRequest::host(21).unwrap();
        ManagedRuntime{id:"temurin-21-fixture".into(),root,release:TemurinRelease{request,release_name:"jdk-21.0.5+11".into(),java_version:"21.0.5+11".into(),package:TemurinPackage{name:"test.zip".into(),link:"https://github.com/adoptium/temurin21-binaries/releases/download/test/test.zip".into(),checksum:"0".repeat(64),size:1}},runtime}
    }
    fn add_managed(&mut self) -> ManagedRuntime {
        let managed = self.managed();
        self.backend.managed.lock().unwrap().push(managed.clone());
        self.backend
            .runtimes
            .lock()
            .unwrap()
            .push(managed.runtime.clone());
        self.manager.refresh(&self.instances);
        self.manager.poll(&self.instances);
        managed
    }
}
fn render(
    f: &Fixture,
    index: usize,
    state: &mut crate::ui::java_memory::PageState,
    events: Vec<egui::Event>,
    context: &egui::Context,
) -> (Option<Command>, Vec<(String, egui::Pos2)>) {
    let mut command = None;
    let mut settings = f.instances[index].java_settings.clone();
    let reasons = f.manager.removal_reasons(&f.instances);
    let mut output = context.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1100.0, 1700.0),
            )),
            events,
            ..Default::default()
        },
        |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                ui.set_max_width(580.0);
                if let Some(action) = crate::ui::java_memory::show(
                    ui,
                    &mut settings,
                    &f.instances[index],
                    &f.manager,
                    &reasons,
                    state,
                ) {
                    command = Some(action);
                }
            });
        },
    );
    fn collect(shape: &egui::Shape, found: &mut Vec<(String, egui::Pos2)>) {
        match shape {
            egui::Shape::Text(t) => found.push((
                t.galley.job.text.clone(),
                t.pos + t.galley.rect.center().to_vec2(),
            )),
            egui::Shape::Vec(shapes) => {
                for shape in shapes {
                    collect(shape, found);
                }
            }
            _ => {}
        }
    }
    let mut text = Vec::new();
    for shape in &output.shapes {
        collect(&shape.shape, &mut text);
    }
    output.textures_delta.clear();
    assert_eq!(settings, f.instances[index].java_settings);
    (command, text)
}
fn click_label(
    f: &Fixture,
    index: usize,
    state: &mut crate::ui::java_memory::PageState,
    label: &str,
    context: &egui::Context,
) -> Option<Command> {
    let (_, text) = render(f, index, state, vec![], context);
    let pos = text
        .iter()
        .rev()
        .find(|(text, _)| text == label)
        .unwrap_or_else(|| panic!("No rendered button {label:?}; found {text:?}"))
        .1;
    render(
        f,
        index,
        state,
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Default::default(),
            },
        ],
        context,
    );
    render(
        f,
        index,
        state,
        vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        }],
        context,
    )
    .0
}

#[test]
fn discovery_display_refresh_and_requirements_use_real_runtime_facts() {
    let mut f = Fixture::new();
    f.ready();
    let path = f.external(0);
    f.select(0, &path);
    let mut state = Default::default();
    let context = egui::Context::default();
    let (_, text) = render(&f, 0, &mut state, vec![], &context);
    let text = text
        .into_iter()
        .map(|(text, _)| text)
        .collect::<Vec<_>>()
        .join("\n");
    for expected in [
        "21.0.5",
        "Actual Test Vendor",
        "External",
        "Compatible with the selected Minecraft version",
        path.to_str().unwrap(),
    ] {
        assert!(text.contains(expected), "{expected}: {text}");
    }
    assert!(matches!(
        click_label(&f, 0, &mut state, "Detect / Refresh", &context),
        Some(Command::Refresh)
    ));
    let before = f.backend.refreshes.load(Ordering::SeqCst);
    f.manager.refresh(&f.instances);
    f.manager.refresh(&f.instances);
    assert_eq!(f.backend.refreshes.load(Ordering::SeqCst), before + 1);
    f.manager.poll(&f.instances);
    assert_eq!(
        f.instances[0].java_settings.selected_executable(),
        Some(path)
    );
}
#[test]
fn selection_paths_persist_across_storage_restart_independently_per_instance() {
    let mut f = Fixture::new();
    f.ready();
    let first = f.external(0);
    let second = f.external(1);
    f.select(0, &first);
    f.select(1, &second);
    f.instances[0].java_settings.memory_mb = 8192;
    let mut storage = crate::storage::instances::InstanceStorage::at(
        f.temp.paths().application_data().to_path_buf(),
    );
    storage.save(&f.instances, Some("second")).unwrap();
    drop(storage);
    let mut reopened = crate::storage::instances::InstanceStorage::at(
        f.temp.paths().application_data().to_path_buf(),
    );
    let saved = reopened.load().unwrap();
    assert_eq!(
        saved.instances[0].java_settings.selected_executable(),
        Some(first)
    );
    assert_eq!(
        saved.instances[1].java_settings.selected_executable(),
        Some(second)
    );
    assert_eq!(saved.instances[0].java_settings.memory_mb, 8192);
    assert_eq!(saved.selected_instance_id.as_deref(), Some("second"));
    let mut manager = JavaManager::with_backend(Some(f.temp.paths()), f.backend.clone());
    manager.ensure_loaded(&saved.instances);
    manager.poll(&saved.instances);
    for i in &saved.instances {
        assert!(
            manager
                .runtime_for(&i.java_settings.selected_executable().unwrap())
                .is_some()
        );
        assert_eq!(i.java_settings.runtime_index, None);
    }
}
#[test]
fn legacy_settings_are_read_without_rewriting_and_new_defaults_do_not_select_mock_java() {
    let json = r#"{"memory_mb":6144,"runtime_index":1}"#;
    let legacy: JavaMemorySettings = serde_json::from_str(json).unwrap();
    assert_eq!(
        legacy.selected_executable(),
        Some(PathBuf::from(crate::java_memory::LEGACY_RUNTIME_PATHS[1]))
    );
    let serialized = serde_json::to_value(&legacy).unwrap();
    assert!(serialized.get("executable_path").is_none());
    assert_eq!(serialized["runtime_index"], 1);
    let unknown: JavaMemorySettings =
        serde_json::from_str(r#"{"memory_mb":4096,"runtime_index":999}"#).unwrap();
    assert_eq!(unknown.runtime_index, Some(999));
    assert!(unknown.selected_executable().is_none());
    assert!(
        JavaMemorySettings::default()
            .selected_executable()
            .is_none()
    );
}
#[test]
fn incompatible_selection_is_allowed_warned_and_never_automatically_replaced() {
    let mut f = Fixture::new();
    f.ready();
    let path = f.external(1);
    f.select(0, &path);
    let runtime = f.manager.runtime_for(&path).unwrap();
    assert!(
        matches!(f.manager.compatibility(runtime,"1.21.8"),Compatibility::Warning(message)if message.contains("Java 21"))
    );
    f.manager.refresh(&f.instances);
    f.manager.poll(&f.instances);
    assert_eq!(
        f.instances[0].java_settings.selected_executable(),
        Some(path)
    );
    let mut state = Default::default();
    let (_, text) = render(&f, 0, &mut state, vec![], &egui::Context::default());
    assert!(
        text.iter()
            .any(|(text, _)| text.contains("requires Java 21"))
    );
}
#[test]
fn missing_or_removed_runtimes_keep_the_saved_selection_and_show_a_warning() {
    let mut f = Fixture::new();
    f.ready();
    let path = f.external(0);
    f.select(0, &path);
    f.backend.runtimes.lock().unwrap().clear();
    f.manager.refresh(&f.instances);
    f.manager.poll(&f.instances);
    assert_eq!(
        f.instances[0].java_settings.selected_executable(),
        Some(path.clone())
    );
    assert!(f.manager.runtime_for(&path).is_none());
    let (_, text) = render(
        &f,
        0,
        &mut Default::default(),
        vec![],
        &egui::Context::default(),
    );
    assert!(
        text.iter()
            .any(|(text, _)| text.contains("missing or unavailable"))
    );
}
#[test]
fn requirements_are_keyed_by_minecraft_version_and_retry_after_failure() {
    let mut f = Fixture::new();
    f.ready();
    f.backend.majors.lock().unwrap().insert("1.20.1".into(), 17);
    f.instances[1].minecraft = "1.20.1".into();
    f.manager
        .ensure_requirements("1.20.1", &VersionCatalog::default());
    f.manager.poll(&f.instances);
    assert_eq!(f.manager.required_major("1.21.8"), Some(21));
    assert_eq!(f.manager.required_major("1.20.1"), Some(17));
    let path = f.external(1);
    let runtime = f.manager.runtime_for(&path).unwrap();
    assert_eq!(
        f.manager.compatibility(runtime, "1.20.1"),
        Compatibility::Compatible
    );
    assert!(matches!(
        f.manager.compatibility(runtime, "1.21.8"),
        Compatibility::Warning(_)
    ));
    f.manager.retry_requirements("1.20.1");
    f.manager
        .ensure_requirements("1.20.1", &VersionCatalog::default());
    f.backend.metadata.lock().unwrap()["1.20.1"]
        .lock()
        .unwrap()
        .result = Some(Err("offline, no cache".into()));
    f.manager.poll(&f.instances);
    assert!(
        matches!(f.manager.requirement_status("1.20.1"),Compatibility::Warning(s)if s.contains("offline"))
    );
    f.manager.retry_requirements("1.20.1");
    f.manager
        .ensure_requirements("1.20.1", &VersionCatalog::default());
    f.manager.poll(&f.instances);
    assert_eq!(f.manager.required_major("1.20.1"), Some(17));
}
#[test]
fn discovery_failures_preserve_old_information_and_refresh_can_retry() {
    let mut f = Fixture::new();
    f.ready();
    let path = f.external(0);
    f.select(0, &path);
    *f.backend.refresh_error.lock().unwrap() = Some("mock discovery error".into());
    f.manager.refresh(&f.instances);
    f.manager.poll(&f.instances);
    assert!(
        f.manager
            .discovery_error
            .as_deref()
            .unwrap()
            .contains("discovery")
    );
    assert!(f.manager.runtime_for(&path).is_some());
    assert_eq!(
        f.instances[0].java_settings.selected_executable(),
        Some(path)
    );
    f.manager.refresh(&f.instances);
    f.manager.poll(&f.instances);
    assert!(f.manager.discovery_error.is_none());
}
#[test]
fn install_progress_cancel_failure_and_retry_are_forwarded_without_selecting_a_runtime() {
    let mut f = Fixture::new();
    f.ready();
    let selected = f.external(1);
    f.select(0, &selected);
    f.manager.install_runtime(21);
    f.manager.install_runtime(21);
    assert_eq!(f.backend.installs.lock().unwrap().len(), 1);
    {
        let tasks = f.backend.installs.lock().unwrap();
        tasks[0].1.lock().unwrap().progress = Some(progress(Phase::Downloading));
    }
    f.manager.poll(&f.instances);
    assert_eq!(
        f.manager
            .install_progress
            .as_ref()
            .unwrap()
            .download
            .downloaded_bytes,
        25
    );
    f.manager.cancel_install();
    assert!(f.manager.cancelling);
    assert!(
        f.backend.installs.lock().unwrap()[0]
            .1
            .lock()
            .unwrap()
            .cancelled
    );
    f.backend
        .finish_install(Err("cancelled".into()), Phase::Cancelled);
    f.manager.poll(&f.instances);
    assert!(!f.manager.install_active());
    assert_eq!(
        f.manager.install_progress.as_ref().unwrap().phase,
        Phase::Cancelled
    );
    f.manager.install_runtime(21);
    f.backend
        .finish_install(Err("SHA-256 verification failed".into()), Phase::Failed);
    f.manager.poll(&f.instances);
    assert!(
        f.manager
            .operation_error
            .as_ref()
            .unwrap()
            .contains("SHA-256")
    );
    assert_eq!(
        f.instances[0].java_settings.selected_executable(),
        Some(selected)
    );
    assert_eq!(f.backend.installs.lock().unwrap().len(), 2);
}
#[test]
fn successful_installation_refreshes_the_list_and_preserves_every_selection() {
    let mut f = Fixture::new();
    f.ready();
    let path = f.external(0);
    f.select(0, &path);
    let before = f.instances.clone();
    f.manager.install_runtime(21);
    let managed = f.managed();
    f.backend
        .runtimes
        .lock()
        .unwrap()
        .push(managed.runtime.clone());
    f.backend.managed.lock().unwrap().push(managed.clone());
    let calls = f.backend.refreshes.load(Ordering::SeqCst);
    f.backend.finish_install(
        Ok(java_install::InstallResult {
            runtime: managed.clone(),
            reused: false,
            archive_reused: Some(false),
        }),
        Phase::Completed,
    );
    f.manager.poll(&f.instances);
    assert!(f.manager.discovery_active());
    f.manager.poll(&f.instances);
    assert!(f.backend.refreshes.load(Ordering::SeqCst) > calls);
    assert!(
        f.manager
            .runtimes
            .iter()
            .any(|r| r.executable == managed.runtime.executable)
    );
    assert_eq!(f.instances, before);
    assert!(f.manager.notice.as_ref().unwrap().contains("Select it"));
}
#[test]
fn managed_removal_is_blocked_for_any_selected_instance_and_never_offered_for_external_java() {
    let mut f = Fixture::new();
    f.ready();
    let managed = f.add_managed();
    f.select(1, &managed.runtime.executable);
    assert_eq!(
        f.manager.selected_by(&managed.id, &f.instances),
        vec!["Instance second"]
    );
    f.manager.remove(&managed.id, &f.instances);
    assert!(f.backend.removes.lock().unwrap().is_empty());
    assert!(
        f.manager
            .operation_error
            .as_ref()
            .unwrap()
            .contains("Select another")
    );
    f.manager.remove("external-java", &f.instances);
    assert!(f.backend.removes.lock().unwrap().is_empty());
    assert!(
        f.manager
            .operation_error
            .as_ref()
            .unwrap()
            .contains("Only registered")
    );
    let other = f.external(0);
    f.select(1, &other);
    assert_eq!(f.manager.removal_blocked(&managed.id, &f.instances), None);
    f.manager.remove(&managed.id, &f.instances);
    assert_eq!(f.backend.removes.lock().unwrap().len(), 1);
    assert!(!f.manager.can_select(&managed.runtime));
    assert!(
        f.manager
            .select("first", &managed.runtime.executable, &mut f.instances)
            .is_err()
    );
    f.backend.managed.lock().unwrap().clear();
    f.backend
        .runtimes
        .lock()
        .unwrap()
        .retain(|r| r.executable != managed.runtime.executable);
    f.backend.removes.lock().unwrap()[0]
        .2
        .lock()
        .unwrap()
        .result = Some(Ok(()));
    f.manager.poll(&f.instances);
    f.manager.poll(&f.instances);
    assert!(f.manager.managed.is_empty());
    assert_eq!(
        f.instances[1].java_settings.selected_executable(),
        Some(other)
    );
}
#[test]
fn removed_executable_paths_still_protect_their_managed_installation() {
    let mut f = Fixture::new();
    f.ready();
    let managed = f.add_managed();
    f.select(1, &managed.runtime.executable);
    fs::remove_file(&managed.runtime.executable).unwrap();
    f.manager.refresh(&f.instances);
    f.manager.poll(&f.instances);
    assert!(
        f.manager
            .removal_blocked(&managed.id, &f.instances)
            .unwrap()
            .contains("Selected by")
    );
    assert_eq!(
        f.manager.selected_by(&managed.id, &f.instances),
        vec!["Instance second"]
    );
}
#[test]
fn removal_failure_is_visible_and_refreshes_without_mutating_selected_paths() {
    let mut f = Fixture::new();
    f.ready();
    let managed = f.add_managed();
    let before = f.instances.clone();
    f.manager.remove(&managed.id, &f.instances);
    f.backend.removes.lock().unwrap()[0]
        .2
        .lock()
        .unwrap()
        .result = Some(Err("permission denied".into()));
    f.manager.poll(&f.instances);
    assert!(
        f.manager
            .operation_error
            .as_ref()
            .unwrap()
            .contains("permission")
    );
    assert!(f.manager.discovery_active());
    f.manager.poll(&f.instances);
    assert_eq!(f.instances, before);
    assert_eq!(f.manager.managed.len(), 1);
}
#[test]
fn external_path_validation_adds_choices_but_never_automatically_selects_them() {
    let mut f = Fixture::new();
    f.ready();
    let original = f.external(0);
    f.select(0, &original);
    let path = f.temp.0.join("custom/runtime/java");
    let found = runtime(path.clone(), 17);
    f.manager.probe_path(path.clone());
    f.backend.runtimes.lock().unwrap().push(found.clone());
    f.backend.probes.lock().unwrap()[0].1.lock().unwrap().result = Some(Ok(found));
    f.manager.poll(&f.instances);
    f.manager.poll(&f.instances);
    assert!(f.manager.runtime_for(&path).is_some());
    assert_eq!(
        f.instances[0].java_settings.selected_executable(),
        Some(original.clone())
    );
    f.manager.probe_path(f.temp.0.join("not-java"));
    f.backend.probes.lock().unwrap()[1].1.lock().unwrap().result =
        Some(Err("missing executable".into()));
    f.manager.poll(&f.instances);
    assert!(
        f.manager
            .operation_error
            .as_ref()
            .unwrap()
            .contains("missing")
    );
    assert_eq!(
        f.instances[0].java_settings.selected_executable(),
        Some(original)
    );
}
#[test]
fn reference_changes_during_discovery_are_queued_and_cannot_enable_unsafe_removal() {
    let mut f = Fixture::new();
    f.ready();
    let managed = f.add_managed();
    f.backend.hold_refresh.store(true, Ordering::SeqCst);
    f.manager.refresh(&f.instances);
    let old = f.backend.refresh_jobs.lock().unwrap().len() - 1;
    f.instances[0]
        .java_settings
        .select_executable(&managed.runtime.executable);
    f.manager.sync_instances(&f.instances);
    f.backend.complete_refresh(old);
    f.manager.poll(&f.instances);
    assert!(f.manager.discovery_active());
    assert!(
        f.manager
            .removal_blocked(&managed.id, &f.instances)
            .is_some()
    );
    let latest = f.backend.refresh_jobs.lock().unwrap().len() - 1;
    f.backend.complete_refresh(latest);
    f.manager.poll(&f.instances);
    assert!(
        f.manager
            .removal_blocked(&managed.id, &f.instances)
            .unwrap()
            .contains("Selected by")
    );
}
#[test]
fn runtime_removal_requires_the_ui_confirmation_before_dispatch() {
    let mut f = Fixture::new();
    f.ready();
    let managed = f.add_managed();
    let context = egui::Context::default();
    let mut state = Default::default();
    let command = click_label(&f, 0, &mut state, "Remove", &context);
    assert!(command.is_none());
    assert!(f.backend.removes.lock().unwrap().is_empty());
    let (_, text) = render(&f, 0, &mut state, vec![], &context);
    assert!(
        text.iter()
            .any(|(text, _)| text == "Remove managed Java runtime?")
    );
    let command = click_label(&f, 0, &mut state, "Remove", &context)
        .expect("confirmation click should dispatch removal");
    match command {
        Command::Remove(id) => assert_eq!(id, managed.id),
        _ => panic!("incorrect action"),
    };
}
#[test]
fn install_button_uses_the_actual_metadata_requirement_and_the_memory_ui_is_unchanged() {
    let mut f = Fixture::new();
    f.backend.majors.lock().unwrap().insert("1.21.8".into(), 17);
    f.instances[0].java_settings.memory_mb = 8192;
    f.ready();
    let mut state = Default::default();
    let context = egui::Context::default();
    assert!(matches!(
        click_label(&f, 0, &mut state, "Download & install", &context),
        Some(Command::Install(17))
    ));
    assert_eq!(f.instances[0].java_settings.memory_mb, 8192);
    assert!(f.instances[0].java_settings.selected_executable().is_none());
}
#[cfg(windows)]
#[test]
fn canonical_windows_verbatim_paths_match_saved_paths() {
    assert_eq!(
        key(Path::new(r"\\?\C:\Chunk\java\runtime\bin\java.exe")),
        key(Path::new(r"c:\chunk\java\runtime\bin\java.exe"))
    );
}
#[cfg(unix)]
#[test]
fn aliases_and_missing_executables_cannot_bypass_in_use_protection() {
    use std::os::unix::fs::symlink;
    let mut f = Fixture::new();
    f.ready();
    let managed = f.add_managed();
    let alias = f.temp.0.join("runtime-alias");
    symlink(&managed.root, &alias).unwrap();
    let path = alias.join(
        managed
            .runtime
            .executable
            .strip_prefix(&managed.root)
            .unwrap(),
    );
    f.instances[0].java_settings.select_executable(&path);
    fs::remove_file(&managed.runtime.executable).unwrap();
    f.manager.sync_instances(&f.instances);
    f.manager.poll(&f.instances);
    assert!(
        f.manager
            .removal_blocked(&managed.id, &f.instances)
            .unwrap()
            .contains("Selected by")
    );
    assert_eq!(
        canonical_key(&path),
        canonical_key(&managed.runtime.executable)
    );
}

#[test]
fn installation_finishing_during_discovery_forces_a_fresh_catalog_after_success() {
    let mut f = Fixture::new();
    f.ready();
    let before = f.instances.clone();
    f.backend.hold_refresh.store(true, Ordering::SeqCst);
    let stale = f.backend.catalog(&references(&f.instances));
    f.manager.refresh(&f.instances);
    let old = f.backend.refresh_jobs.lock().unwrap().len() - 1;
    f.manager.install_runtime(21);
    let managed = f.managed();
    f.backend
        .runtimes
        .lock()
        .unwrap()
        .push(managed.runtime.clone());
    f.backend.managed.lock().unwrap().push(managed.clone());
    f.backend.finish_install(
        Ok(java_install::InstallResult {
            runtime: managed.clone(),
            reused: false,
            archive_reused: Some(false),
        }),
        Phase::Completed,
    );
    f.manager.poll(&f.instances);
    f.backend.refresh_jobs.lock().unwrap()[old]
        .1
        .lock()
        .unwrap()
        .result = Some(Ok(stale));
    f.manager.poll(&f.instances);
    assert!(f.manager.discovery_active());
    let latest = f.backend.refresh_jobs.lock().unwrap().len() - 1;
    assert!(latest > old);
    f.backend.complete_refresh(latest);
    f.manager.poll(&f.instances);
    assert!(
        f.manager
            .runtimes
            .iter()
            .any(|r| r.executable == managed.runtime.executable)
    );
    assert_eq!(f.instances, before);
}
#[test]
fn reverted_selection_changes_do_not_schedule_an_obsolete_refresh() {
    let mut f = Fixture::new();
    f.ready();
    f.backend.hold_refresh.store(true, Ordering::SeqCst);
    f.manager.refresh(&f.instances);
    let pending = f.backend.refresh_jobs.lock().unwrap().len() - 1;
    let calls = f.backend.refreshes.load(Ordering::SeqCst);
    let selected = f.external(0);
    f.instances[0].java_settings.select_executable(&selected);
    f.manager.sync_instances(&f.instances);
    f.instances[0].java_settings = JavaMemorySettings::default();
    f.manager.sync_instances(&f.instances);
    f.backend.complete_refresh(pending);
    f.manager.poll(&f.instances);
    assert!(!f.manager.discovery_active());
    assert_eq!(f.backend.refreshes.load(Ordering::SeqCst), calls);
}
#[test]
fn discovery_errors_never_report_stale_runtime_facts_as_currently_compatible() {
    let mut f = Fixture::new();
    f.ready();
    let path = f.external(0);
    let runtime = f.manager.runtime_for(&path).unwrap().clone();
    assert_eq!(
        f.manager.compatibility(&runtime, "1.21.8"),
        Compatibility::Compatible
    );
    *f.backend.refresh_error.lock().unwrap() = Some("discovery unavailable".into());
    f.manager.refresh(&f.instances);
    f.manager.poll(&f.instances);
    assert!(
        matches!(f.manager.compatibility(&runtime,"1.21.8"),Compatibility::Warning(message)if message.contains("Refresh"))
    );
}
#[test]
fn absent_or_mismatched_java_requirements_are_not_substituted_with_guessed_versions() {
    let mut f = Fixture::new();
    f.ready();
    let metadata = f
        .manager
        .requirements
        .get_mut("1.21.8")
        .unwrap()
        .metadata
        .as_mut()
        .unwrap();
    Arc::make_mut(metadata).java_version = None;
    assert!(
        matches!(f.manager.requirement_status("1.21.8"),Compatibility::Warning(message)if message.contains("does not declare"))
    );
    f.manager.retry_requirements("1.21.8");
    f.manager
        .ensure_requirements("1.21.8", &VersionCatalog::default());
    {
        let all = f.backend.metadata.lock().unwrap();
        let mut state = all["1.21.8"].lock().unwrap();
        if let Some(Ok(result)) = &mut state.result {
            result.metadata.id = "different-version".into();
        }
    }
    f.manager.poll(&f.instances);
    assert!(f.manager.required_major("1.21.8").is_none());
    assert!(matches!(
        f.manager.requirement_status("1.21.8"),
        Compatibility::Warning(_)
    ));
}
#[test]
fn failed_installation_error_remains_visible_after_an_unrelated_path_probe() {
    let mut f = Fixture::new();
    f.ready();
    f.manager.install_runtime(21);
    f.backend
        .finish_install(Err("Invalid archive checksum".into()), Phase::Failed);
    f.manager.poll(&f.instances);
    let path = f.external(0);
    f.manager.probe_path(path);
    let found = f.backend.runtimes.lock().unwrap()[0].clone();
    f.backend.probes.lock().unwrap()[0].1.lock().unwrap().result = Some(Ok(found));
    f.manager.poll(&f.instances);
    f.manager.poll(&f.instances);
    assert!(f.manager.operation_error.is_none());
    let (_, text) = render(
        &f,
        0,
        &mut Default::default(),
        vec![],
        &egui::Context::default(),
    );
    assert!(
        text.iter()
            .any(|(text, _)| text.contains("Invalid archive checksum"))
    );
}
#[cfg(unix)]
#[test]
fn a_selected_link_inside_a_managed_root_still_protects_that_root_when_it_points_outside() {
    use std::os::unix::fs::symlink;
    let mut f = Fixture::new();
    f.ready();
    let managed = f.add_managed();
    let external = f.external(0);
    let link = managed.root.join("bin/java-alias");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    symlink(external, &link).unwrap();
    f.instances[0].java_settings.select_executable(&link);
    f.manager.sync_instances(&f.instances);
    f.manager.poll(&f.instances);
    assert!(
        f.manager
            .removal_blocked(&managed.id, &f.instances)
            .unwrap()
            .contains("Selected by")
    );
}

#[test]
fn saved_java_references_are_checked_without_relying_on_the_open_settings_page() {
    let mut f = Fixture::new();
    f.ready();
    let managed = f.add_managed();
    f.select(1, &managed.runtime.executable);
    let mut storage = crate::storage::instances::InstanceStorage::at(
        f.temp.paths().application_data().to_path_buf(),
    );
    storage.save(&f.instances, Some("first")).unwrap();
    let references = crate::storage::instances::java_runtime_references(&f.temp.paths()).unwrap();
    assert_eq!(
        references,
        vec![("second".into(), managed.runtime.executable)]
    );
    let second = f.temp.paths().instance("second").unwrap();
    fs::write(second.metadata, b"broken JSON").unwrap();
    assert!(
        crate::storage::instances::java_runtime_references(&f.temp.paths())
            .unwrap_err()
            .contains("Cannot safely remove Java")
    );
}
