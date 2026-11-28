//! Mojang library rule evaluation and shared-library downloads; no extraction or UI.
use super::{
    download::{self, ActiveDownload, DownloadPhase, DownloadProgress, DownloadResult},
    http::{self, DownloadResponse},
    version_metadata::{Download, Library, MinecraftVersionMetadata, Rule, RuleAction},
};
use crate::storage::paths::LauncherPaths;
use regex_lite::Regex;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
};

#[derive(Clone, Debug)]
pub struct Platform {
    /// Mojang names: windows, linux, osx.
    pub os: String,
    pub arch: String,
    /// Matches Java's os.version rather than the marketing OS name.
    pub version: String,
    pub features: BTreeMap<String, bool>,
}

impl Platform {
    pub fn host() -> Result<Self, String> {
        let os = match std::env::consts::OS {
            "windows" => "windows",
            "linux" => "linux",
            "macos" => "osx",
            other => return Err(format!("Unsupported library platform: {other}")),
        };
        Ok(Self {
            os: os.into(),
            arch: normalize_arch(std::env::consts::ARCH).into(),
            version: host_version()?,
            features: BTreeMap::new(),
        })
    }
}
pub(super) fn normalize_arch(arch: &str) -> &str {
    match arch {
        "amd64" | "x64" | "x86_64" => "x86_64",
        "i386" | "i486" | "i586" | "i686" | "x86" => "x86",
        "aarch64" | "arm64" => "aarch64",
        "armv7" | "armv7l" | "armhf" | "armv6" | "arm" => "arm",
        other => other,
    }
}

#[cfg(windows)]
fn host_version() -> Result<String, String> {
    #[repr(C)]
    struct VersionInfo {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        service_pack: [u16; 128],
    }
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlGetVersion(info: *mut VersionInfo) -> i32;
    }
    let mut info = VersionInfo {
        size: std::mem::size_of::<VersionInfo>() as u32,
        major: 0,
        minor: 0,
        build: 0,
        platform: 0,
        service_pack: [0; 128],
    };
    // SAFETY: info is a correctly sized OSVERSIONINFOW with storage for all fields.
    let status = unsafe { RtlGetVersion(&mut info) };
    if status != 0 {
        return Err(format!(
            "Could not determine Windows version (NTSTATUS {status})"
        ));
    }
    Ok(format!("{}.{}", info.major, info.minor))
}
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn host_version() -> Result<String, String> {
    #[cfg(target_os = "linux")]
    let (program, argument) = ("uname", "-r");
    #[cfg(target_os = "macos")]
    let (program, argument) = ("sw_vers", "-productVersion");
    let output = std::process::Command::new(program)
        .arg(argument)
        .output()
        .map_err(|e| format!("Could not determine OS version: {e}"))?;
    if !output.status.success() {
        return Err(format!("OS version command failed: {}", output.status));
    }
    let version = String::from_utf8(output.stdout)
        .map_err(|e| format!("Invalid OS version output: {e}"))?
        .trim()
        .to_owned();
    if version.is_empty() {
        return Err("OS version command returned no version".into());
    }
    Ok(version)
}
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn host_version() -> Result<String, String> {
    Err("Unsupported operating system".into())
}

/// No rule list means allowed. A present list starts disallowed; the last
/// matching rule decides. Conditions within a rule must all match.
pub fn rules_allow(rules: Option<&[Rule]>, platform: &Platform) -> Result<bool, String> {
    let Some(rules) = rules else {
        return Ok(true);
    };
    let mut allowed = false;
    for rule in rules {
        if let Some(os) = &rule.os {
            if os.name.as_deref().is_some_and(|name| name != platform.os) {
                continue;
            }
            if os
                .arch
                .as_deref()
                .is_some_and(|arch| normalize_arch(arch) != normalize_arch(&platform.arch))
            {
                continue;
            }
            if let Some(pattern) = &os.version {
                let regex = Regex::new(pattern)
                    .map_err(|e| format!("Invalid OS-version rule {pattern:?}: {e}"))?;
                if !regex.is_match(&platform.version) {
                    continue;
                }
            }
        }
        if rule.features.as_ref().is_some_and(|features| {
            features.iter().any(|(key, expected)| {
                platform.features.get(key).copied().unwrap_or(false) != *expected
            })
        }) {
            continue;
        }
        allowed = rule.action == RuleAction::Allow;
    }
    Ok(allowed)
}

#[derive(Clone, Debug, PartialEq)]
pub struct RequiredLibrary {
    pub name: String,
    pub version: String,
    pub classifier: Option<String>,
    pub relative_path: String,
    pub download: Download,
}

struct Coordinates<'a> {
    group: &'a str,
    artifact: &'a str,
    version: &'a str,
    classifier: Option<&'a str>,
    extension: &'a str,
}
impl<'a> Coordinates<'a> {
    fn parse(name: &'a str) -> Result<Self, String> {
        let (coordinate, extension) = name.split_once('@').unwrap_or((name, "jar"));
        let parts: Vec<_> = coordinate.split(':').collect();
        if !(3..=4).contains(&parts.len())
            || parts.iter().any(|p| p.is_empty())
            || extension.is_empty()
        {
            return Err(format!("Invalid library coordinates: {name}"));
        }
        Ok(Self {
            group: parts[0],
            artifact: parts[1],
            version: parts[2],
            classifier: parts.get(3).copied(),
            extension,
        })
    }
    fn path(&self, classifier: Option<&str>) -> String {
        let suffix = classifier
            .or(self.classifier)
            .map(|s| format!("-{s}"))
            .unwrap_or_default();
        format!(
            "{}/{}/{}/{}-{}{}.{}",
            self.group.replace('.', "/"),
            self.artifact,
            self.version,
            self.artifact,
            self.version,
            suffix,
            self.extension
        )
    }
}

