//! UI lifecycle for Java services. Runtime probing, integrity checks and filesystem
//! operations stay on service/composition workers; rendering consumes snapshots.
use crate::{
    instances::Instance,
    minecraft::{
        java::{self, RuntimeInfo},
        java_install::{self, ManagedRuntime, Phase, RuntimeProgress, RuntimeRequest},
        version_metadata::{MetadataResult, MinecraftVersionMetadata},
        versions::VersionCatalog,
    },
    storage::paths::LauncherPaths,
};
use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    time::Duration,
};

pub enum Command {
    Refresh,
    Select { instance_id: String, path: PathBuf },
    ProbePath(PathBuf),
    Install(u32),
    RetryInstall,
    CancelInstall,
    Remove(String),
    RetryRequirements(String),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Compatibility {
    Checking,
    Compatible,
    Warning(String),
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct Reference {
    id: String,
    path: PathBuf,
}
fn references(instances: &[Instance]) -> Vec<Reference> {
    let mut result = instances
        .iter()
        .filter_map(|i| {
            i.java_settings.selected_executable().map(|path| Reference {
                id: i.id.clone(),
                path,
            })
        })
        .collect::<Vec<_>>();
    result.sort_by(|a, b| a.id.cmp(&b.id));
    result
}
fn key(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir if normalized.file_name().is_some_and(|n| n != "..") => {
                normalized.pop();
            }
            _ => normalized.push(component.as_os_str()),
        }
    }
    #[cfg(windows)]
    {
        let text = normalized.to_string_lossy().to_lowercase();
        let text = if let Some(rest) = text.strip_prefix(r"\\?\unc\") {
            format!(r"\\{rest}")
        } else {
            text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned()
        };
        PathBuf::from(text)
    }
    #[cfg(not(windows))]
    {
        normalized
    }
}
fn canonical_key(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut ancestor = absolute.clone();
    let mut missing = Vec::new();
    loop {
        if let Ok(mut resolved) = std::fs::canonicalize(&ancestor) {
            for component in missing.iter().rev() {
                resolved.push(component);
            }
            return key(&resolved);
        }
        if let Some(name) = ancestor.file_name() {
            missing.push(name.to_os_string());
        } else {
            break;
        }
        if !ancestor.pop() {
            break;
        }
    }
    key(&absolute)
}

