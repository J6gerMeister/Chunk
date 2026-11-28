//! Official Temurin releases and transactional managed Java installation. No UI.
use super::{
    archive::{self, Format, Manifest},
    download::{self, ActiveDownload, DownloadPhase, DownloadProgress, FileChecksum},
    http,
    java::{self, JavaArchitecture, RuntimeInfo},
};
use crate::storage::paths::{LauncherPaths, require_directory};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
};
pub const SUPPORTED_MAJORS: &[u32] = &[8, 17, 21];
const MAX_API_BYTES: u64 = 8 * 1024 * 1024;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum JavaOs {
    Windows,
    Linux,
    Mac,
}
impl JavaOs {
    fn api(self) -> &'static str {
        match self {
            Self::Windows => "windows",
            Self::Linux => "linux",
            Self::Mac => "mac",
        }
    }
    fn format(self) -> Format {
        if self == Self::Windows {
            Format::Zip
        } else {
            Format::TarGz
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum JavaArch {
    X64,
    Arm64,
}
impl JavaArch {
    fn api(self) -> &'static str {
        match self {
            Self::X64 => "x64",
            Self::Arm64 => "aarch64",
        }
    }
    fn runtime(self) -> JavaArchitecture {
        match self {
            Self::X64 => JavaArchitecture::X86_64,
            Self::Arm64 => JavaArchitecture::Aarch64,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImageType {
    Jre,
    Jdk,
}
impl ImageType {
    fn api(self) -> &'static str {
        match self {
            Self::Jre => "jre",
            Self::Jdk => "jdk",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeRequest {
    pub major: u32,
    pub os: JavaOs,
    pub arch: JavaArch,
    pub image: ImageType,
}
impl RuntimeRequest {
    pub fn host(major: u32) -> Result<Self, String> {
        let os = match std::env::consts::OS {
            "windows" => JavaOs::Windows,
            "linux" => JavaOs::Linux,
            "macos" => JavaOs::Mac,
            _ => return Err("Unsupported Temurin operating system".into()),
        };
        let arch = match super::libraries::normalize_arch(std::env::consts::ARCH) {
            "x86_64" => JavaArch::X64,
            "aarch64" => JavaArch::Arm64,
            _ => return Err("Temurin installation currently supports x64 and ARM64".into()),
        };
        let request = Self {
            major,
            os,
            arch,
            image: ImageType::Jre,
        };
        request.validate()?;
        Ok(request)
    }
    fn accepts(self, other: Self) -> bool {
        self.major == other.major
            && self.os == other.os
            && self.arch == other.arch
            && (self.image == ImageType::Jre || other.image == ImageType::Jdk)
    }
    fn validate(self) -> Result<(), String> {
        if SUPPORTED_MAJORS.contains(&self.major) {
            Ok(())
        } else {
            Err("Temurin installation supports Java 8, 17 and 21 initially".into())
        }
    }
    fn validate_host(self) -> Result<(), String> {
        self.validate()?;
        let host = Self::host(self.major)?;
        if self.os != host.os || self.arch != host.arch {
            return Err("Cannot verify a Java runtime for another operating system or architecture on this host".into());
        }
        Ok(())
    }
    pub fn api_url(self) -> Result<String, String> {
        self.validate()?;
        Ok(format!(
            "https://api.adoptium.net/v3/assets/latest/{}/hotspot?architecture={}&os={}&image_type={}&vendor=eclipse&release_type=ga",
            self.major,
            self.arch.api(),
            self.os.api(),
            self.image.api()
        ))
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemurinPackage {
    pub name: String,
    pub link: String,
    pub checksum: String,
    pub size: u64,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemurinRelease {
    pub request: RuntimeRequest,
    pub release_name: String,
    pub java_version: String,
    pub package: TemurinPackage,
}
impl TemurinRelease {
    pub fn id(&self) -> String {
        format!(
            "temurin-{}-{}-{}-{}-{}",
            self.request.major,
            self.request.os.api(),
            self.request.arch.api(),
            self.request.image.api(),
            self.package.checksum.to_ascii_lowercase()
        )
    }
    fn validate(&self) -> Result<(), String> {
        self.request.validate()?;
        if self.release_name.trim().is_empty() || self.release_name.len() > 200 {
            return Err("Invalid Temurin release name".into());
        }
        let version = java::parse_java_version(&self.java_version)?;
        if version.major != self.request.major || version.pre_release {
            return Err("Temurin release does not match the requested stable Java major".into());
        }
        FileChecksum::sha256(&self.package.checksum)?;
        let name = archive::relative(&self.package.name)?;
        if name.components().count() != 1
            || !self
                .package
                .name
                .ends_with(&format!(".{}", self.request.os.format().extension()))
        {
            return Err("Incorrect Temurin archive format for platform".into());
        }
        if self.package.size == 0 || self.package.size > 1024 * 1024 * 1024 {
            return Err("Temurin archive size is missing or excessive".into());
        }
        http::validate_temurin_url(&self.package.link, false)?;
        let uri: ureq::http::Uri = self
            .package
            .link
            .parse()
            .map_err(|_| "Invalid package URL")?;
        if !uri.path().starts_with(&format!(
            "/adoptium/temurin{}-binaries/releases/download/",
            self.request.major
        )) || !uri.path().ends_with(&format!("/{}", self.package.name))
        {
            return Err("Temurin package URL does not match release metadata".into());
        }
        Ok(())
    }
}
#[derive(Deserialize)]
struct Asset {
    vendor: String,
    release_name: String,
    version: AssetVersion,
    binary: Binary,
}
#[derive(Deserialize)]
struct AssetVersion {
    major: u32,
    openjdk_version: String,
}
#[derive(Deserialize)]
struct Binary {
    architecture: String,
    os: String,
    image_type: String,
    jvm_impl: String,
    heap_size: String,
    package: TemurinPackage,
}
pub fn parse_releases(
    bytes: &[u8],
    request: RuntimeRequest,
) -> Result<Vec<TemurinRelease>, String> {
    request.validate()?;
    if bytes.len() as u64 > MAX_API_BYTES {
        return Err("Adoptium response exceeds 8 MiB".into());
    }
    let assets: Vec<Asset> = serde_json::from_slice(bytes)
        .map_err(|e| format!("Invalid Adoptium release metadata: {e}"))?;
    let mut result = Vec::new();
    for asset in assets {
        if asset.vendor != "eclipse"
            || asset.version.major != request.major
            || asset.binary.os != request.os.api()
            || asset.binary.architecture != request.arch.api()
            || asset.binary.image_type != request.image.api()
            || asset.binary.jvm_impl != "hotspot"
            || asset.binary.heap_size != "normal"
        {
            continue;
        }
        let mut release = TemurinRelease {
            request,
            release_name: asset.release_name,
            java_version: asset.version.openjdk_version,
            package: asset.binary.package,
        };
        release.package.checksum.make_ascii_lowercase();
        release.validate()?;
        if !result
            .iter()
            .any(|r: &TemurinRelease| r.id() == release.id())
        {
            result.push(release);
        }
    }
    if result.is_empty() {
        return Err(format!(
            "No official Temurin {} release is available for Java {} / {} / {}",
            request.image.api(),
            request.major,
            request.os.api(),
            request.arch.api()
        ));
    }
    result.sort_by(|a, b| {
        java::parse_java_version(&b.java_version)
            .unwrap()
            .components
            .cmp(
                &java::parse_java_version(&a.java_version)
                    .unwrap()
                    .components,
            )
            .then_with(|| a.id().cmp(&b.id()))
    });
    Ok(result)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Resolving,
    Downloading,
    Extracting,
    Verifying,
    Removing,
    Completed,
    Failed,
    Cancelled,
}
#[derive(Clone, Debug)]
pub struct RuntimeProgress {
    pub phase: Phase,
    pub download: DownloadProgress,
    pub extracted_files: usize,
    pub extracted_bytes: u64,
    pub error: Option<String>,
}
struct State {
    phase: Phase,
    files: usize,
    bytes: u64,
    error: Option<String>,
}
struct Control {
    state: AtomicU8,
    cancelled: AtomicBool,
}
impl Control {
    fn check(&self) -> Result<(), String> {
        if self.state.load(Ordering::SeqCst) == 1 {
            return Err("Java operation cancelled".into());
        }
        archive::check_cancel(&self.cancelled)
    }
    fn commit(&self) -> Result<(), String> {
        match self
            .state
            .compare_exchange(0, 2, Ordering::SeqCst, Ordering::SeqCst)
        {
            Ok(_) | Err(2) => Ok(()),
            _ => Err("Java operation cancelled".into()),
        }
    }
}
pub struct RuntimeTask<T> {
    completed: Option<Receiver<Result<T, String>>>,
    state: Arc<Mutex<State>>,
    download: Arc<Mutex<DownloadProgress>>,
    control: Arc<Control>,
}
impl<T> RuntimeTask<T> {
    pub fn try_complete(&mut self) -> Option<Result<T, String>> {
        let result = match self.completed.as_ref()?.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => {
                Err("Java installation worker stopped unexpectedly".into())
            }
        };
        self.completed = None;
        Some(result)
    }
    pub fn progress(&self) -> RuntimeProgress {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        RuntimeProgress {
            phase: state.phase,
            download: self
                .download
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
            extracted_files: state.files,
            extracted_bytes: state.bytes,
            error: state.error.clone(),
        }
    }
    /// Cancellation is accepted until publishing/removal begins; active transfers
    /// and extraction finish cleanup before their terminal result is returned.
    pub fn cancel(&self) -> bool {
        if self
            .control
            .state
            .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            self.control.cancelled.store(true, Ordering::SeqCst);
            true
        } else {
            false
        }
    }
}
impl<T> Drop for RuntimeTask<T> {
    fn drop(&mut self) {
        self.cancel();
    }
}
fn start<T: Send + 'static>(
    work: impl FnOnce(&Control, &Mutex<State>, &Mutex<DownloadProgress>) -> Result<T, String>
    + Send
    + 'static,
) -> Result<RuntimeTask<T>, String> {
    let state = Arc::new(Mutex::new(State {
        phase: Phase::Resolving,
        files: 0,
        bytes: 0,
        error: None,
    }));
    let download = Arc::new(Mutex::new(DownloadProgress {
        phase: DownloadPhase::Preparing,
        downloaded_bytes: 0,
        total_bytes: None,
    }));
    let control = Arc::new(Control {
        state: AtomicU8::new(0),
        cancelled: AtomicBool::new(false),
    });
    let (s, d, c) = (state.clone(), download.clone(), control.clone());
    let (sender, completed) = mpsc::channel();
    std::thread::Builder::new()
        .name("chunk-managed-java".into())
        .spawn(move || {
            let result = c.check().and_then(|_| work(&c, &s, &d)).and_then(|value| {
                c.commit()?;
                Ok(value)
            });
            {
                let mut s = s.lock().unwrap_or_else(|e| e.into_inner());
                s.phase = if result.is_ok() {
                    Phase::Completed
                } else if c.state.load(Ordering::SeqCst) == 1 || c.cancelled.load(Ordering::Relaxed)
                {
                    Phase::Cancelled
                } else {
                    Phase::Failed
                };
                s.error = result.as_ref().err().cloned();
            }
            if let Err(error) = &result {
                eprintln!("Managed Java operation failed: {error}");
            }
            c.state.store(3, Ordering::SeqCst);
            let _ = sender.send(result);
        })
        .map_err(|e| format!("Could not start managed Java operation: {e}"))?;
    Ok(RuntimeTask {
        completed: Some(completed),
        state,
        download,
        control,
    })
}
fn phase(state: &Mutex<State>, phase: Phase) {
    state.lock().unwrap_or_else(|e| e.into_inner()).phase = phase;
}
trait Services: Send + Sync + 'static {
    fn metadata(&self, request: RuntimeRequest) -> Result<Vec<u8>, String> {
        http::get_adoptium_json(&request.api_url()?, MAX_API_BYTES)
    }
    fn download(&self, url: &str) -> Result<http::DownloadResponse, String> {
        http::get_temurin_archive(url)
    }
    fn inspect(&self, path: PathBuf, cancelled: &AtomicBool) -> RuntimeInfo {
        java::inspect_managed_executable(path, cancelled)
    }
}
struct OfficialServices;
impl Services for OfficialServices {}
pub fn fetch_releases(request: RuntimeRequest) -> Result<RuntimeTask<Vec<TemurinRelease>>, String> {
    request.validate()?;
    start(move |control, _, _| {
        let bytes = OfficialServices.metadata(request)?;
        control.check()?;
        parse_releases(&bytes, request)
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Record {
    schema: u32,
    distribution: String,
    id: String,
    release: TemurinRelease,
    executable: String,
    files: Manifest,
}
#[derive(Clone, Debug)]
pub struct ManagedRuntime {
    pub id: String,
    pub root: PathBuf,
    pub release: TemurinRelease,
    pub runtime: RuntimeInfo,
}
#[derive(Debug)]
pub struct ManagedRuntimes {
    pub runtimes: Vec<ManagedRuntime>,
    pub warnings: Vec<String>,
}
#[derive(Debug)]
pub struct InstallResult {
    pub runtime: ManagedRuntime,
    pub reused: bool,
    pub archive_reused: Option<bool>,
}
pub fn list_managed_runtimes(paths: LauncherPaths) -> Result<RuntimeTask<ManagedRuntimes>, String> {
    start(move |c, _, _| list_with(&paths, c, &OfficialServices))
}
pub fn installed_major(
    paths: LauncherPaths,
    request: RuntimeRequest,
) -> Result<RuntimeTask<Option<ManagedRuntime>>, String> {
    request.validate()?;
    start(move |c, _, _| {
        Ok(list_with(&paths, c, &OfficialServices)?
            .runtimes
            .into_iter()
            .find(|r| request.accepts(r.release.request) && r.runtime.usable))
    })
}
pub fn install_runtime(
    paths: LauncherPaths,
    request: RuntimeRequest,
) -> Result<RuntimeTask<InstallResult>, String> {
    request.validate_host()?;
    install_with(paths, request, None, Arc::new(OfficialServices))
}
pub fn install_release(
    paths: LauncherPaths,
    mut release: TemurinRelease,
) -> Result<RuntimeTask<InstallResult>, String> {
    release.package.checksum.make_ascii_lowercase();
    release.validate()?;
    release.request.validate_host()?;
    install_with(
        paths,
        release.request,
        Some(release),
        Arc::new(OfficialServices),
    )
}
fn install_with(
    paths: LauncherPaths,
    request: RuntimeRequest,
    selected: Option<TemurinRelease>,
    services: Arc<dyn Services>,
) -> Result<RuntimeTask<InstallResult>, String> {
    request.validate()?;
    start(move |control, state, progress| {
        control.check()?;
        if selected.is_none() {
            let existing = list_with(&paths, control, services.as_ref())?;
            if let Some(runtime) = existing
                .runtimes
                .into_iter()
                .filter(|r| request.accepts(r.release.request) && r.runtime.usable)
                .max_by(|a, b| {
                    a.runtime
                        .version
                        .as_ref()
                        .unwrap()
                        .components
                        .cmp(&b.runtime.version.as_ref().unwrap().components)
                })
            {
                return Ok(InstallResult {
                    runtime,
                    reused: true,
                    archive_reused: None,
                });
            }
        }
        let release = match selected {
            Some(release) => release,
            None => parse_releases(&services.metadata(request)?, request)?
                .into_iter()
                .next()
                .ok_or("No Temurin release available")?,
        };
        release.validate()?;
        control.check()?;
        let id = release.id();
        let root = paths.managed_java(&id)?;
        paths.prepare_java_storage()?;
        let _active = ActiveDownload::acquire(&root)?;
        if fs::symlink_metadata(&root).is_ok() {
            let record = read_record(&paths, &id)?;
            if record.release != release {
                return Err(
                    "Existing managed runtime has conflicting metadata; it was preserved".into(),
                );
            }
            let runtime = verify_record(&root, &record, control, services.as_ref())?;
            return Ok(InstallResult {
                runtime: ManagedRuntime {
                    id,
                    root,
                    release,
                    runtime,
                },
                reused: true,
                archive_reused: None,
            });
        }
        let archive_path = paths.java_archive(&id, release.request.os.format().extension())?;
        let _archive_active = ActiveDownload::acquire(&archive_path)?;
        phase(state, Phase::Downloading);
        let file = download::transfer_with_checksum(
            &archive_path,
            &super::version_metadata::Download {
                url: release.package.link.clone(),
                sha1: None,
                size: Some(release.package.size),
                path: None,
            },
            false,
            progress,
            &control.cancelled,
            |url| services.download(url),
            |_| Ok(()),
            Some(FileChecksum::sha256(&release.package.checksum)?),
        )?;
        control.check()?;
        let staging = paths
            .java_downloads()
            .join(format!(".install-{}", crate::instances::new_id()));
        fs::create_dir(&staging).map_err(|e| e.to_string())?;
        let mut claimed = false;
        let result = (|| {
            phase(state, Phase::Extracting);
            archive::extract(
                &archive_path,
                release.request.os.format(),
                &staging,
                &control.cancelled,
                |files, bytes| {
                    let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
                    s.files = files;
                    s.bytes = bytes;
                },
            )?;
            phase(state, Phase::Verifying);
            control.check()?;
            let files = archive::manifest(&staging, &control.cancelled)?;
            let executable = locate_executable(&files, &release)?;
            let mut runtime = services.inspect(staging.join(&executable), &control.cancelled);
            verify_probe(&runtime, &release)?;
            control.check()?;
            let files = files
                .into_iter()
                .map(|(name, value)| (format!("payload/{name}"), value))
                .collect();
            let record = Record {
                schema: 1,
                distribution: "Eclipse Temurin".into(),
                id: id.clone(),
                release: release.clone(),
                executable: format!("payload/{executable}"),
                files,
            };
            control.commit()?;
            // Exclusive ownership prevents overwriting even an existing empty directory.
            fs::create_dir(&root).map_err(|e| {
                format!("Managed Java destination already exists or is inaccessible: {e}")
            })?;
            claimed = true;
            let payload = root.join("payload");
            fs::rename(&staging, &payload)
                .map_err(|e| format!("Could not publish Java payload: {e}"))?;
            crate::storage::instances::atomic_json(&root.join("runtime.json"), &record)
                .map_err(|e| format!("Could not record Java runtime metadata: {e}"))?;
            runtime.executable = payload.join(&executable);
            runtime.probe_executable = runtime.executable.clone();
            runtime.aliases = vec![runtime.executable.clone()];
            Ok(InstallResult {
                runtime: ManagedRuntime {
                    id: id.clone(),
                    root: root.clone(),
                    release: release.clone(),
                    runtime,
                },
                reused: false,
                archive_reused: Some(file.reused),
            })
        })();
        if result.is_err() {
            let mut cleanup = Vec::new();
            if claimed {
                if let Err(e) = archive::remove_owned_tree(&paths.java(), &root, &id) {
                    cleanup.push(e);
                }
            }
            if fs::symlink_metadata(&staging).is_ok() {
                if let Err(e) =
                    archive::remove_owned_tree(&paths.java_downloads(), &staging, ".install-")
                {
                    cleanup.push(e);
                }
            }
            if !cleanup.is_empty() {
                return Err(format!(
                    "{}; Java cleanup failed: {}",
                    result.unwrap_err(),
                    cleanup.join("; ")
                ));
            }
        }
        result
    })
}
fn locate_executable(files: &Manifest, release: &TemurinRelease) -> Result<String, String> {
    let name = if release.request.os == JavaOs::Windows {
        "java.exe"
    } else {
        "java"
    };
    let mut candidates = files
        .keys()
        .filter(|path| {
            let path = Path::new(path);
            path.file_name().is_some_and(|n| n == name)
                && path
                    .parent()
                    .and_then(Path::file_name)
                    .is_some_and(|n| n == "bin")
        })
        .cloned()
        .collect::<Vec<_>>();
    // JDK 8 contains a nested JRE; prefer the outer executable. For ambiguity at
    // the same depth, refuse instead of probing arbitrary content.
    candidates.sort_by_key(|p| p.split('/').count());
    let first = candidates
        .first()
        .ok_or("Runtime archive has no Java executable")?;
    if candidates
        .get(1)
        .is_some_and(|p| p.split('/').count() == first.split('/').count())
    {
        return Err("Ambiguous Java executables in runtime archive".into());
    }
    Ok(first.clone())
}
fn verify_probe(runtime: &RuntimeInfo, release: &TemurinRelease) -> Result<(), String> {
    if !runtime.usable {
        return Err(format!(
            "Installed Java failed verification: {}",
            runtime.error.as_deref().unwrap_or("unusable executable")
        ));
    }
    let actual = runtime
        .version
        .as_ref()
        .ok_or("Installed Java has no version")?;
    let expected = java::parse_java_version(&release.java_version)?;
    if actual.major != release.request.major
        || actual.components != expected.components
        || actual.pre_release
    {
        return Err("Installed Java version does not match the selected Temurin release".into());
    }
    if runtime.architecture != release.request.arch.runtime() {
        return Err("Installed Java architecture does not match the selected release".into());
    }
    Ok(())
}
fn read_record(paths: &LauncherPaths, id: &str) -> Result<Record, String> {
    let root = paths.managed_java(id)?;
    for directory in [
        paths.application_data().to_path_buf(),
        paths.java(),
        root.clone(),
    ] {
        require_directory(&directory).map_err(|e| e.to_string())?;
    }
    let path = root.join("runtime.json");
    let metadata = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() > 16 * 1024 * 1024
    {
        return Err("Invalid managed Java metadata file".into());
    }
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|e| e.to_string())?
        .take(16 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > 16 * 1024 * 1024 {
        return Err("Managed Java metadata is too large".into());
    }
    let record: Record = serde_json::from_slice(&bytes)
        .map_err(|e| format!("Invalid managed Java metadata: {e}"))?;
    record.release.validate()?;
    if record.schema != 1
        || record.distribution != "Eclipse Temurin"
        || record.id != id
        || record.release.id() != id
        || record.files.is_empty()
    {
        return Err("Managed Java ownership metadata does not match its directory".into());
    }
    let executable = archive::relative(&record.executable)?;
    if !executable.starts_with("payload") || !record.files.contains_key(&record.executable) {
        return Err("Invalid managed Java executable path".into());
    }
    for (name, file) in &record.files {
        let path = archive::relative(name)?;
        if !path.starts_with("payload") {
            return Err("Managed Java manifest path is outside its payload".into());
        }
        FileChecksum::sha256(&file.sha256)?;
    }
    Ok(record)
}
fn verify_record(
    root: &Path,
    record: &Record,
    control: &Control,
    services: &dyn Services,
) -> Result<RuntimeInfo, String> {
    control.check()?;
    if archive::manifest(root, &control.cancelled)? != record.files {
        return Err(
            "Managed Java installation changed or is incomplete; existing files were preserved"
                .into(),
        );
    }
    let runtime = services.inspect(root.join(&record.executable), &control.cancelled);
    control.check()?;
    verify_probe(&runtime, &record.release)?;
    Ok(runtime)
}
fn list_with(
    paths: &LauncherPaths,
    control: &Control,
    services: &dyn Services,
) -> Result<ManagedRuntimes, String> {
    let mut result = ManagedRuntimes {
        runtimes: Vec::new(),
        warnings: Vec::new(),
    };
    match fs::symlink_metadata(paths.java()) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(result),
        Err(e) => return Err(format!("Could not inspect managed Java storage: {e}")),
        Ok(_) => {}
    }
    require_directory(paths.application_data()).map_err(|e| e.to_string())?;
    require_directory(&paths.java()).map_err(|e| e.to_string())?;
    let mut entries = fs::read_dir(paths.java())
        .map_err(|e| e.to_string())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        control.check()?;
        let Some(id) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !id.starts_with("temurin-") {
            continue;
        }
        let record = match read_record(paths, &id) {
            Ok(record) => record,
            Err(error) => {
                result
                    .warnings
                    .push(format!("Could not load managed Java {id}: {error}"));
                continue;
            }
        };
        let root = paths.managed_java(&id)?;
        let runtime = match verify_record(&root, &record, control, services) {
            Ok(runtime) => runtime,
            Err(error) => RuntimeInfo {
                executable: root.join(&record.executable),
                probe_executable: root.join(&record.executable),
                aliases: Vec::new(),
                version: None,
                vendor: None,
                architecture: JavaArchitecture::Unknown,
                usable: false,
                sources: vec![java::DetectionSource::ChunkManaged],
                error: Some(error),
            },
        };
        result.runtimes.push(ManagedRuntime {
            id,
            root,
            release: record.release,
            runtime,
        });
    }
    control.check()?;
    Ok(result)
}
pub fn remove_runtime(paths: LauncherPaths, id: String) -> Result<RuntimeTask<()>, String> {
    paths.managed_java(&id)?;
    if !id.starts_with("temurin-") {
        return Err("Only Chunk-managed Temurin runtimes can be removed".into());
    }
    start(move |control, state, _| {
        let root = paths.managed_java(&id)?;
        let _active = ActiveDownload::acquire(&root)?;
        read_record(&paths, &id)?;
        control.check()?;
        phase(state, Phase::Removing);
        let retired = paths
            .java()
            .join(format!(".remove-{}", crate::instances::new_id()));
        control.commit()?;
        fs::rename(&root, &retired)
            .map_err(|e| format!("Could not retire managed runtime: {e}"))?;
        if let Err(error) = archive::remove_owned_tree(&paths.java(), &retired, ".remove-") {
            if let Err(rollback) = fs::rename(&retired, &root) {
                return Err(format!(
                    "{error}; runtime remains at {} (restore failed: {rollback})",
                    retired.display()
                ));
            }
            return Err(error);
        }
        Ok(())
    })
}

#[cfg(test)]
#[path = "tests/java_install.rs"]
mod tests;