/// Determine artifacts and explicitly selected native classifiers, without I/O.
/// Metadata URLs/paths take precedence; Maven fallback is only for missing data.
pub fn required_libraries(
    paths: &LauncherPaths,
    metadata: &MinecraftVersionMetadata,
    platform: &Platform,
) -> Result<Vec<RequiredLibrary>, String> {
    resolve_libraries(paths, metadata, platform, Selection::All)
}

pub(super) fn required_native_libraries(
    paths: &LauncherPaths,
    metadata: &MinecraftVersionMetadata,
    platform: &Platform,
) -> Result<Vec<RequiredLibrary>, String> {
    resolve_libraries(paths, metadata, platform, Selection::Natives)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Selection {
    All,
    Artifacts,
    Natives,
}

/// Classpath artifacts only; the native service owns native archive transfers.
pub fn required_artifacts(
    paths: &LauncherPaths,
    metadata: &MinecraftVersionMetadata,
    platform: &Platform,
) -> Result<Vec<RequiredLibrary>, String> {
    resolve_libraries(paths, metadata, platform, Selection::Artifacts)
}

pub fn request_artifacts_for_platform(
    paths: LauncherPaths,
    metadata: MinecraftVersionMetadata,
    platform: Platform,
) -> Result<LibrariesTask, String> {
    start_selected(
        paths,
        metadata,
        false,
        move || Ok(platform),
        http::get_library,
        Selection::Artifacts,
    )
}

#[cfg(test)]
pub(super) fn artifacts_with_test_transport(
    paths: LauncherPaths,
    metadata: MinecraftVersionMetadata,
    platform: Platform,
    fetch: impl FnMut(&str) -> Result<DownloadResponse, String> + Send + 'static,
) -> Result<LibrariesTask, String> {
    start_selected(
        paths,
        metadata,
        false,
        move || Ok(platform),
        fetch,
        Selection::Artifacts,
    )
}

fn native_classifier(library: &Library, platform: &Platform) -> Result<Option<String>, String> {
    let Some(template) = library.natives.as_ref().and_then(|n| n.get(&platform.os)) else {
        return Ok(None);
    };
    let arch = normalize_arch(&platform.arch);
    // Recent classifier maps can offer an ARM-specific variant alongside a generic
    // x86 classifier. Explicit metadata remains authoritative for universal JARs.
    if matches!(arch, "aarch64" | "arm") {
        let base = template.replace("-${arch}", "");
        let suffixes = if arch == "aarch64" {
            ["arm64", "aarch64"]
        } else {
            ["arm32", "arm"]
        };
        for candidate in suffixes.map(|suffix| format!("{base}-{suffix}")) {
            if library
                .downloads
                .as_ref()
                .is_some_and(|d| d.classifiers.contains_key(&candidate))
            {
                return Ok(Some(candidate));
            }
        }
    }
    let bits = match arch {
        "x86" => "32",
        "x86_64" => "64",
        _ if template.contains("${arch}") => {
            return Err(format!(
                "{}: unsupported native architecture {arch}",
                library.name
            ));
        }
        _ => "",
    };
    Ok(Some(template.replace("${arch}", bits)))
}

fn standalone_native_matches(classifier: &str, platform: &Platform) -> bool {
    let Some(native) = classifier.strip_prefix("natives-") else {
        return false;
    };
    let os = if platform.os == "osx" {
        "macos"
    } else {
        &platform.os
    };
    let (native_os, arch) = native.split_once('-').unwrap_or((native, ""));
    if native_os != os && !(native_os == "osx" && os == "macos") {
        return false;
    }
    match arch {
        "arm64" | "aarch64" => normalize_arch(&platform.arch) == "aarch64",
        "arm32" | "arm" => normalize_arch(&platform.arch) == "arm",
        "x86" | "32" => normalize_arch(&platform.arch) == "x86",
        "x86_64" | "64" => normalize_arch(&platform.arch) == "x86_64",
        "" => normalize_arch(&platform.arch) == "x86_64",
        _ => false,
    }
}

fn resolve_libraries(
    paths: &LauncherPaths,
    metadata: &MinecraftVersionMetadata,
    platform: &Platform,
    selection: Selection,
) -> Result<Vec<RequiredLibrary>, String> {
    let mut required = Vec::new();
    let mut destinations: HashMap<String, usize> = HashMap::new();
    for library in &metadata.libraries {
        if library.clientreq == Some(false)
            || !rules_allow(library.rules.as_deref(), platform)
                .map_err(|e| format!("{}: {e}", library.name))?
        {
            continue;
        }
        let coordinates = Coordinates::parse(&library.name)?;
        let native = if selection == Selection::Artifacts {
            None
        } else {
            native_classifier(library, platform)?
        };
        let include_artifact = match selection {
            Selection::All => true,
            Selection::Artifacts => coordinates
                .classifier
                .is_none_or(|c| !c.starts_with("natives-")),
            Selection::Natives => coordinates
                .classifier
                .is_some_and(|c| standalone_native_matches(c, platform)),
        };
        if native.is_none() && !include_artifact {
            continue;
        }
        let mut candidates = Vec::new();
        if let Some(downloads) = &library.downloads {
            if let Some(artifact) = &downloads.artifact
                && include_artifact
            {
                candidates.push((coordinates.classifier.map(str::to_owned), artifact.clone()));
            }
            if let Some(classifier) = &native {
                let download = downloads.classifiers.get(classifier).ok_or_else(|| {
                    format!("{} is missing native classifier {classifier}", library.name)
                })?;
                candidates.push((Some(classifier.clone()), download.clone()));
            }
        } else {
            if include_artifact {
                candidates.push((
                    coordinates.classifier.map(str::to_owned),
                    legacy_download(paths, library, &coordinates, None)?,
                ));
            }
            if let Some(classifier) = &native {
                candidates.push((
                    Some(classifier.clone()),
                    legacy_download(paths, library, &coordinates, Some(classifier))?,
                ));
            }
        }
        for (classifier, mut download) in candidates {
            let relative = download
                .path
                .clone()
                .unwrap_or_else(|| coordinates.path(classifier.as_deref()));
            paths.library_file(&relative)?;
            http::validate_library_url(&download.url)
                .map_err(|e| format!("{}: {e}", library.name))?;
            if let Some(sha1) = &download.sha1 {
                download::expected_hash(sha1).map_err(|e| format!("{}: {e}", library.name))?;
            }
            download.path = Some(relative.clone());
            #[cfg(windows)]
            let key = relative.to_lowercase();
            #[cfg(not(windows))]
            let key = relative.clone();
            if let Some(&index) = destinations.get(&key) {
                let previous: &RequiredLibrary = &required[index];
                if previous.download != download {
                    return Err(format!(
                        "Conflicting metadata for shared library path {relative}"
                    ));
                }
                continue;
            }
            destinations.insert(key, required.len());
            required.push(RequiredLibrary {
                name: library.name.clone(),
                version: coordinates.version.into(),
                classifier,
                relative_path: relative,
                download,
            });
        }
    }
    Ok(required)
}

fn legacy_download(
    paths: &LauncherPaths,
    library: &Library,
    coordinates: &Coordinates<'_>,
    classifier: Option<&str>,
) -> Result<Download, String> {
    let relative = coordinates.path(classifier);
    paths.library_file(&relative)?;
    let base = library
        .url
        .as_deref()
        .unwrap_or("https://libraries.minecraft.net/");
    // Mojang's historical base uses HTTP; its official HTTPS equivalent is supported.
    let base = if base.trim_end_matches('/') == "http://libraries.minecraft.net" {
        "https://libraries.minecraft.net/"
    } else {
        base
    };
    http::validate_library_url(base)?;
    let uri: ureq::http::Uri = base
        .parse()
        .map_err(|_| "Invalid legacy library base URL")?;
    if uri.query().is_some() {
        return Err("Legacy library base URL must not have a query".into());
    }
    Ok(Download {
        url: format!("{}/{relative}", base.trim_end_matches('/')),
        path: Some(relative),
        sha1: None,
        size: None,
    })
}

#[derive(Clone, Debug)]
pub struct LibrariesProgress {
    pub phase: DownloadPhase,
    pub files_total: usize,
    pub files_complete: usize,
    pub files_reused: usize,
    /// Bytes processed, including verified reused files, for overall completion.
    pub bytes_complete: u64,
    /// Network bytes, excluding verified reused files.
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub current_library: Option<String>,
    pub current_file: Option<DownloadProgress>,
}
struct BatchState {
    phase: DownloadPhase,
    files_total: usize,
    files_complete: usize,
    files_reused: usize,
    bytes_complete: u64,
    downloaded_bytes: u64,
    total_bytes: Option<u64>,
    current_library: Option<String>,
}
#[derive(Debug)]
pub struct LibraryFileResult {
    pub library: RequiredLibrary,
    pub file: DownloadResult,
}
#[derive(Debug)]
pub struct LibrariesResult {
    pub files: Vec<LibraryFileResult>,
}

pub struct LibrariesTask {
    completed: Option<Receiver<Result<LibrariesResult, String>>>,
    state: Arc<Mutex<BatchState>>,
    current: Arc<Mutex<DownloadProgress>>,
    cancelled: Arc<AtomicBool>,
}
impl LibrariesTask {
    pub fn progress(&self) -> LibrariesProgress {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let current = state.current_library.as_ref().map(|_| {
            self.current
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        });
        let terminal = matches!(
            state.phase,
            DownloadPhase::Complete | DownloadPhase::Failed | DownloadPhase::Cancelled
        );
        LibrariesProgress {
            phase: if terminal {
                state.phase
            } else {
                current.as_ref().map_or(state.phase, |p| p.phase)
            },
            files_total: state.files_total,
            files_complete: state.files_complete,
            files_reused: state.files_reused,
            downloaded_bytes: state.downloaded_bytes.saturating_add(
                current
                    .as_ref()
                    .filter(|p| p.phase == DownloadPhase::Downloading)
                    .map_or(0, |p| p.downloaded_bytes),
            ),
            bytes_complete: state
                .bytes_complete
                .saturating_add(current.as_ref().map_or(0, |p| p.downloaded_bytes)),
            total_bytes: state.total_bytes,
            current_library: state.current_library.clone(),
            current_file: current,
        }
    }
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
    pub fn try_complete(&mut self) -> Option<Result<LibrariesResult, String>> {
        let result = match self.completed.as_ref()?.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => {
                Err("Library download worker stopped unexpectedly".into())
            }
        };
        self.completed = None;
        Some(result)
    }
}
impl Drop for LibrariesTask {
    fn drop(&mut self) {
        self.cancel();
    }
}