trait Job<T>: Send {
    fn poll(&mut self) -> Option<Result<T, String>>;
    fn cancel(&self) -> bool {
        false
    }
    fn progress(&self) -> Option<RuntimeProgress> {
        None
    }
}
impl<T: Send> Job<T> for java_install::RuntimeTask<T> {
    fn poll(&mut self) -> Option<Result<T, String>> {
        self.try_complete()
    }
    fn cancel(&self) -> bool {
        self.cancel()
    }
    fn progress(&self) -> Option<RuntimeProgress> {
        Some(self.progress())
    }
}
impl<T: Send> Job<T> for java::JavaTask<T> {
    fn poll(&mut self) -> Option<Result<T, String>> {
        self.try_complete()
    }
    fn cancel(&self) -> bool {
        self.cancel();
        true
    }
}
impl Job<MetadataResult> for crate::minecraft::version_metadata::MetadataTask {
    fn poll(&mut self) -> Option<Result<MetadataResult, String>> {
        self.try_complete()
    }
}
struct Worker<T> {
    receiver: Receiver<Result<T, String>>,
    cancelled: Arc<AtomicBool>,
}
impl<T: Send> Job<T> for Worker<T> {
    fn poll(&mut self) -> Option<Result<T, String>> {
        match self.receiver.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                Some(Err("Java settings worker stopped unexpectedly".into()))
            }
        }
    }
    fn cancel(&self) -> bool {
        !self.cancelled.swap(true, Ordering::SeqCst)
    }
}
impl<T> Drop for Worker<T> {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }
}
fn worker<T: Send + 'static>(
    work: impl FnOnce(&AtomicBool) -> Result<T, String> + Send + 'static,
) -> Result<Box<dyn Job<T>>, String> {
    let (sender, receiver) = mpsc::channel();
    let cancelled = Arc::new(AtomicBool::new(false));
    let flag = cancelled.clone();
    std::thread::Builder::new()
        .name("chunk-java-settings".into())
        .spawn(move || {
            let _ = sender.send(work(&flag));
        })
        .map_err(|e| e.to_string())?;
    Ok(Box::new(Worker {
        receiver,
        cancelled,
    }))
}
fn wait<T>(mut job: Box<dyn Job<T>>, cancelled: &AtomicBool) -> Result<T, String> {
    loop {
        if cancelled.load(Ordering::Relaxed) {
            job.cancel();
        }
        if let Some(result) = job.poll() {
            return result;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
struct Catalog {
    runtimes: Option<Vec<RuntimeInfo>>,
    managed: Option<Vec<ManagedRuntime>>,
    identities: BTreeMap<PathBuf, PathBuf>,
    warnings: Vec<String>,
    error: Option<String>,
}
trait Backend: Send + Sync + 'static {
    fn refresh(
        &self,
        paths: LauncherPaths,
        selected: Vec<Reference>,
        extra: Vec<PathBuf>,
    ) -> Result<Box<dyn Job<Catalog>>, String>;
    fn requirements(
        &self,
        paths: LauncherPaths,
        version: &str,
        catalog: &VersionCatalog,
    ) -> Result<Box<dyn Job<MetadataResult>>, String>;
    fn install(
        &self,
        paths: LauncherPaths,
        major: u32,
    ) -> Result<Box<dyn Job<java_install::InstallResult>>, String>;
    fn remove(
        &self,
        paths: LauncherPaths,
        id: &str,
        selected: Vec<Reference>,
    ) -> Result<Box<dyn Job<()>>, String>;
    fn probe(&self, path: PathBuf) -> Result<Box<dyn Job<RuntimeInfo>>, String>;
}
struct Official;
impl Backend for Official {
    fn refresh(
        &self,
        paths: LauncherPaths,
        selected: Vec<Reference>,
        extra: Vec<PathBuf>,
    ) -> Result<Box<dyn Job<Catalog>>, String> {
        worker(move |cancelled| {
            let mut configured = selected
                .iter()
                .map(|r| r.path.clone())
                .chain(extra)
                .collect::<Vec<_>>();
            configured.sort();
            configured.dedup();
            let discovery = java::discover_runtimes(
                paths.clone(),
                java::DiscoveryOptions {
                    configured_paths: configured.clone(),
                    include_system: true,
                },
            )?;
            let managed = java_install::list_managed_runtimes(paths)?;
            let discovered = wait(Box::new(discovery), cancelled);
            let listed = wait(Box::new(managed), cancelled);
            let mut warnings = Vec::new();
            let mut errors = Vec::new();
            let runtimes = match discovered {
                Ok(result) => {
                    warnings.extend(result.warnings);
                    Some(result.runtimes)
                }
                Err(error) => {
                    errors.push(error);
                    None
                }
            };
            let managed = match listed {
                Ok(result) => {
                    warnings.extend(result.warnings);
                    Some(result.runtimes)
                }
                Err(error) => {
                    errors.push(error);
                    None
                }
            };
            let mut identities = BTreeMap::new();
            for path in configured {
                identities.insert(key(&path), canonical_key(&path));
            }
            if let Some(managed) = &managed {
                for runtime in managed {
                    identities.insert(key(&runtime.root), canonical_key(&runtime.root));
                }
            }
            Ok(Catalog {
                runtimes,
                managed,
                identities,
                warnings,
                error: (!errors.is_empty()).then(|| errors.join("; ")),
            })
        })
    }
    fn requirements(
        &self,
        paths: LauncherPaths,
        version: &str,
        catalog: &VersionCatalog,
    ) -> Result<Box<dyn Job<MetadataResult>>, String> {
        Ok(Box::new(catalog.request_metadata(paths, version, false)?))
    }
    fn install(
        &self,
        paths: LauncherPaths,
        major: u32,
    ) -> Result<Box<dyn Job<java_install::InstallResult>>, String> {
        Ok(Box::new(java_install::install_runtime(
            paths,
            RuntimeRequest::host(major)?,
        )?))
    }
    fn remove(
        &self,
        paths: LauncherPaths,
        id: &str,
        selected: Vec<Reference>,
    ) -> Result<Box<dyn Job<()>>, String> {
        let id = id.to_owned();
        worker(move |cancelled| {
            let listed = wait(
                Box::new(java_install::list_managed_runtimes(paths.clone())?),
                cancelled,
            )?;
            let runtime = listed
                .runtimes
                .iter()
                .find(|r| r.id == id)
                .ok_or("Managed runtime is no longer available")?;
            let root = canonical_key(&runtime.root);
            let mut selected = selected;
            selected.extend(
                crate::storage::instances::java_runtime_references(&paths)?
                    .into_iter()
                    .map(|(id, path)| Reference { id, path }),
            );
            for reference in selected {
                let lexical = key(&std::path::absolute(&reference.path)
                    .unwrap_or_else(|_| reference.path.clone()));
                let lexical_root =
                    key(&std::path::absolute(&runtime.root)
                        .unwrap_or_else(|_| runtime.root.clone()));
                if canonical_key(&reference.path).starts_with(&root)
                    || lexical.starts_with(&lexical_root)
                {
                    return Err(format!(
                        "Java is selected by instance {}. Select another runtime before removing it.",
                        reference.id
                    ));
                }
            }
            if cancelled.load(Ordering::Relaxed) {
                return Err("Removal cancelled".into());
            }
            wait(
                Box::new(java_install::remove_runtime(paths, id)?),
                cancelled,
            )
        })
    }
    fn probe(&self, path: PathBuf) -> Result<Box<dyn Job<RuntimeInfo>>, String> {
        Ok(Box::new(java::runtime_by_path(path)?))
    }
}
struct Requirement {
    task: Option<Box<dyn Job<MetadataResult>>>,
    metadata: Option<Arc<MinecraftVersionMetadata>>,
    error: Option<String>,
}
pub struct JavaManager {
    paths: Option<LauncherPaths>,
    backend: Arc<dyn Backend>,
    pub runtimes: Vec<RuntimeInfo>,
    pub managed: Vec<ManagedRuntime>,
    discovery: Option<Box<dyn Job<Catalog>>>,
    discovery_references: Vec<Reference>,
    known_references: Vec<Reference>,
    queued: Option<Vec<Reference>>,
    force_queued: bool,
    extra: Vec<PathBuf>,
    identities: BTreeMap<PathBuf, PathBuf>,
    loaded: bool,
    pub discovery_error: Option<String>,
    pub discovery_warnings: Vec<String>,
    managed_trusted: bool,
    requirements: BTreeMap<String, Requirement>,
    install: Option<Box<dyn Job<java_install::InstallResult>>>,
    pub install_progress: Option<RuntimeProgress>,
    pub install_major: Option<u32>,
    pub cancelling: bool,
    removal: Option<Box<dyn Job<()>>>,
    pub removing_id: Option<String>,
    removing_root: Option<PathBuf>,
    probe: Option<Box<dyn Job<RuntimeInfo>>>,
    probe_path: Option<PathBuf>,
    pub operation_error: Option<String>,
    pub notice: Option<String>,
}
impl JavaManager {
    pub fn new(paths: Option<LauncherPaths>) -> Self {
        Self::with_backend(paths, Arc::new(Official))
    }
    fn with_backend(paths: Option<LauncherPaths>, backend: Arc<dyn Backend>) -> Self {
        Self {
            paths,
            backend,
            runtimes: Vec::new(),
            managed: Vec::new(),
            discovery: None,
            discovery_references: Vec::new(),
            known_references: Vec::new(),
            queued: None,
            force_queued: false,
            extra: Vec::new(),
            identities: BTreeMap::new(),
            loaded: false,
            discovery_error: None,
            discovery_warnings: Vec::new(),
            managed_trusted: false,
            requirements: BTreeMap::new(),
            install: None,
            install_progress: None,
            install_major: None,
            cancelling: false,
            removal: None,
            removing_id: None,
            removing_root: None,
            probe: None,
            probe_path: None,
            operation_error: None,
            notice: None,
        }
    }
    pub fn ensure_loaded(&mut self, instances: &[Instance]) -> bool {
        if !self.loaded {
            self.refresh(instances);
            true
        } else {
            false
        }
    }
    pub fn sync_instances(&mut self, instances: &[Instance]) {
        let selected = references(instances);
        if self.discovery.is_some() {
            self.queued =
                (self.force_queued || self.discovery_references != selected).then_some(selected);
        } else if self.loaded && self.known_references != selected {
            self.refresh_references(selected);
        }
    }
    fn refresh_after_operation(&mut self, instances: &[Instance]) {
        if self.discovery.is_some() {
            self.force_queued = true;
            self.queued = Some(references(instances));
        } else {
            self.refresh(instances);
        }
    }
    pub fn refresh(&mut self, instances: &[Instance]) {
        self.refresh_references(references(instances));
    }
    fn refresh_references(&mut self, selected: Vec<Reference>) {
        if self.discovery.is_some() {
            if self.discovery_references != selected {
                self.queued = Some(selected);
            }
            return;
        }
        self.loaded = true;
        self.discovery_error = None;
        let Some(paths) = self.paths.clone() else {
            self.discovery_error = Some(
                "Java discovery is unavailable because instance storage is unavailable".into(),
            );
            self.known_references = selected;
            return;
        };
        match self
            .backend
            .refresh(paths, selected.clone(), self.extra.clone())
        {
            Ok(task) => {
                self.discovery = Some(task);
                self.discovery_references = selected;
            }
            Err(error) => {
                self.discovery_error = Some(error);
                self.known_references = selected;
            }
        }
    }
    pub fn ensure_requirements(&mut self, version: &str, catalog: &VersionCatalog) -> bool {
        if self.requirements.contains_key(version) {
            return false;
        }
        if catalog.is_loading() && !catalog.has_releases() {
            return false;
        }
        let result = self
            .paths
            .clone()
            .ok_or_else(|| "Instance storage is unavailable".to_owned())
            .and_then(|paths| self.backend.requirements(paths, version, catalog));
        self.requirements.insert(
            version.into(),
            match result {
                Ok(task) => Requirement {
                    task: Some(task),
                    metadata: None,
                    error: None,
                },
                Err(error) => Requirement {
                    task: None,
                    metadata: None,
                    error: Some(error),
                },
            },
        );
        true
    }
    pub fn retry_requirements(&mut self, version: &str) {
        self.requirements.remove(version);
    }
    pub fn required_major(&self, version: &str) -> Option<u32> {
        self.requirements
            .get(version)?
            .metadata
            .as_ref()
            .and_then(|m| java::required_java_major(m).ok())
    }
    pub fn requirement_status(&self, version: &str) -> Compatibility {
        let Some(state) = self.requirements.get(version) else {
            return Compatibility::Checking;
        };
        if state.task.is_some() {
            return Compatibility::Checking;
        }
        if let Some(error) = &state.error {
            return Compatibility::Warning(format!(
                "Could not check Minecraft Java requirements: {error}"
            ));
        }
        match state
            .metadata
            .as_ref()
            .map(|m| java::required_java_major(m))
        {
            Some(Ok(_)) => Compatibility::Compatible,
            Some(Err(error)) => Compatibility::Warning(error.to_string()),
            None => Compatibility::Checking,
        }
    }
    pub fn compatibility(&self, runtime: &RuntimeInfo, version: &str) -> Compatibility {
        if !runtime.usable {
            return Compatibility::Warning(
                runtime
                    .error
                    .clone()
                    .unwrap_or_else(|| "Runtime is unusable".into()),
            );
        }
        if self.discovery_error.is_some() {
            return Compatibility::Warning(
                "Runtime discovery failed. Refresh to confirm usability and compatibility.".into(),
            );
        }
        let status = self.requirement_status(version);
        if status != Compatibility::Compatible {
            return status;
        }
        let metadata = self.requirements[version].metadata.as_ref().unwrap();
        match java::validate_runtime(runtime, metadata).and_then(|_| {
            java::suitable_runtime(std::slice::from_ref(runtime), metadata).map(|_| ())
        }) {
            Ok(()) => Compatibility::Compatible,
            Err(error) => Compatibility::Warning(error.to_string()),
        }
    }
    fn identity(&self, path: &Path) -> PathBuf {
        let raw = key(path);
        if let Some(found) = self.identities.get(&raw) {
            return found.clone();
        }
        for runtime in &self.runtimes {
            if key(&runtime.executable) == raw
                || key(&runtime.probe_executable) == raw
                || runtime.aliases.iter().any(|p| key(p) == raw)
            {
                return key(&runtime.executable);
            }
        }
        raw
    }
    pub fn runtime_for(&self, path: &Path) -> Option<&RuntimeInfo> {
        let identity = self.identity(path);
        self.runtimes.iter().find(|r| {
            key(&r.executable) == identity
                || key(&r.probe_executable) == identity
                || r.aliases.iter().any(|p| key(p) == key(path))
        })
    }
    pub fn managed_for(&self, runtime: &RuntimeInfo) -> Option<&ManagedRuntime> {
        self.managed.iter().find(|m| {
            self.identity(&runtime.executable)
                .starts_with(&self.identity(&m.root))
        })
    }
    pub fn selected_by(&self, id: &str, instances: &[Instance]) -> Vec<String> {
        let Some(runtime) = self.managed.iter().find(|m| m.id == id) else {
            return Vec::new();
        };
        let root = self.identity(&runtime.root);
        instances
            .iter()
            .filter(|i| {
                i.java_settings.selected_executable().is_some_and(|p| {
                    self.identity(&p).starts_with(&root) || key(&p).starts_with(&key(&runtime.root))
                })
            })
            .map(|i| i.name.to_string())
            .collect()
    }
    pub fn removal_blocked(&self, id: &str, instances: &[Instance]) -> Option<String> {
        if !self.managed_trusted {
            return Some("Refresh managed runtime information before removing Java".into());
        }
        if self.install.is_some() || self.removal.is_some() {
            return Some("Wait for the active Java operation to finish".into());
        }
        if self.discovery.is_some() || self.known_references != references(instances) {
            return Some("Wait for runtime discovery to check all instance selections".into());
        }
        if !self.managed.iter().any(|m| m.id == id) {
            return Some("Only registered Chunk-managed runtimes can be removed".into());
        }
        let users = self.selected_by(id, instances);
        if !users.is_empty() {
            return Some(format!(
                "Selected by {}. Select another runtime first.",
                users.join(", ")
            ));
        }
        None
    }
    pub fn removal_reasons(&self, instances: &[Instance]) -> BTreeMap<String, Option<String>> {
        self.managed
            .iter()
            .map(|m| (m.id.clone(), self.removal_blocked(&m.id, instances)))
            .collect()
    }
    pub fn can_select(&self, runtime: &RuntimeInfo) -> bool {
        runtime.usable
            && !self
                .removing_root
                .as_ref()
                .is_some_and(|root| self.identity(&runtime.executable).starts_with(root))
    }
    pub fn select(
        &mut self,
        instance_id: &str,
        path: &Path,
        instances: &mut [Instance],
    ) -> Result<(), String> {
        let runtime = self
            .runtime_for(path)
            .ok_or("Detect or validate the runtime before selecting it")?;
        let removing_path = self
            .removing_id
            .as_ref()
            .and_then(|id| self.managed.iter().find(|m| &m.id == id))
            .is_some_and(|m| key(path).starts_with(&key(&m.root)));
        if !self.can_select(runtime) || removing_path {
            return Err("This Java runtime is unavailable or is being removed".into());
        }
        let instance = instances
            .iter_mut()
            .find(|i| i.id == instance_id)
            .ok_or("Instance no longer exists")?;
        instance.java_settings.select_executable(path);
        instance.java_runtime = runtime_label(runtime).into();
        Ok(())
    }
    pub fn install_active(&self) -> bool {
        self.install.is_some()
    }
    pub fn discovery_active(&self) -> bool {
        self.discovery.is_some()
    }
    pub fn probe_active(&self) -> bool {
        self.probe.is_some()
    }
    pub fn install_runtime(&mut self, major: u32) {
        if self.install.is_some() || self.removal.is_some() {
            return;
        }
        self.operation_error = None;
        self.notice = None;
        self.cancelling = false;
        self.install_major = Some(major);
        let result = self
            .paths
            .clone()
            .ok_or_else(|| "Instance storage is unavailable".into())
            .and_then(|paths| self.backend.install(paths, major));
        match result {
            Ok(task) => {
                self.install_progress = task.progress();
                self.install = Some(task);
            }
            Err(error) => {
                self.operation_error = Some(error.clone());
                self.install_progress = Some(failed_progress(error));
            }
        }
    }
    pub fn cancel_install(&mut self) {
        if let Some(task) = &self.install {
            self.cancelling |= task.cancel();
        }
    }
    pub fn probe_path(&mut self, path: PathBuf) {
        if self.probe.is_some() {
            return;
        }
        self.operation_error = None;
        self.notice = None;
        if !path.is_absolute() {
            self.operation_error = Some("Enter an absolute Java executable path".into());
            return;
        }
        match self.backend.probe(path.clone()) {
            Ok(task) => {
                self.probe = Some(task);
                self.probe_path = Some(path);
            }
            Err(error) => self.operation_error = Some(error),
        }
    }
    /// Called only after the UI confirmation. Rechecks all live model selections;
    /// the backend then resolves aliases afresh before performing removal.
    pub fn remove(&mut self, id: &str, instances: &[Instance]) {
        self.operation_error = None;
        if let Some(reason) = self.removal_blocked(id, instances) {
            self.operation_error = Some(reason);
            return;
        }
        let root = self.identity(&self.managed.iter().find(|m| m.id == id).unwrap().root);
        let result = self
            .paths
            .clone()
            .ok_or_else(|| "Instance storage is unavailable".into())
            .and_then(|paths| self.backend.remove(paths, id, references(instances)));
        match result {
            Ok(task) => {
                self.removing_id = Some(id.into());
                self.removing_root = Some(root);
                self.removal = Some(task);
            }
            Err(error) => self.operation_error = Some(error),
        }
    }
    pub fn poll(&mut self, instances: &[Instance]) {
        if let Some(result) = self.discovery.as_mut().and_then(|job| job.poll()) {
            self.discovery = None;
            self.known_references = self.discovery_references.clone();
            match result {
                Ok(data) => {
                    if let Some(runtimes) = data.runtimes {
                        self.runtimes = runtimes;
                    }
                    self.managed_trusted = data.managed.is_some();
                    if let Some(managed) = data.managed {
                        self.managed = managed;
                    }
                    self.identities = data.identities;
                    self.discovery_warnings = data.warnings;
                    self.discovery_error = data.error;
                    for managed in &self.managed {
                        let root = self.identity(&managed.root);
                        let mut found = false;
                        for runtime in &mut self.runtimes {
                            if key(&runtime.executable).starts_with(&root) {
                                found = true;
                                if !managed.runtime.usable {
                                    runtime.usable = false;
                                    runtime.error = managed.runtime.error.clone();
                                }
                            }
                        }
                        if !found {
                            self.runtimes.push(managed.runtime.clone());
                        }
                    }
                }
                Err(error) => {
                    self.discovery_error = Some(error);
                    self.managed_trusted = false;
                }
            }
            if let Some(selected) = self.queued.take() {
                self.force_queued = false;
                self.refresh_references(selected);
            }
        }
        for (version, state) in &mut self.requirements {
            if let Some(result) = state.task.as_mut().and_then(|task| task.poll()) {
                state.task = None;
                match result {
                    Ok(result) => {
                        if result.metadata.id != *version {
                            state.metadata = None;
                            state.error = Some(
                                "Returned metadata belongs to another Minecraft version".into(),
                            );
                        } else {
                            state.metadata = Some(Arc::new(result.metadata));
                            state.error = None;
                        }
                    }
                    Err(error) => state.error = Some(error),
                }
            }
        }
        if let Some(task) = &self.install {
            self.install_progress = task.progress();
        }
        if let Some(result) = self.install.as_mut().and_then(|task| task.poll()) {
            if let Some(task) = &self.install {
                self.install_progress = task.progress();
            }
            self.install = None;
            self.cancelling = false;
            match result {
                Ok(_) => {
                    self.notice = Some(
                        "Java is installed. Select it from the runtime dropdown to use it.".into(),
                    );
                    self.operation_error = None;
                    self.refresh_after_operation(instances);
                }
                Err(error) => {
                    let cancelled = self
                        .install_progress
                        .as_ref()
                        .is_some_and(|p| p.phase == Phase::Cancelled);
                    self.install_progress = Some(if cancelled {
                        let mut p = failed_progress(error.clone());
                        p.phase = Phase::Cancelled;
                        p
                    } else {
                        failed_progress(error.clone())
                    });
                    self.operation_error = Some(error);
                }
            }
        }
        if let Some(result) = self.removal.as_mut().and_then(|task| task.poll()) {
            self.removal = None;
            self.removing_id = None;
            self.removing_root = None;
            match result {
                Ok(()) => {
                    self.notice = Some("Managed Java runtime removed".into());
                    self.operation_error = None;
                }
                Err(error) => self.operation_error = Some(error),
            }
            self.refresh_after_operation(instances);
        }
        if let Some(result) = self.probe.as_mut().and_then(|task| task.poll()) {
            self.probe = None;
            let requested = self.probe_path.take();
            match result {
                Ok(runtime) if runtime.usable => {
                    if let Some(path) = requested {
                        if !self.extra.contains(&path) {
                            self.extra.push(path);
                        }
                    }
                    self.notice = Some(
                        "Java runtime detected. Select it from the runtime dropdown to use it."
                            .into(),
                    );
                    self.operation_error = None;
                    self.refresh_after_operation(instances);
                }
                Ok(runtime) => {
                    self.operation_error = Some(
                        runtime
                            .error
                            .unwrap_or_else(|| "The selected executable is not usable Java".into()),
                    )
                }
                Err(error) => self.operation_error = Some(error),
            }
        }
    }
    pub fn is_pending(&self) -> bool {
        self.discovery.is_some()
            || self.install.is_some()
            || self.removal.is_some()
            || self.probe.is_some()
            || self.requirements.values().any(|r| r.task.is_some())
    }
}
fn failed_progress(error: String) -> RuntimeProgress {
    RuntimeProgress {
        phase: Phase::Failed,
        download: crate::minecraft::download::DownloadProgress {
            phase: crate::minecraft::download::DownloadPhase::Failed,
            downloaded_bytes: 0,
            total_bytes: None,
        },
        extracted_files: 0,
        extracted_bytes: 0,
        error: Some(error),
    }
}
pub fn architecture_label(runtime: &RuntimeInfo) -> String {
    match &runtime.architecture {
        java::JavaArchitecture::X86 => "x86".into(),
        java::JavaArchitecture::X86_64 => "x64".into(),
        java::JavaArchitecture::Aarch64 => "ARM64".into(),
        java::JavaArchitecture::Arm32 => "ARM32".into(),
        java::JavaArchitecture::Other(name) => name.clone(),
        java::JavaArchitecture::Unknown => "Unknown".into(),
    }
}
pub fn runtime_label(runtime: &RuntimeInfo) -> String {
    format!(
        "Java {} · {} · {}",
        runtime
            .version
            .as_ref()
            .map_or("Unknown", |v| v.raw.as_str()),
        runtime.vendor.as_deref().unwrap_or("Unknown vendor"),
        architecture_label(runtime)
    )
}

#[cfg(test)]
#[path = "java_manager_tests.rs"]
mod tests;
