//! Background vanilla orchestration. Component services own networking, verification,
//! caching, extraction and cleanup; this module only sequences their results.
use super::{
    assets::{self, AssetOptions, AssetsResult, AssetsTask},
    download::{self, ActiveDownload, DownloadProgress, DownloadResult, DownloadTask},
    libraries::{self, LibrariesResult, LibrariesTask, Platform},
    natives::{self, NativePhase, NativesResult, NativesTask},
    version_manifest::{self, ManifestResult, ManifestTask, VersionManifest},
    version_metadata::{self, MetadataResult, MetadataTask, MinecraftVersionMetadata},
};
use crate::{
    instances::Instance,
    storage::{installations, instances::load_instance, paths::LauncherPaths},
};
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum InstallationState {
    NotInstalled,
    Preparing,
    DownloadingClient,
    DownloadingLibraries,
    DownloadingNatives,
    ExtractingNatives,
    DownloadingAssets,
    Verifying,
    Completed,
    Failed,
    Cancelled,
}
impl InstallationState {
    fn terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallationError {
    pub stage: InstallationState,
    pub message: String,
}
impl fmt::Display for InstallationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Vanilla installation {:?}: {}", self.stage, self.message)
    }
}
impl std::error::Error for InstallationError {}

#[derive(Clone, Debug)]
pub struct InstallationProgress {
    pub instance_id: String,
    /// Populated after the worker loads instance.json by stable ID.
    pub version_id: Option<String>,
    pub state: InstallationState,
    /// Counters describe the current stage, rather than combining incompatible totals.
    pub files_complete: usize,
    pub files_total: Option<usize>,
    /// Network bytes for this stage, excluding reused files.
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub current_download: Option<DownloadProgress>,
    pub current_item: Option<String>,
    pub error: Option<InstallationError>,
    pub warnings: Vec<String>,
    /// Ordered transitions; cached operations cannot hide short stages from callers.
    pub stages: Vec<InstallationState>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InstallationRecord {
    pub instance_id: String,
    pub version_id: String,
    pub state: InstallationState,
    pub error: Option<InstallationError>,
    pub native_directory: Option<PathBuf>,
}
#[derive(Debug)]
pub struct InstallationResult {
    pub instance_id: String,
    pub version_id: String,
    pub client: DownloadResult,
    pub libraries: LibrariesResult,
    pub natives: NativesResult,
    pub assets: AssetsResult,
    pub status_file: PathBuf,
}

const RUNNING: u8 = 0;
const CANCEL_REQUESTED: u8 = 1;
const COMMITTING: u8 = 2;
const FINISHED: u8 = 3;
pub struct InstallationTask {
    completed: Option<Receiver<Result<InstallationResult, InstallationError>>>,
    progress: Arc<Mutex<InstallationProgress>>,
    control: Arc<AtomicU8>,
}
impl InstallationTask {
    pub fn progress(&self) -> InstallationProgress {
        self.progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    /// Accepts the first request before final publication begins. Accepted cancellation is
    /// drained through the active child before the terminal state is published.
    pub fn cancel(&self) -> bool {
        self.control
            .compare_exchange(
                RUNNING,
                CANCEL_REQUESTED,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_ok()
    }
    pub fn try_complete(&mut self) -> Option<Result<InstallationResult, InstallationError>> {
        let result = match self.completed.as_ref()?.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => {
                let mut p = self.progress.lock().unwrap_or_else(|e| e.into_inner());
                let error = InstallationError {
                    stage: p.state,
                    message: "Installation worker stopped unexpectedly".into(),
                };
                p.state = InstallationState::Failed;
                p.error = Some(error.clone());
                Err(error)
            }
        };
        self.completed = None;
        Some(result)
    }
}
impl Drop for InstallationTask {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Read persisted status on a background/caller-owned worker. A receipt is a
/// record of a completed attempt, not a substitute for component verification on retry.
pub fn load_installation_record(
    paths: &LauncherPaths,
    instance: &str,
    version: &str,
) -> Result<Option<InstallationRecord>, String> {
    let record: Option<InstallationRecord> = installations::read(paths, instance, version)?;
    if record.as_ref().is_some_and(|r| {
        r.instance_id != instance
            || r.version_id != version
            || (r.state == InstallationState::Completed && r.native_directory.is_none())
    }) {
        return Err("Installation status identity or completion data is invalid".into());
    }
    Ok(record)
}

/// Returns immediately: instance loading, manifest/metadata retrieval and every
/// filesystem operation run on workers. No UI integration or launching.
pub fn request_installation(
    paths: LauncherPaths,
    instance_id: String,
) -> Result<InstallationTask, String> {
    start_with(paths, instance_id, OfficialServices)
}

#[derive(Default)]
struct WorkProgress {
    transitions: Vec<InstallationState>,
    files_complete: usize,
    files_total: Option<usize>,
    downloaded_bytes: u64,
    total_bytes: Option<u64>,
    current_download: Option<DownloadProgress>,
    current_item: Option<String>,
}
trait Job<T>: Send {
    fn poll(&mut self) -> Option<Result<T, String>>;
    fn cancel(&self) {}
    fn snapshot(&mut self) -> WorkProgress {
        WorkProgress::default()
    }
}
macro_rules! simple_job {
    ($task:ty, $result:ty) => {
        impl Job<$result> for $task {
            fn poll(&mut self) -> Option<Result<$result, String>> {
                self.try_complete()
            }
        }
    };
}
simple_job!(ManifestTask, ManifestResult);
simple_job!(MetadataTask, MetadataResult);
struct ClientJob {
    task: DownloadTask,
    network_bytes: Option<u64>,
}
fn client_job(task: DownloadTask) -> Box<dyn Job<DownloadResult>> {
    Box::new(ClientJob {
        task,
        network_bytes: None,
    })
}
impl Job<DownloadResult> for ClientJob {
    fn poll(&mut self) -> Option<Result<DownloadResult, String>> {
        let result = self.task.try_complete();
        if let Some(Ok(file)) = &result {
            self.network_bytes = Some(if file.reused { 0 } else { file.bytes });
        }
        result
    }
    fn cancel(&self) {
        self.task.cancel();
    }
    fn snapshot(&mut self) -> WorkProgress {
        let p = self.task.progress();
        let bytes = self.network_bytes.unwrap_or_else(|| {
            if matches!(
                p.phase,
                download::DownloadPhase::Downloading | download::DownloadPhase::Verifying
            ) {
                p.downloaded_bytes
            } else {
                0
            }
        });
        WorkProgress {
            files_total: Some(1),
            files_complete: usize::from(p.phase == download::DownloadPhase::Complete),
            downloaded_bytes: bytes,
            total_bytes: p.total_bytes,
            current_download: Some(p),
            ..Default::default()
        }
    }
}
impl Job<LibrariesResult> for LibrariesTask {
    fn poll(&mut self) -> Option<Result<LibrariesResult, String>> {
        self.try_complete()
    }
    fn cancel(&self) {
        self.cancel();
    }
    fn snapshot(&mut self) -> WorkProgress {
        let p = self.progress();
        WorkProgress {
            files_complete: p.files_complete,
            files_total: Some(p.files_total),
            downloaded_bytes: p.downloaded_bytes,
            total_bytes: p.total_bytes,
            current_download: p.current_file,
            current_item: p.current_library,
            ..Default::default()
        }
    }
}
impl Job<NativesResult> for NativesTask {
    fn poll(&mut self) -> Option<Result<NativesResult, String>> {
        self.try_complete()
    }
    fn cancel(&self) {
        self.cancel();
    }
    fn snapshot(&mut self) -> WorkProgress {
        let transitions = self
            .take_phase_changes()
            .into_iter()
            .filter_map(|p| {
                (p == NativePhase::Extracting).then_some(InstallationState::ExtractingNatives)
            })
            .collect();
        let p = self.progress();
        WorkProgress {
            transitions,
            files_complete: p.archives_complete,
            files_total: Some(p.archives_total),
            downloaded_bytes: p.downloaded_bytes,
            total_bytes: p.total_bytes,
            current_download: Some(p.current_file),
            current_item: p.current_library,
        }
    }
}
impl Job<AssetsResult> for AssetsTask {
    fn poll(&mut self) -> Option<Result<AssetsResult, String>> {
        self.try_complete()
    }
    fn cancel(&self) {
        self.cancel();
    }
    fn snapshot(&mut self) -> WorkProgress {
        let p = self.progress();
        let in_flight = if p.phase == assets::AssetPhase::DownloadingObjects
            && p.current_file.phase == download::DownloadPhase::Downloading
        {
            p.current_file.downloaded_bytes
        } else {
            0
        };
        WorkProgress {
            files_complete: p.objects_complete,
            files_total: Some(p.objects_total),
            downloaded_bytes: p.downloaded_bytes.saturating_add(in_flight),
            total_bytes: p.total_bytes,
            current_download: Some(p.current_file),
            current_item: p.current_asset,
            ..Default::default()
        }
    }
}

// Transport injection uses the same task interfaces as production. It cannot
// replace sequencing, cancellation arbitration or completion publication.
trait Services: Send + 'static {
    fn platform(&self) -> Result<Platform, String> {
        Platform::host()
    }
    fn manifest(&self, paths: LauncherPaths) -> Result<Box<dyn Job<ManifestResult>>, String> {
        Ok(Box::new(version_manifest::fetch_manifest(paths)?))
    }
    fn metadata(
        &self,
        paths: LauncherPaths,
        manifest: &VersionManifest,
        version: &str,
    ) -> Result<Box<dyn Job<MetadataResult>>, String> {
        Ok(Box::new(version_metadata::fetch_metadata(
            paths, manifest, version,
        )?))
    }
    fn client(
        &self,
        paths: LauncherPaths,
        id: &str,
        metadata: MinecraftVersionMetadata,
    ) -> Result<Box<dyn Job<DownloadResult>>, String> {
        Ok(client_job(download::request_client_with_metadata(
            paths, id, metadata, false,
        )?))
    }
    fn libraries(
        &self,
        paths: LauncherPaths,
        metadata: MinecraftVersionMetadata,
        platform: Platform,
    ) -> Result<Box<dyn Job<LibrariesResult>>, String> {
        Ok(Box::new(libraries::request_artifacts_for_platform(
            paths, metadata, platform,
        )?))
    }
    fn natives(
        &self,
        paths: LauncherPaths,
        id: String,
        metadata: MinecraftVersionMetadata,
        platform: Platform,
    ) -> Result<Box<dyn Job<NativesResult>>, String> {
        Ok(Box::new(natives::request_natives_for_platform(
            paths, id, metadata, platform,
        )?))
    }
    fn assets(
        &self,
        paths: LauncherPaths,
        id: String,
        metadata: MinecraftVersionMetadata,
    ) -> Result<Box<dyn Job<AssetsResult>>, String> {
        Ok(Box::new(assets::request_assets(
            paths,
            metadata,
            AssetOptions {
                instance_id: Some(id),
                ..Default::default()
            },
        )?))
    }
}
struct OfficialServices;
impl Services for OfficialServices {}

struct Runner {
    progress: Arc<Mutex<InstallationProgress>>,
    control: Arc<AtomicU8>,
}
impl Runner {
    fn cancelled(&self) -> bool {
        self.control.load(Ordering::SeqCst) == CANCEL_REQUESTED
    }
    fn check(&self) -> Result<(), String> {
        if self.cancelled() {
            Err("Installation cancelled".into())
        } else {
            Ok(())
        }
    }
    fn stage(&self, stage: InstallationState) {
        let mut p = self.progress.lock().unwrap_or_else(|e| e.into_inner());
        if p.state != stage && !p.state.terminal() {
            p.state = stage;
            p.stages.push(stage);
            p.files_complete = 0;
            p.files_total = None;
            p.downloaded_bytes = 0;
            p.total_bytes = None;
            p.current_download = None;
            p.current_item = None;
        }
    }
    fn update(&self, update: WorkProgress) {
        for stage in update.transitions {
            self.stage(stage);
        }
        let mut p = self.progress.lock().unwrap_or_else(|e| e.into_inner());
        p.files_complete = update.files_complete;
        p.files_total = update.files_total;
        p.downloaded_bytes = update.downloaded_bytes;
        p.total_bytes = update.total_bytes;
        p.current_download = update.current_download;
        p.current_item = update.current_item;
    }
    fn wait<T>(&self, mut job: Box<dyn Job<T>>) -> Result<T, String> {
        loop {
            if self.cancelled() {
                job.cancel();
            }
            self.update(job.snapshot());
            if let Some(result) = job.poll() {
                self.update(job.snapshot());
                self.check()?;
                return result;
            }
            // Only this coordinator worker parks; the UI consumes a short mutex snapshot.
            std::thread::park_timeout(Duration::from_millis(10));
        }
    }
    fn warning(&self, warning: Option<String>) {
        if let Some(warning) = warning {
            self.progress
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .warnings
                .push(warning);
        }
    }
}

fn start_with(
    paths: LauncherPaths,
    instance_id: String,
    services: impl Services,
) -> Result<InstallationTask, String> {
    // Pure ID validation only; all filesystem access belongs to the worker.
    let instance_root = paths.instance(&instance_id)?.root;
    let progress = Arc::new(Mutex::new(InstallationProgress {
        instance_id: instance_id.clone(),
        version_id: None,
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
    }));
    let control = Arc::new(AtomicU8::new(RUNNING));
    let runner = Runner {
        progress: progress.clone(),
        control: control.clone(),
    };
    let (sender, completed) = mpsc::channel();
    std::thread::Builder::new()
        .name("chunk-vanilla-installer".into())
        .spawn(move || {
            runner.stage(InstallationState::Preparing);
            // One coordinator per stable instance, even if its selected version changes.
            let active = ActiveDownload::acquire(&instance_root);
            let owns_attempt = active.is_ok();
            let mut version_id = None;
            let result = (|| -> Result<InstallationResult, String> {
                active.as_ref().map_err(Clone::clone)?;
                runner.check()?;
                let instance = load_instance(&paths, &instance_id)?;
                let version = instance.minecraft.to_string();
                paths.client_jar(&instance_id, &version)?;
                version_id = Some(version.clone());
                runner
                    .progress
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .version_id = Some(version.clone());
                // Invalidate a previous completion before scheduling any component work.
                write_record(
                    &paths,
                    &instance_id,
                    &version,
                    InstallationState::Preparing,
                    None,
                    None,
                )?;
                require_vanilla(&instance)?;
                let platform = services.platform()?;
                runner.check()?;
                let manifest = runner.wait(services.manifest(paths.clone())?)?;
                runner.warning(manifest.warning);
                runner.check()?;
                let metadata = runner.wait(services.metadata(
                    paths.clone(),
                    &manifest.manifest,
                    &version,
                )?)?;
                runner.warning(metadata.warning);
                let metadata = metadata.metadata;
                if metadata.id != version {
                    return Err(
                        "Retrieved metadata does not match the selected instance version".into(),
                    );
                }
                runner.check()?;
                runner.stage(InstallationState::DownloadingClient);
                let client = runner.wait(services.client(
                    paths.clone(),
                    &instance_id,
                    metadata.clone(),
                )?)?;
                runner.check()?;
                runner.stage(InstallationState::DownloadingLibraries);
                let libraries = runner.wait(services.libraries(
                    paths.clone(),
                    metadata.clone(),
                    platform.clone(),
                )?)?;
                runner.check()?;
                runner.stage(InstallationState::DownloadingNatives);
                let natives = runner.wait(services.natives(
                    paths.clone(),
                    instance_id.clone(),
                    metadata.clone(),
                    platform.clone(),
                )?)?;
                // Defensive transition for injected/composed services that return a cached
                // extraction in one poll, with no intermediate progress callback.
                runner.stage(InstallationState::ExtractingNatives);
                runner.check()?;
                runner.stage(InstallationState::DownloadingAssets);
                let assets = runner.wait(services.assets(
                    paths.clone(),
                    instance_id.clone(),
                    metadata.clone(),
                )?)?;
                runner.warning(assets.warning.clone());
                runner.check()?;
                runner.stage(InstallationState::Verifying);
                verify_components(
                    &paths, &instance, &metadata, &platform, &client, &libraries, &natives, &assets,
                )?;
                runner.check()?;
                // Cancellation and completion have one explicit linearization point.
                // No filesystem I/O runs while holding the progress mutex.
                runner
                    .control
                    .compare_exchange(RUNNING, COMMITTING, Ordering::SeqCst, Ordering::SeqCst)
                    .map_err(|_| "Installation cancelled")?;
                write_record(
                    &paths,
                    &instance_id,
                    &version,
                    InstallationState::Completed,
                    None,
                    Some(natives.directory.clone()),
                )?;
                Ok(InstallationResult {
                    instance_id: instance_id.clone(),
                    version_id: version.clone(),
                    client,
                    libraries,
                    natives,
                    assets,
                    status_file: paths.installation_state(&instance_id, &version)?,
                })
            })();
            let result = match result {
                Ok(result) => {
                    runner.stage(InstallationState::Completed);
                    Ok(result)
                }
                Err(message) => {
                    let failed_stage = runner
                        .progress
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .state;
                    let state = if runner.cancelled() {
                        InstallationState::Cancelled
                    } else {
                        InstallationState::Failed
                    };
                    let mut error = InstallationError {
                        stage: failed_stage,
                        message,
                    };
                    if owns_attempt {
                        if let Some(version) = &version_id {
                            if let Err(status_error) = write_record(
                                &paths,
                                &instance_id,
                                version,
                                state,
                                Some(error.clone()),
                                None,
                            ) {
                                error.message.push_str(&format!("; {status_error}"));
                            }
                        }
                    }
                    runner.stage(state);
                    runner
                        .progress
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .error = Some(error.clone());
                    eprintln!("{error}");
                    Err(error)
                }
            };
            runner.control.store(FINISHED, Ordering::SeqCst);
            drop(active);
            let _ = sender.send(result);
        })
        .map_err(|e| format!("Could not start vanilla installation: {e}"))?;
    Ok(InstallationTask {
        completed: Some(completed),
        progress,
        control,
    })
}
fn require_vanilla(instance: &Instance) -> Result<(), String> {
    if instance.loader.eq_ignore_ascii_case("vanilla") {
        Ok(())
    } else {
        Err(format!(
            "Unsupported operation: {} installation is not supported; only Vanilla instances can be installed",
            instance.loader
        ))
    }
}
fn write_record(
    paths: &LauncherPaths,
    id: &str,
    version: &str,
    state: InstallationState,
    error: Option<InstallationError>,
    native_directory: Option<PathBuf>,
) -> Result<(), String> {
    installations::write(
        paths,
        id,
        version,
        &InstallationRecord {
            instance_id: id.into(),
            version_id: version.into(),
            state,
            error,
            native_directory,
        },
    )
}
/// Component success already means checksum/size verification and safe extraction
/// succeeded. Reconcile those receipts against the required plans, then re-read the
/// instance so edits made during a long installation cannot publish stale completion.
fn verify_components(
    paths: &LauncherPaths,
    instance: &Instance,
    metadata: &MinecraftVersionMetadata,
    platform: &Platform,
    client: &DownloadResult,
    libraries: &LibrariesResult,
    natives: &NativesResult,
    assets: &AssetsResult,
) -> Result<(), String> {
    let current = load_instance(paths, &instance.id)?;
    require_vanilla(&current)?;
    if current.minecraft != instance.minecraft {
        return Err(
            "Instance Minecraft version changed during installation; retry the selected version"
                .into(),
        );
    }
    if client.path != paths.client_jar(&instance.id, &metadata.id)?.jar {
        return Err("Client result belongs to a different instance or version".into());
    }
    let expected = libraries::required_artifacts(paths, metadata, platform)?;
    if libraries
        .files
        .iter()
        .map(|f| &f.library)
        .ne(expected.iter())
    {
        return Err("Required library results are incomplete".into());
    }
    let expected = natives::required_natives(paths, metadata, platform)?;
    if natives
        .archives
        .iter()
        .map(|f| &f.library)
        .ne(expected.iter().map(|n| &n.library))
    {
        return Err("Required native results are incomplete".into());
    }
    let descriptor = metadata
        .asset_index
        .as_ref()
        .ok_or("Version has no asset index descriptor")?;
    let unique = assets
        .index
        .objects
        .values()
        .map(|o| &o.hash)
        .collect::<std::collections::HashSet<_>>()
        .len();
    if assets.index_path != paths.asset_index(&descriptor.id)?
        || assets.objects_downloaded + assets.objects_reused != unique
    {
        return Err("Required asset results are incomplete".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::minecraft::{http::DownloadResponse, version_metadata::Download};
    use ring::digest::{SHA1_FOR_LEGACY_USE_ONLY, digest};
    use serde_json::json;
    use std::{
        collections::BTreeMap,
        fs,
        io::{self, Cursor, Read, Write},
        sync::mpsc::Sender,
    };
    use zip::{ZipWriter, write::SimpleFileOptions};

    const ID: &str = "stable-instance-id";
    const VERSION: &str = "1.21.8";
    const ARTIFACT: &str = "test/ordinary/1/ordinary-1.jar";
    const NATIVE: &str = "test/native/1/native-1-natives-linux.jar";
    const CLIENT: &[u8] = b"official fixture client";
    const LIBRARY: &[u8] = b"ordinary library";
    const OBJECT: &[u8] = b"asset object";
    struct Temp(LauncherPaths);
    impl Temp {
        fn new() -> Self {
            let paths = LauncherPaths::at(std::env::temp_dir().join(format!(
                "chunk-installer-test-{}",
                crate::instances::new_id()
            )));
            assert!(paths.initialize().is_empty());
            let mut instance = crate::instance_creation::test_draft()
                .into_instance()
                .unwrap()
                .0;
            instance.id = ID.into();
            instance.name = "Display name / never used as a path".into();
            instance.minecraft = VERSION.into();
            instance.loader = "Vanilla".into();
            instance.loader_version = None;
            let target = paths.instance(ID).unwrap();
            fs::create_dir(&target.root).unwrap();
            fs::create_dir(&target.minecraft).unwrap();
            fs::write(
                target.metadata,
                serde_json::to_vec_pretty(&instance).unwrap(),
            )
            .unwrap();
            Self(paths)
        }
        fn change(&self, mutate: impl FnOnce(&mut Instance)) {
            let mut instance = load_instance(&self.0, ID).unwrap();
            mutate(&mut instance);
            fs::write(
                self.0.instance(ID).unwrap().metadata,
                serde_json::to_vec_pretty(&instance).unwrap(),
            )
            .unwrap();
        }
        fn record(&self) -> Option<InstallationRecord> {
            load_installation_record(&self.0, ID, VERSION).unwrap()
        }
        fn clean(&self) {
            fn visit(path: &std::path::Path) {
                for entry in fs::read_dir(path).unwrap() {
                    let path = entry.unwrap().path();
                    let name = path.file_name().unwrap().to_string_lossy();
                    assert!(
                        !name.ends_with(".part")
                            && !name.ends_with(".tmp")
                            && !name.starts_with(".extract-"),
                        "{}",
                        path.display()
                    );
                    if path.is_dir() {
                        visit(&path);
                    }
                }
            }
            visit(self.0.application_data());
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let root = fs::canonicalize(self.0.application_data()).unwrap();
            assert_eq!(
                root.parent(),
                Some(fs::canonicalize(std::env::temp_dir()).unwrap().as_path())
            );
            assert!(
                root.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("chunk-installer-test-")
            );
            fs::remove_dir_all(root).unwrap();
        }
    }
    fn sha(bytes: &[u8]) -> String {
        digest(&SHA1_FOR_LEGACY_USE_ONLY, bytes)
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
    fn descriptor(url: &str, path: Option<&str>, bytes: &[u8]) -> Download {
        Download {
            url: url.into(),
            sha1: Some(sha(bytes)),
            size: Some(bytes.len() as u64),
            path: path.map(str::to_owned),
        }
    }
    fn native_jar() -> Vec<u8> {
        let mut jar = ZipWriter::new(Cursor::new(Vec::new()));
        jar.start_file("libfixture.so", SimpleFileOptions::default())
            .unwrap();
        jar.write_all(b"native bytes").unwrap();
        jar.start_file("META-INF/MANIFEST.MF", SimpleFileOptions::default())
            .unwrap();
        jar.write_all(b"excluded").unwrap();
        jar.finish().unwrap().into_inner()
    }
    fn index() -> Vec<u8> {
        serde_json::to_vec(&json!({"virtual":true,"map_to_resources":true,"objects":{"sound/test.ogg":{"hash":sha(OBJECT),"size":OBJECT.len()}}})).unwrap()
    }
    fn fixture(native: &[u8]) -> MinecraftVersionMetadata {
        let mut metadata = version_metadata::parse_metadata(
            include_bytes!("fixtures/version_metadata_modern.json"),
            VERSION,
        )
        .unwrap();
        metadata.downloads.as_mut().unwrap().client = Some(descriptor(
            "https://piston-data.mojang.com/v1/objects/fixture/client.jar",
            None,
            CLIENT,
        ));
        metadata.libraries=serde_json::from_value(json!([
            {"name":"test:ordinary:1","downloads":{"artifact":descriptor("https://libraries.minecraft.net/ordinary.jar",Some(ARTIFACT),LIBRARY)}},
            {"name":"test:native:1","natives":{"linux":"natives-linux"},"extract":{"exclude":["META-INF/"]},
             "downloads":{"classifiers":{"natives-linux":descriptor("https://libraries.minecraft.net/native.jar",Some(NATIVE),native)}}},
            {"name":"test:windows-only:1","rules":[{"action":"allow","os":{"name":"windows"}}],"downloads":{"artifact":descriptor("https://libraries.minecraft.net/windows.jar",Some("windows.jar"),b"skip")}}
        ])).unwrap();
        metadata.asset_index=Some(serde_json::from_value(json!({"id":"installer-assets","url":"https://piston-meta.mojang.com/v1/assets.json","sha1":sha(&index()),"size":index().len()})).unwrap());
        metadata
    }
    fn platform() -> Platform {
        Platform {
            os: "linux".into(),
            arch: "x86_64".into(),
            version: "6.0".into(),
            features: BTreeMap::new(),
        }
    }
    fn response(bytes: &[u8]) -> DownloadResponse {
        DownloadResponse {
            reader: Box::new(Cursor::new(bytes.to_vec())),
            content_length: Some(bytes.len() as u64),
        }
    }
    #[derive(Clone)]
    struct Gate {
        started: Sender<()>,
        release: Arc<Mutex<Receiver<()>>>,
    }
    fn gate() -> (Gate, Receiver<()>, Sender<()>) {
        let (started, wait) = mpsc::channel();
        let (release, receiver) = mpsc::channel();
        (
            Gate {
                started,
                release: Arc::new(Mutex::new(receiver)),
            },
            wait,
            release,
        )
    }
    impl Gate {
        fn block(&self) {
            self.started.send(()).unwrap();
            self.release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .unwrap();
        }
    }
    struct GatedJob<T> {
        inner: Box<dyn Job<T>>,
        gate: Option<Gate>,
        cancel_observed: Option<Arc<std::sync::atomic::AtomicBool>>,
    }
    impl<T: Send> Job<T> for GatedJob<T> {
        fn poll(&mut self) -> Option<Result<T, String>> {
            let result = self.inner.poll();
            if result.is_some() {
                if let Some(gate) = self.gate.take() {
                    gate.block();
                }
            }
            result
        }
        fn cancel(&self) {
            self.inner.cancel();
            if let Some(flag) = &self.cancel_observed {
                flag.store(true, Ordering::SeqCst);
            }
        }
        fn snapshot(&mut self) -> WorkProgress {
            self.inner.snapshot()
        }
    }
    #[derive(Clone)]
    struct MockServices {
        fail: Option<InstallationState>,
        fail_metadata: bool,
        offline: bool,
        calls: Arc<Mutex<Vec<&'static str>>>,
        network: Arc<Mutex<Vec<String>>>,
        between: Option<Gate>,
        during_client: Option<Gate>,
        after_assets: Option<Gate>,
        cancel_observed: Arc<std::sync::atomic::AtomicBool>,
    }
    impl Default for MockServices {
        fn default() -> Self {
            Self {
                fail: None,
                fail_metadata: false,
                offline: false,
                calls: Default::default(),
                network: Default::default(),
                between: None,
                during_client: None,
                after_assets: None,
                cancel_observed: Default::default(),
            }
        }
    }
    impl MockServices {
        fn called(&self, name: &'static str, stage: InstallationState) -> Result<(), String> {
            self.calls.lock().unwrap().push(name);
            if self.fail == Some(stage) {
                Err(format!("mock failure at {stage:?}"))
            } else {
                Ok(())
            }
        }
        fn transport(&self) -> impl Fn(&str) -> Result<(), String> + Send + 'static {
            let network = self.network.clone();
            let offline = self.offline;
            move |url| {
                network.lock().unwrap().push(url.into());
                if offline {
                    Err("mock network offline".into())
                } else {
                    Ok(())
                }
            }
        }
    }
    impl Services for MockServices {
        fn platform(&self) -> Result<Platform, String> {
            Ok(platform())
        }
        fn manifest(&self, paths: LauncherPaths) -> Result<Box<dyn Job<ManifestResult>>, String> {
            self.called("manifest", InstallationState::Preparing)?;
            let transport = self.transport();
            Ok(Box::new(version_manifest::fetch_with_test_transport(
                paths,
                move || {
                    transport(version_manifest::MANIFEST_URL)?;
                    Ok(include_bytes!("fixtures/version_manifest.json").to_vec())
                },
            )?))
        }
        fn metadata(
            &self,
            paths: LauncherPaths,
            manifest: &VersionManifest,
            version: &str,
        ) -> Result<Box<dyn Job<MetadataResult>>, String> {
            self.calls.lock().unwrap().push("metadata");
            if self.fail_metadata {
                return Err("mock metadata failure".into());
            }
            let native = if self.fail == Some(InstallationState::ExtractingNatives) {
                b"invalid zip".to_vec()
            } else {
                native_jar()
            };
            let bytes = serde_json::to_vec(&fixture(&native)).unwrap();
            let transport = self.transport();
            Ok(Box::new(version_metadata::start_fetch(
                paths,
                manifest,
                version,
                false,
                move |url| {
                    transport(url)?;
                    Ok(bytes)
                },
            )?))
        }
        fn client(
            &self,
            paths: LauncherPaths,
            id: &str,
            metadata: MinecraftVersionMetadata,
        ) -> Result<Box<dyn Job<DownloadResult>>, String> {
            self.called("client", InstallationState::DownloadingClient)?;
            let version = metadata.id.clone();
            let transport = self.transport();
            let gate = self.during_client.clone();
            let job = download::start_with(
                paths,
                id,
                &version,
                false,
                move || Ok(metadata),
                move |url| {
                    transport(url)?;
                    if let Some(gate) = gate {
                        struct Reader {
                            gate: Option<Gate>,
                            bytes: Cursor<Vec<u8>>,
                        }
                        impl Read for Reader {
                            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                                if self.bytes.position() > 0 {
                                    if let Some(gate) = self.gate.take() {
                                        gate.block();
                                    }
                                }
                                let n = buffer.len().min(3);
                                self.bytes.read(&mut buffer[..n])
                            }
                        }
                        Ok(DownloadResponse {
                            reader: Box::new(Reader {
                                gate: Some(gate),
                                bytes: Cursor::new(CLIENT.to_vec()),
                            }),
                            content_length: Some(CLIENT.len() as u64),
                        })
                    } else {
                        Ok(response(CLIENT))
                    }
                },
            )?;
            Ok(Box::new(GatedJob {
                inner: client_job(job),
                gate: self.between.clone(),
                cancel_observed: Some(self.cancel_observed.clone()),
            }))
        }
        fn libraries(
            &self,
            paths: LauncherPaths,
            metadata: MinecraftVersionMetadata,
            platform: Platform,
        ) -> Result<Box<dyn Job<LibrariesResult>>, String> {
            self.called("libraries", InstallationState::DownloadingLibraries)?;
            let transport = self.transport();
            Ok(Box::new(libraries::artifacts_with_test_transport(
                paths,
                metadata,
                platform,
                move |url| {
                    transport(url)?;
                    assert!(!url.ends_with("native.jar"));
                    Ok(response(LIBRARY))
                },
            )?))
        }
        fn natives(
            &self,
            paths: LauncherPaths,
            id: String,
            metadata: MinecraftVersionMetadata,
            p: Platform,
        ) -> Result<Box<dyn Job<NativesResult>>, String> {
            self.called("natives", InstallationState::DownloadingNatives)?;
            let transport = self.transport();
            let native = if self.fail == Some(InstallationState::ExtractingNatives) {
                b"invalid zip".to_vec()
            } else {
                native_jar()
            };
            Ok(Box::new(natives::start_with(
                paths,
                id,
                metadata,
                move || Ok(p),
                move |url| {
                    transport(url)?;
                    Ok(response(&native))
                },
            )?))
        }
        fn assets(
            &self,
            paths: LauncherPaths,
            id: String,
            metadata: MinecraftVersionMetadata,
        ) -> Result<Box<dyn Job<AssetsResult>>, String> {
            self.called("assets", InstallationState::DownloadingAssets)?;
            let transport = self.transport();
            let object_transport = self.transport();
            let change = self.fail == Some(InstallationState::Verifying);
            let instance = paths.instance(&id)?.metadata;
            let job = assets::start_with(
                paths,
                metadata,
                AssetOptions {
                    instance_id: Some(id),
                    ..Default::default()
                },
                move |url| {
                    transport(url)?;
                    if change {
                        let mut data: Instance =
                            serde_json::from_slice(&fs::read(&instance).unwrap()).unwrap();
                        data.minecraft = "1.21.7".into();
                        fs::write(instance, serde_json::to_vec(&data).unwrap()).unwrap();
                    }
                    Ok(response(&index()))
                },
                move |url| {
                    object_transport(url)?;
                    Ok(response(OBJECT))
                },
            )?;
            Ok(Box::new(GatedJob {
                inner: Box::new(job),
                gate: self.after_assets.clone(),
                cancel_observed: None,
            }))
        }
    }
    fn start(temp: &Temp, services: MockServices) -> InstallationTask {
        start_with(temp.0.clone(), ID.into(), services).unwrap()
    }
    fn finish(
        mut task: InstallationTask,
    ) -> (
        Result<InstallationResult, InstallationError>,
        InstallationProgress,
    ) {
        let result = task
            .completed
            .take()
            .unwrap()
            .recv_timeout(Duration::from_secs(15))
            .unwrap();
        (result, task.progress())
    }
    fn stages() -> Vec<InstallationState> {
        use InstallationState::*;
        vec![
            NotInstalled,
            Preparing,
            DownloadingClient,
            DownloadingLibraries,
            DownloadingNatives,
            ExtractingNatives,
            DownloadingAssets,
            Verifying,
            Completed,
        ]
    }

    #[test]
    fn success_runs_real_component_services_in_order_and_persists_completion() {
        let temp = Temp::new();
        assert!(temp.record().is_none());
        let metadata_before = fs::read(temp.0.instance(ID).unwrap().metadata).unwrap();
        let services = MockServices::default();
        let calls = services.calls.clone();
        let network = services.network.clone();
        let (result, p) = finish(start(&temp, services));
        let result = result.unwrap();
        assert_eq!(p.stages, stages());
        assert_eq!(p.state, InstallationState::Completed);
        assert!(p.error.is_none());
        assert_eq!(p.instance_id, ID);
        assert_eq!(p.version_id.as_deref(), Some(VERSION));
        assert_eq!(
            *calls.lock().unwrap(),
            vec![
                "manifest",
                "metadata",
                "client",
                "libraries",
                "natives",
                "assets"
            ]
        );
        let urls = network.lock().unwrap();
        assert!(
            urls.iter()
                .position(|u| u.ends_with("ordinary.jar"))
                .unwrap()
                < urls.iter().position(|u| u.ends_with("native.jar")).unwrap()
        );
        assert_eq!(urls.iter().filter(|u| u.ends_with("native.jar")).count(), 1);
        assert_eq!(result.libraries.files.len(), 1);
        assert_eq!(result.natives.archives.len(), 1);
        assert_eq!(fs::read(result.client.path).unwrap(), CLIENT);
        assert_eq!(
            fs::read(result.natives.directory.join("libfixture.so")).unwrap(),
            b"native bytes"
        );
        assert!(!result.natives.directory.join("META-INF").exists());
        assert_eq!(
            fs::read(
                result
                    .assets
                    .resources_directory
                    .unwrap()
                    .join("sound/test.ogg")
            )
            .unwrap(),
            OBJECT
        );
        assert_eq!(temp.record().unwrap().state, InstallationState::Completed);
        assert_eq!(
            fs::read(temp.0.instance(ID).unwrap().metadata).unwrap(),
            metadata_before
        );
        temp.clean();
    }

    #[test]
    fn offline_retry_reuses_client_libraries_native_generation_and_assets() {
        let temp = Temp::new();
        let first = finish(start(&temp, MockServices::default())).0.unwrap();
        let native = first.natives.directory;
        let shared = temp.0.library_file(NATIVE).unwrap();
        let modified = fs::metadata(&shared).unwrap().modified().unwrap();
        let services = MockServices {
            offline: true,
            ..Default::default()
        };
        let network = services.network.clone();
        let (result, p) = finish(start(&temp, services));
        let result = result.unwrap();
        assert_eq!(p.stages, stages());
        assert!(!p.warnings.is_empty());
        assert!(result.client.reused);
        assert!(result.libraries.files.iter().all(|f| f.file.reused));
        assert!(result.natives.archives.iter().all(|f| f.file.reused));
        assert!(result.natives.extraction_reused);
        assert_eq!(result.natives.directory, native);
        assert_eq!(result.assets.objects_reused, 1);
        assert_eq!(
            *network.lock().unwrap(),
            vec![version_manifest::MANIFEST_URL]
        );
        assert_eq!(fs::metadata(shared).unwrap().modified().unwrap(), modified);
        temp.clean();
    }

    #[test]
    fn each_failed_stage_is_reported_and_never_marked_complete() {
        use InstallationState::*;
        for stage in [
            Preparing,
            DownloadingClient,
            DownloadingLibraries,
            DownloadingNatives,
            ExtractingNatives,
            DownloadingAssets,
            Verifying,
        ] {
            let temp = Temp::new();
            let services = MockServices {
                fail: Some(stage),
                ..Default::default()
            };
            let (result, p) = finish(start(&temp, services));
            let error = result.unwrap_err();
            assert_eq!(error.stage, stage, "{}", error);
            assert_eq!(p.state, Failed);
            assert_eq!(p.error, Some(error));
            assert!(!p.stages.contains(&Completed));
            let record = temp.record().unwrap();
            assert_eq!(record.state, Failed);
            assert!(record.native_directory.is_none());
            if stage == ExtractingNatives {
                assert!(p.stages.contains(&ExtractingNatives));
                assert!(temp.0.library_file(NATIVE).unwrap().is_file());
            }
            temp.clean();
        }
    }

    #[test]
    fn failed_asset_stage_retries_using_verified_shared_files_and_native_output() {
        let temp = Temp::new();
        let services = MockServices {
            fail: Some(InstallationState::DownloadingAssets),
            ..Default::default()
        };
        let (result, _) = finish(start(&temp, services));
        assert!(result.is_err());
        let bytes = fs::read(temp.0.library_file(NATIVE).unwrap()).unwrap();
        let ordinary = fs::read(temp.0.library_file(ARTIFACT).unwrap()).unwrap();
        let services = MockServices::default();
        let network = services.network.clone();
        let result = finish(start(&temp, services)).0.unwrap();
        assert!(result.client.reused);
        assert!(result.libraries.files[0].file.reused);
        assert!(result.natives.extraction_reused);
        let urls = network.lock().unwrap();
        assert!(!urls.iter().any(|u| u.ends_with("client.jar")
            || u.ends_with("ordinary.jar")
            || u.ends_with("native.jar")));
        assert_eq!(
            fs::read(temp.0.library_file(NATIVE).unwrap()).unwrap(),
            bytes
        );
        assert_eq!(
            fs::read(temp.0.library_file(ARTIFACT).unwrap()).unwrap(),
            ordinary
        );
        assert_eq!(temp.record().unwrap().state, InstallationState::Completed);
        temp.clean();
    }

    #[test]
    fn failures_invalidate_previous_completed_status_without_deleting_resources() {
        let temp = Temp::new();
        let first = finish(start(&temp, MockServices::default())).0.unwrap();
        let shared = fs::read(temp.0.library_file(ARTIFACT).unwrap()).unwrap();
        let (result, p) = finish(start(
            &temp,
            MockServices {
                fail: Some(InstallationState::DownloadingClient),
                ..Default::default()
            },
        ));
        assert!(result.is_err());
        assert_eq!(p.state, InstallationState::Failed);
        assert_eq!(temp.record().unwrap().state, InstallationState::Failed);
        assert_eq!(fs::read(first.client.path).unwrap(), CLIENT);
        assert!(first.natives.directory.join("libfixture.so").is_file());
        assert_eq!(
            fs::read(temp.0.library_file(ARTIFACT).unwrap()).unwrap(),
            shared
        );
        temp.clean();
    }

    #[test]
    fn cancellation_between_stages_preserves_verified_client_and_schedules_nothing_else() {
        let temp = Temp::new();
        let (gate, started, release) = gate();
        let services = MockServices {
            between: Some(gate),
            ..Default::default()
        };
        let calls = services.calls.clone();
        let mut task = start(&temp, services);
        started.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(task.try_complete().is_none());
        assert_eq!(task.progress().state, InstallationState::DownloadingClient);
        assert_ne!(temp.record().unwrap().state, InstallationState::Completed);
        assert!(task.cancel());
        release.send(()).unwrap();
        let (result, p) = finish(task);
        assert!(result.is_err());
        assert_eq!(p.state, InstallationState::Cancelled);
        assert_eq!(
            *calls.lock().unwrap(),
            vec!["manifest", "metadata", "client"]
        );
        assert!(!p.stages.contains(&InstallationState::DownloadingLibraries));
        assert_eq!(temp.record().unwrap().state, InstallationState::Cancelled);
        assert_eq!(
            fs::read(temp.0.client_jar(ID, VERSION).unwrap().jar).unwrap(),
            CLIENT
        );
        assert!(finish(start(&temp, MockServices::default())).0.is_ok());
        temp.clean();
    }

    #[test]
    fn cancellation_during_client_download_reports_progress_and_drains_cleanup() {
        let temp = Temp::new();
        let (gate, started, release) = gate();
        let services = MockServices {
            during_client: Some(gate),
            ..Default::default()
        };
        let observed = services.cancel_observed.clone();
        let mut task = start(&temp, services);
        started.recv_timeout(Duration::from_secs(5)).unwrap();
        // Worker progress snapshots are copied asynchronously; wait for the forwarded bytes.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let p = task.progress();
            if p.downloaded_bytes == 3 {
                assert_eq!(p.files_total, Some(1));
                assert_eq!(p.total_bytes, Some(CLIENT.len() as u64));
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(task.try_complete().is_none());
        assert!(task.cancel());
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !observed.load(Ordering::SeqCst) {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        release.send(()).unwrap();
        let (_, p) = finish(task);
        assert_eq!(p.state, InstallationState::Cancelled);
        assert!(!p.stages.contains(&InstallationState::Completed));
        assert!(!temp.0.client_jar(ID, VERSION).unwrap().jar.exists());
        temp.clean();
        assert!(finish(start(&temp, MockServices::default())).0.is_ok());
    }

    #[test]
    fn fabric_forge_quilt_and_unknown_loaders_are_rejected_before_network() {
        for loader in ["Fabric", "Forge", "Quilt", "NeoForge", "unknown"] {
            let temp = Temp::new();
            temp.change(|i| i.loader = loader.to_owned().into());
            let services = MockServices::default();
            let calls = services.calls.clone();
            let (result, p) = finish(start(&temp, services));
            let error = result.unwrap_err();
            assert_eq!(error.stage, InstallationState::Preparing);
            assert!(error.message.contains("only Vanilla"));
            assert_eq!(p.state, InstallationState::Failed);
            assert!(calls.lock().unwrap().is_empty());
            temp.clean();
        }
    }

    #[test]
    fn missing_or_mismatched_instance_and_metadata_errors_do_not_download() {
        let temp = Temp::new();
        let services = MockServices::default();
        let calls = services.calls.clone();
        let (result, _) = finish(start_with(temp.0.clone(), "missing".into(), services).unwrap());
        assert!(
            result
                .unwrap_err()
                .message
                .contains("Could not load instance")
        );
        assert!(calls.lock().unwrap().is_empty());
        temp.change(|i| i.id = "different-id".into());
        assert!(
            finish(start(&temp, MockServices::default()))
                .0
                .unwrap_err()
                .message
                .contains("does not match")
        );
        temp.clean();
    }

    #[test]
    fn metadata_failure_and_corrupt_status_are_reported() {
        let temp = Temp::new();
        let error = finish(start(
            &temp,
            MockServices {
                fail_metadata: true,
                ..Default::default()
            },
        ))
        .0
        .unwrap_err();
        assert_eq!(error.stage, InstallationState::Preparing);
        assert!(error.message.contains("metadata failure"));
        let path = temp.0.installation_state(ID, VERSION).unwrap();
        fs::write(&path, b"invalid JSON").unwrap();
        assert!(load_installation_record(&temp.0, ID, VERSION).is_err());
        assert!(finish(start(&temp, MockServices::default())).0.is_ok());
        temp.clean();
    }

    #[test]
    fn simultaneous_coordinators_do_not_overwrite_each_others_status() {
        let temp = Temp::new();
        let (gate, started, release) = gate();
        let first = start(
            &temp,
            MockServices {
                between: Some(gate),
                ..Default::default()
            },
        );
        started.recv_timeout(Duration::from_secs(5)).unwrap();
        let second = finish(start(&temp, MockServices::default()));
        assert!(
            second
                .0
                .unwrap_err()
                .message
                .contains("already in progress")
        );
        assert_eq!(temp.record().unwrap().state, InstallationState::Preparing);
        release.send(()).unwrap();
        assert!(finish(first).0.is_ok());
        assert_eq!(temp.record().unwrap().state, InstallationState::Completed);
        temp.clean();
    }

    #[test]
    fn record_publication_failure_never_produces_completed_state() {
        let temp = Temp::new();
        temp.0.prepare_version_directory(ID, VERSION).unwrap();
        fs::create_dir(temp.0.installation_state(ID, VERSION).unwrap()).unwrap();
        let services = MockServices::default();
        let calls = services.calls.clone();
        let (result, p) = finish(start(&temp, services));
        assert!(result.unwrap_err().message.contains("installation status"));
        assert_eq!(p.state, InstallationState::Failed);
        assert!(calls.lock().unwrap().is_empty());
        assert!(load_installation_record(&temp.0, ID, VERSION).is_err());
        temp.clean();
    }
    #[test]
    fn final_status_failure_preserves_all_successful_components() {
        let temp = Temp::new();
        let (gate, started, release) = gate();
        let task = start(
            &temp,
            MockServices {
                after_assets: Some(gate),
                ..Default::default()
            },
        );
        started.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(temp.record().unwrap().state, InstallationState::Preparing);
        let marker = temp.0.installation_state(ID, VERSION).unwrap();
        fs::remove_file(&marker).unwrap();
        fs::create_dir(&marker).unwrap();
        release.send(()).unwrap();
        let (result, progress) = finish(task);
        assert_eq!(result.unwrap_err().stage, InstallationState::Verifying);
        assert_eq!(progress.state, InstallationState::Failed);
        assert!(!progress.stages.contains(&InstallationState::Completed));
        assert_eq!(
            fs::read(temp.0.client_jar(ID, VERSION).unwrap().jar).unwrap(),
            CLIENT
        );
        assert_eq!(
            fs::read(temp.0.library_file(ARTIFACT).unwrap()).unwrap(),
            LIBRARY
        );
        assert_eq!(
            fs::read(temp.0.asset_object(&sha(OBJECT)).unwrap()).unwrap(),
            OBJECT
        );
        temp.clean();
        fs::remove_dir(marker).unwrap();
        let result = finish(start(&temp, MockServices::default())).0.unwrap();
        assert!(result.client.reused && result.natives.extraction_reused);
    }

    #[test]
    fn selected_version_is_used_and_missing_game_directory_is_recreated() {
        let temp = Temp::new();
        fs::remove_dir(temp.0.instance(ID).unwrap().minecraft).unwrap();
        let result = finish(start(&temp, MockServices::default())).0.unwrap();
        assert_eq!(result.version_id, VERSION);
        assert_eq!(result.instance_id, ID);
        let bytes = fs::read(temp.0.instance(ID).unwrap().metadata).unwrap();
        temp.change(|i| i.minecraft = "unknown-official-version".into());
        let (result, progress) = finish(start(&temp, MockServices::default()));
        assert_eq!(progress.state, InstallationState::Failed);
        assert!(
            result
                .unwrap_err()
                .message
                .contains("Unknown Minecraft version")
        );
        // The completed receipt for another version remains associated with that version.
        assert_eq!(temp.record().unwrap().state, InstallationState::Completed);
        fs::write(temp.0.instance(ID).unwrap().metadata, bytes).unwrap();
        temp.clean();
    }
}