pub fn request_libraries(
    paths: LauncherPaths,
    metadata: MinecraftVersionMetadata,
    refresh: bool,
) -> Result<LibrariesTask, String> {
    start_with(paths, metadata, refresh, Platform::host, http::get_library)
}

fn start_with(
    paths: LauncherPaths,
    metadata: MinecraftVersionMetadata,
    refresh: bool,
    platform: impl FnOnce() -> Result<Platform, String> + Send + 'static,
    download: impl FnMut(&str) -> Result<DownloadResponse, String> + Send + 'static,
) -> Result<LibrariesTask, String> {
    start_selected(paths, metadata, refresh, platform, download, Selection::All)
}

fn start_selected(
    paths: LauncherPaths,
    metadata: MinecraftVersionMetadata,
    refresh: bool,
    platform: impl FnOnce() -> Result<Platform, String> + Send + 'static,
    mut download: impl FnMut(&str) -> Result<DownloadResponse, String> + Send + 'static,
    selection: Selection,
) -> Result<LibrariesTask, String> {
    let state = Arc::new(Mutex::new(BatchState {
        phase: DownloadPhase::Preparing,
        files_total: 0,
        files_complete: 0,
        files_reused: 0,
        bytes_complete: 0,
        downloaded_bytes: 0,
        total_bytes: None,
        current_library: None,
    }));
    let current = Arc::new(Mutex::new(DownloadProgress {
        phase: DownloadPhase::Preparing,
        downloaded_bytes: 0,
        total_bytes: None,
    }));
    let cancelled = Arc::new(AtomicBool::new(false));
    let worker_state = state.clone();
    let worker_current = current.clone();
    let worker_cancelled = cancelled.clone();
    let (sender, completed) = mpsc::channel();
    std::thread::Builder::new()
        .name("chunk-libraries-download".into())
        .spawn(move || {
            let result = (|| -> Result<LibrariesResult, String> {
                let required = resolve_libraries(&paths, &metadata, &platform()?, selection)?;
                {
                    let mut state = worker_state.lock().unwrap_or_else(|e| e.into_inner());
                    state.files_total = required.len();
                    state.total_bytes = required
                        .iter()
                        .try_fold(0_u64, |n, l| n.checked_add(l.download.size?));
                }
                let files = download_required(
                    &paths,
                    required,
                    refresh,
                    &worker_current,
                    &worker_cancelled,
                    |library, result| {
                        let mut state = worker_state.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(file) = result {
                            state.files_complete += 1;
                            if !file.reused {
                                state.downloaded_bytes =
                                    state.downloaded_bytes.saturating_add(file.bytes);
                            }
                            state.files_reused += usize::from(file.reused);
                            state.bytes_complete = state.bytes_complete.saturating_add(file.bytes);
                            state.current_library = None;
                        } else {
                            state.current_library = Some(library.name.clone());
                        }
                    },
                    &mut download,
                )?;
                Ok(LibrariesResult { files })
            })();
            {
                let mut state = worker_state.lock().unwrap_or_else(|e| e.into_inner());
                state.phase = if result.is_ok() {
                    DownloadPhase::Complete
                } else if worker_cancelled.load(Ordering::Relaxed) {
                    DownloadPhase::Cancelled
                } else {
                    DownloadPhase::Failed
                };
            }
            if let Err(error) = &result {
                eprintln!("Library download failed: {error}");
            }
            let _ = sender.send(result);
        })
        .map_err(|e| format!("Could not start library downloads: {e}"))?;
    Ok(LibrariesTask {
        completed: Some(completed),
        state,
        current,
        cancelled,
    })
}

/// Shared verified transfer loop for ordinary and native library archives.
pub(super) fn download_required(
    paths: &LauncherPaths,
    required: Vec<RequiredLibrary>,
    refresh: bool,
    current: &Mutex<DownloadProgress>,
    cancelled: &AtomicBool,
    mut observe: impl FnMut(&RequiredLibrary, Option<&DownloadResult>),
    mut fetch: impl FnMut(&str) -> Result<DownloadResponse, String>,
) -> Result<Vec<LibraryFileResult>, String> {
    let targets = required
        .iter()
        .map(|l| paths.library_file(&l.relative_path))
        .collect::<Result<Vec<_>, _>>()?;
    let _active = targets
        .iter()
        .map(|p| ActiveDownload::acquire(p))
        .collect::<Result<Vec<_>, _>>()?;
    let mut files = Vec::new();
    for library in required {
        if cancelled.load(Ordering::Relaxed) {
            return Err("Library download cancelled".into());
        }
        let target = paths.prepare_library_parent(&library.relative_path)?;
        *current.lock().unwrap_or_else(|e| e.into_inner()) = DownloadProgress {
            phase: DownloadPhase::Preparing,
            downloaded_bytes: 0,
            total_bytes: library.download.size,
        };
        observe(&library, None);
        let file = download::transfer_file(
            &target,
            &library.download,
            refresh,
            current,
            cancelled,
            |url| fetch(url),
        )
        .map_err(|e| format!("Library {} ({}): {e}", library.name, library.relative_path))?;
        observe(&library, Some(&file));
        files.push(LibraryFileResult { library, file });
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::{
        fs,
        io::{self, Cursor, Read},
        time::Duration,
    };
    const RELATIVE: &str = "org/example/provided/1.0/provided-1.0.jar";
    const URL: &str = "https://libraries.minecraft.net/metadata-provided/custom-file.jar";
    const SHA1: &str = "a9993e364706816aba3e25717850c26c9cd0d89d";

    fn platform(os: &str, arch: &str, version: &str) -> Platform {
        Platform {
            os: os.into(),
            arch: arch.into(),
            version: version.into(),
            features: BTreeMap::new(),
        }
    }
    fn linux() -> Platform {
        platform("linux", "x86_64", "6.8.0")
    }
    fn rules(value: Value) -> Vec<Rule> {
        serde_json::from_value(value).unwrap()
    }
    fn library() -> Library {
        serde_json::from_value(json!({"name":"org.example:provided:1.0", "downloads":{"artifact":{"path":RELATIVE,"url":URL,"sha1":SHA1,"size":3}}})).unwrap()
    }
    fn metadata(libraries: Vec<Library>) -> MinecraftVersionMetadata {
        let mut metadata = super::super::version_metadata::parse_metadata(
            include_bytes!("fixtures/version_metadata_modern.json"),
            "1.21.8",
        )
        .unwrap();
        metadata.libraries = libraries;
        metadata
    }
    fn response(bytes: &[u8], length: Option<u64>) -> DownloadResponse {
        DownloadResponse {
            reader: Box::new(Cursor::new(bytes.to_vec())),
            content_length: length,
        }
    }
    struct TestPaths(LauncherPaths);
    impl TestPaths {
        fn new() -> Self {
            Self(LauncherPaths::at(std::env::temp_dir().join(format!(
                "chunk-libraries-test-{}",
                crate::instances::new_id()
            ))))
        }
        fn seed(&self, bytes: &[u8]) {
            let path = self.0.prepare_library_parent(RELATIVE).unwrap();
            fs::write(path, bytes).unwrap();
        }
        fn assert_no_partial(&self) {
            let parent = self
                .0
                .library_file(RELATIVE)
                .unwrap()
                .parent()
                .unwrap()
                .to_path_buf();
            if parent.exists() {
                for entry in fs::read_dir(parent).unwrap() {
                    assert!(
                        !entry
                            .unwrap()
                            .file_name()
                            .to_string_lossy()
                            .ends_with(".part")
                    );
                }
            }
        }
    }
    impl Drop for TestPaths {
        fn drop(&mut self) {
            if let Ok(root) = fs::canonicalize(self.0.application_data()) {
                let temp = fs::canonicalize(std::env::temp_dir()).unwrap();
                assert_eq!(root.parent(), Some(temp.as_path()));
                assert!(
                    root.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with("chunk-libraries-test-")
                );
                fs::remove_dir_all(root).unwrap();
            }
        }
    }
    fn start(
        paths: &TestPaths,
        library: Library,
        refresh: bool,
        download: impl FnMut(&str) -> Result<DownloadResponse, String> + Send + 'static,
    ) -> LibrariesTask {
        start_with(
            paths.0.clone(),
            metadata(vec![library]),
            refresh,
            || Ok(linux()),
            download,
        )
        .unwrap()
    }
    fn finish(mut task: LibrariesTask) -> (Result<LibrariesResult, String>, LibrariesProgress) {
        let result = task
            .completed
            .take()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        (result, task.progress())
    }

    #[test]
    fn rules_apply_defaults_order_and_all_os_conditions() {
        let windows = platform("windows", "amd64", "10.0");
        let mac = platform("osx", "arm64", "15.1");
        assert!(rules_allow(None, &linux()).unwrap());
        assert!(!rules_allow(Some(&[]), &linux()).unwrap());
        let windows_only = rules(json!([{"action":"allow","os":{"name":"windows"}}]));
        assert!(rules_allow(Some(&windows_only), &windows).unwrap());
        assert!(!rules_allow(Some(&windows_only), &linux()).unwrap());
        let ordered = rules(
            json!([{"action":"allow"},{"action":"disallow","os":{"name":"windows"}},{"action":"allow","os":{"name":"windows","arch":"x86_64","version":"^10\\."}}]),
        );
        assert!(rules_allow(Some(&ordered), &windows).unwrap());
        assert!(rules_allow(Some(&ordered), &linux()).unwrap());
        assert!(!rules_allow(Some(&ordered), &platform("windows", "x86", "10.0")).unwrap());
        assert!(!rules_allow(Some(&ordered), &platform("windows", "x86_64", "6.1")).unwrap());
        let disallowed = rules(json!([{"action":"allow"},{"action":"disallow"}]));
        assert!(!rules_allow(Some(&disallowed), &windows).unwrap());
        let mac_rule = rules(
            json!([{"action":"allow","os":{"name":"osx","arch":"aarch64","version":"^1[45]\\.[0-9]+$"}}]),
        );
        assert!(rules_allow(Some(&mac_rule), &mac).unwrap());
        assert!(!rules_allow(Some(&mac_rule), &windows).unwrap());
        let invalid = rules(json!([{"action":"allow","os":{"version":"["}}]));
        assert!(
            rules_allow(Some(&invalid), &linux())
                .unwrap_err()
                .contains("Invalid OS-version rule")
        );
    }

    #[test]
    fn feature_conditions_must_match_alongside_os_and_architecture() {
        let rules = rules(
            json!([{"action":"allow","os":{"name":"linux","arch":"amd64"},"features":{"example":true}}]),
        );
        let mut host = linux();
        assert!(!rules_allow(Some(&rules), &host).unwrap());
        host.features.insert("example".into(), true);
        assert!(rules_allow(Some(&rules), &host).unwrap());
        host.arch = "x86".into();
        assert!(!rules_allow(Some(&rules), &host).unwrap());
    }

    #[test]
    fn required_artifacts_and_native_classifiers_are_platform_specific() {
        let paths = TestPaths::new();
        let common = library();
        let mut windows_only = library();
        windows_only.rules = Some(rules(json!([{"action":"allow","os":{"name":"windows"}}])));
        windows_only
            .downloads
            .as_mut()
            .unwrap()
            .artifact
            .as_mut()
            .unwrap()
            .path = Some("windows/only.jar".into());
        let natives: Library = serde_json::from_value(json!({
            "name":"org.example:native:2.0", "natives":{"linux":"natives-linux-${arch}","windows":"natives-windows"},
            "downloads": {"artifact":{"path":"native/base.jar","url":URL}, "classifiers":{
                "natives-linux-64":{"path":"native/linux.jar","url":URL},
                "natives-windows":{"path":"native/windows.jar","url":URL}
            }}
        })).unwrap();
        let selected = required_libraries(
            &paths.0,
            &metadata(vec![common, windows_only, natives]),
            &linux(),
        )
        .unwrap();
        assert_eq!(
            selected
                .iter()
                .map(|l| l.relative_path.as_str())
                .collect::<Vec<_>>(),
            vec![RELATIVE, "native/base.jar", "native/linux.jar"]
        );
        assert_eq!(selected[0].name, "org.example:provided:1.0");
        assert_eq!(selected[0].version, "1.0");
        assert_eq!(selected[0].download.url, URL);
        assert_eq!(selected[2].classifier.as_deref(), Some("natives-linux-64"));
        assert!(!paths.0.application_data().exists());
    }

    #[test]
    fn explicit_urls_and_paths_win_while_legacy_entries_use_maven_fallback() {
        let paths = TestPaths::new();
        let mut explicit = library();
        explicit
            .downloads
            .as_mut()
            .unwrap()
            .artifact
            .as_mut()
            .unwrap()
            .path = Some("unrelated/custom.jar".into());
        let legacy: Library = serde_json::from_value(json!({"name":"example.group:legacy:1.2:classifier@zip", "url":"https://libraries.minecraft.net/base/"})).unwrap();
        let required =
            required_libraries(&paths.0, &metadata(vec![explicit, legacy]), &linux()).unwrap();
        assert_eq!(required[0].relative_path, "unrelated/custom.jar");
        assert_eq!(required[0].download.url, URL);
        assert_eq!(
            required[1].relative_path,
            "example/group/legacy/1.2/legacy-1.2-classifier.zip"
        );
        assert_eq!(
            required[1].download.url,
            "https://libraries.minecraft.net/base/example/group/legacy/1.2/legacy-1.2-classifier.zip"
        );
        assert!(required[1].download.sha1.is_none());
    }

    #[test]
    fn traversal_and_conflicting_destinations_are_rejected_before_any_writes() {
        let paths = TestPaths::new();
        for path in [
            "../escape.jar",
            "/absolute.jar",
            "C:/outside.jar",
            "a\\..\\outside.jar",
            "a/../b.jar",
            "a/./b.jar",
            "a//b.jar",
            "a/CON/b.jar",
            "file.jar:stream",
            "a/trailing./b.jar",
        ] {
            let mut malicious = library();
            malicious
                .downloads
                .as_mut()
                .unwrap()
                .artifact
                .as_mut()
                .unwrap()
                .path = Some(path.into());
            assert!(
                required_libraries(&paths.0, &metadata(vec![malicious]), &linux()).is_err(),
                "accepted {path}"
            );
            assert!(paths.0.library_file(path).is_err());
        }
        let duplicate = library();
        assert_eq!(
            required_libraries(
                &paths.0,
                &metadata(vec![duplicate.clone(), duplicate.clone()]),
                &linux()
            )
            .unwrap()
            .len(),
            1
        );
        let mut conflicting = duplicate.clone();
        conflicting
            .downloads
            .as_mut()
            .unwrap()
            .artifact
            .as_mut()
            .unwrap()
            .sha1 = Some("0000000000000000000000000000000000000000".into());
        assert!(
            required_libraries(&paths.0, &metadata(vec![duplicate, conflicting]), &linux())
                .unwrap_err()
                .contains("Conflicting")
        );
        assert!(!paths.0.application_data().exists());
    }

    #[test]
    fn successful_library_download_is_shared_and_hash_verified() {
        let paths = TestPaths::new();
        let task = start(&paths, library(), false, |url| {
            assert_eq!(url, URL);
            Ok(response(b"abc", Some(3)))
        });
        let (result, progress) = finish(task);
        let result = result.unwrap();
        assert_eq!(result.files.len(), 1);
        assert_eq!(
            result.files[0].file.path,
            paths.0.library_file(RELATIVE).unwrap()
        );
        assert_eq!(fs::read(&result.files[0].file.path).unwrap(), b"abc");
        assert!(!result.files[0].file.reused);
        assert_eq!(progress.phase, DownloadPhase::Complete);
        assert_eq!(progress.files_total, 1);
        assert_eq!(progress.files_complete, 1);
        assert_eq!(progress.bytes_complete, 3);
        assert_eq!(progress.total_bytes, Some(3));
        assert!(!paths.0.instances().exists());
        assert!(!paths.0.assets().exists());
        paths.assert_no_partial();
    }

    #[test]
    fn overall_progress_counts_multiple_shared_files_and_reuse() {
        let paths = TestPaths::new();
        paths.seed(b"abc");
        let mut second = library();
        second.name = "org.example:second:2.0".into();
        second
            .downloads
            .as_mut()
            .unwrap()
            .artifact
            .as_mut()
            .unwrap()
            .path = Some("org/example/second/2.0/second-2.0.jar".into());
        let task = start_with(
            paths.0.clone(),
            metadata(vec![library(), second]),
            false,
            || Ok(linux()),
            |url| {
                assert_eq!(url, URL);
                Ok(response(b"abc", Some(3)))
            },
        )
        .unwrap();
        let (result, progress) = finish(task);
        let result = result.unwrap();
        assert_eq!(result.files.len(), 2);
        assert!(result.files[0].file.reused);
        assert!(!result.files[1].file.reused);
        assert_eq!(progress.files_total, 2);
        assert_eq!(progress.files_complete, 2);
        assert_eq!(progress.files_reused, 1);
        assert_eq!(progress.bytes_complete, 6);
        assert_eq!(progress.total_bytes, Some(6));
        assert!(progress.current_file.is_none());
        assert!(progress.current_library.is_none());
    }

    #[test]
    fn incorrect_checksums_and_network_failures_never_publish_partial_libraries() {
        let paths = TestPaths::new();
        let (result, progress) = finish(start(&paths, library(), false, |_| {
            Ok(response(b"bad", Some(3)))
        }));
        assert!(result.unwrap_err().contains("SHA-1 verification failed"));
        assert_eq!(progress.phase, DownloadPhase::Failed);
        assert!(!paths.0.library_file(RELATIVE).unwrap().exists());
        paths.assert_no_partial();
        let result = finish(start(&paths, library(), false, |_| {
            Err("mock network failure".into())
        }))
        .0;
        assert!(result.unwrap_err().contains("mock network failure"));
        paths.assert_no_partial();
    }

    #[test]
    fn verified_existing_library_is_reused_across_requests() {
        let paths = TestPaths::new();
        paths.seed(b"abc");
        let modified = fs::metadata(paths.0.library_file(RELATIVE).unwrap())
            .unwrap()
            .modified()
            .unwrap();
        let (result, progress) = finish(start(&paths, library(), false, |_| {
            panic!("must reuse verified file")
        }));
        assert!(result.unwrap().files[0].file.reused);
        assert_eq!(progress.files_reused, 1);
        assert_eq!(
            fs::metadata(paths.0.library_file(RELATIVE).unwrap())
                .unwrap()
                .modified()
                .unwrap(),
            modified
        );
        // A same-length but incorrect file is not trusted merely because it exists.
        paths.seed(b"bad");
        assert!(
            !finish(start(&paths, library(), false, |_| Ok(response(
                b"abc",
                Some(3)
            ))))
            .0
            .unwrap()
            .files[0]
                .file
                .reused
        );
    }

    #[test]
    fn missing_checksum_uses_metadata_size_or_redownloads_when_no_size_is_known() {
        let paths = TestPaths::new();
        paths.seed(b"abc");
        let mut size_only = library();
        size_only
            .downloads
            .as_mut()
            .unwrap()
            .artifact
            .as_mut()
            .unwrap()
            .sha1 = None;
        assert!(
            finish(start(&paths, size_only.clone(), false, |_| panic!(
                "size is the strongest metadata validation available"
            )))
            .0
            .unwrap()
            .files[0]
                .file
                .reused
        );
        paths.seed(b"wrong length");
        assert!(
            !finish(start(&paths, size_only.clone(), false, |_| Ok(response(
                b"abc",
                Some(3)
            ))))
            .0
            .unwrap()
            .files[0]
                .file
                .reused
        );
        size_only
            .downloads
            .as_mut()
            .unwrap()
            .artifact
            .as_mut()
            .unwrap()
            .size = None;
        for _ in 0..2 {
            assert!(
                !finish(start(&paths, size_only.clone(), false, |_| Ok(response(
                    b"abc",
                    Some(3)
                ))))
                .0
                .unwrap()
                .files[0]
                    .file
                    .reused
            );
        }
        let result = finish(start(&paths, size_only, true, |_| {
            Ok(response(b"ab", Some(3)))
        }))
        .0;
        assert!(result.unwrap_err().contains("ended after 2 bytes"));
        assert_eq!(
            fs::read(paths.0.library_file(RELATIVE).unwrap()).unwrap(),
            b"abc"
        );
        paths.assert_no_partial();
    }

    #[test]
    fn failed_refresh_preserves_a_valid_library() {
        let paths = TestPaths::new();
        paths.seed(b"abc");
        let path = paths.0.library_file(RELATIVE).unwrap();
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        assert!(
            finish(start(&paths, library(), true, |_| Err("offline".into())))
                .0
                .is_err()
        );
        assert!(
            finish(start(&paths, library(), true, |_| Ok(response(
                b"bad",
                Some(3)
            ))))
            .0
            .is_err()
        );
        assert_eq!(fs::read(&path).unwrap(), b"abc");
        assert_eq!(fs::metadata(path).unwrap().modified().unwrap(), modified);
        paths.assert_no_partial();
    }

    struct FailingReader;
    impl Read for FailingReader {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "mock interrupted stream",
            ))
        }
    }
    #[test]
    fn interrupted_stream_cleanup_and_invalid_hash_metadata_are_reported() {
        let paths = TestPaths::new();
        assert!(
            finish(start(&paths, library(), false, |_| Ok(DownloadResponse {
                reader: Box::new(FailingReader),
                content_length: Some(3)
            })))
            .0
            .unwrap_err()
            .contains("interrupted")
        );
        assert!(!paths.0.library_file(RELATIVE).unwrap().exists());
        paths.assert_no_partial();
        let mut invalid = library();
        invalid
            .downloads
            .as_mut()
            .unwrap()
            .artifact
            .as_mut()
            .unwrap()
            .sha1 = Some("invalid".into());
        assert!(
            finish(start(&paths, invalid, false, |_| panic!(
                "must not download"
            )))
            .0
            .unwrap_err()
            .contains("SHA-1")
        );
    }

    struct GatedReader {
        stage: u8,
        entered: mpsc::Sender<()>,
        release: mpsc::Receiver<()>,
    }
    impl Read for GatedReader {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            match self.stage {
                0 => {
                    self.stage = 1;
                    buffer[0] = b'a';
                    Ok(1)
                }
                1 => {
                    self.stage = 2;
                    self.entered.send(()).unwrap();
                    self.release.recv_timeout(Duration::from_secs(5)).unwrap();
                    buffer[..2].copy_from_slice(b"bc");
                    Ok(2)
                }
                _ => Ok(0),
            }
        }
    }
    #[test]
    fn overall_progress_and_duplicate_download_prevention_work_during_streaming() {
        let paths = TestPaths::new();
        let (entered, entry) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let mut wait = Some(wait);
        let mut task = start(&paths, library(), false, move |_| {
            Ok(DownloadResponse {
                reader: Box::new(GatedReader {
                    stage: 0,
                    entered: entered.clone(),
                    release: wait.take().expect("one mocked library response"),
                }),
                content_length: Some(3),
            })
        });
        entry.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(task.try_complete().is_none());
        let progress = task.progress();
        assert_eq!(progress.phase, DownloadPhase::Downloading);
        assert_eq!(progress.files_total, 1);
        assert_eq!(progress.files_complete, 0);
        assert_eq!(progress.bytes_complete, 1);
        assert_eq!(progress.current_file.unwrap().total_bytes, Some(3));
        let other = start(&paths, library(), false, |_| {
            panic!("duplicate request must not start HTTP")
        });
        assert!(finish(other).0.unwrap_err().contains("already in progress"));
        release.send(()).unwrap();
        assert!(finish(task).0.is_ok());
        assert!(
            finish(start(&paths, library(), false, |_| panic!("must reuse")))
                .0
                .unwrap()
                .files[0]
                .file
                .reused
        );
    }

    #[test]
    fn no_matching_libraries_completes_without_creating_directories() {
        let paths = TestPaths::new();
        let mut windows_only = library();
        windows_only.rules = Some(rules(json!([{"action":"allow","os":{"name":"windows"}}])));
        let (result, progress) = finish(start(&paths, windows_only, false, |_| {
            panic!("not required on linux")
        }));
        assert!(result.unwrap().files.is_empty());
        assert_eq!(progress.phase, DownloadPhase::Complete);
        assert_eq!(progress.files_total, 0);
        assert!(!paths.0.application_data().exists());
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_parent_cannot_escape_shared_libraries() {
        let paths = TestPaths::new();
        let outside = paths.0.application_data().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(paths.0.libraries()).unwrap();
        std::os::unix::fs::symlink(&outside, paths.0.libraries().join("org")).unwrap();
        assert!(
            finish(start(&paths, library(), false, |_| panic!(
                "must not access network"
            )))
            .0
            .is_err()
        );
        assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
    }
}
