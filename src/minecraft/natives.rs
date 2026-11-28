//! Native archives only: shared verified downloads and transactional extraction.
//! No UI or launching.
use super::{
    download::{self, ActiveDownload, DownloadPhase, DownloadProgress},
    http::{self, DownloadResponse},
    libraries::{self, LibraryFileResult, Platform, RequiredLibrary},
    version_metadata::MinecraftVersionMetadata,
};
use crate::storage::paths::{
    LauncherPaths, ensure_directory, require_directory, validate_asset_name,
};
use ring::digest::{Context, SHA1_FOR_LEGACY_USE_ONLY};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
};

const RECEIPT: &str = ".chunk-natives.json";
const MAX_ENTRIES: usize = 100_000;
const MAX_EXTRACTED_BYTES: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct RequiredNative {
    pub library: RequiredLibrary,
    pub exclude: Vec<String>,
}

/// Pure selection. Rule/coordinate/URL resolution stays in the library service.
pub fn required_natives(
    paths: &LauncherPaths,
    metadata: &MinecraftVersionMetadata,
    platform: &Platform,
) -> Result<Vec<RequiredNative>, String> {
    libraries::required_native_libraries(paths, metadata, platform)?
        .into_iter()
        .map(|library| {
            let exclude = metadata
                .libraries
                .iter()
                .filter(|l| l.name == library.name)
                .filter_map(|l| l.extract.as_ref())
                .flat_map(|e| e.exclude.iter().cloned())
                .collect::<Vec<_>>();
            for prefix in &exclude {
                validate_asset_name(prefix.trim_end_matches('/'))?;
            }
            Ok(RequiredNative { library, exclude })
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativePhase {
    Preparing,
    Downloading,
    Extracting,
    Complete,
    Failed,
    Cancelled,
}
#[derive(Clone, Debug)]
pub struct NativesProgress {
    pub phase: NativePhase,
    pub archives_total: usize,
    pub archives_complete: usize,
    pub archives_reused: usize,
    /// Verified completed archive bytes, including reused archives. In-flight
    /// transfer bytes are available in current_file.
    pub bytes_complete: u64,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub current_library: Option<String>,
    pub current_file: DownloadProgress,
    pub entries_extracted: usize,
    pub extracted_bytes: u64,
}
#[derive(Debug)]
pub struct NativesResult {
    /// Use this exact generation directory for future native lookup.
    pub directory: PathBuf,
    pub archives: Vec<LibraryFileResult>,
    pub extraction_reused: bool,
    pub files: usize,
}
pub struct NativesTask {
    phases: Receiver<NativePhase>,
    completed: Option<Receiver<Result<NativesResult, String>>>,
    state: Arc<Mutex<NativesProgress>>,
    current: Arc<Mutex<DownloadProgress>>,
    cancelled: Arc<AtomicBool>,
}
impl NativesTask {
    /// Ordered transitions remain observable even for a fully cached fast task.
    pub fn take_phase_changes(&mut self) -> Vec<NativePhase> {
        self.phases.try_iter().collect()
    }
    pub fn progress(&self) -> NativesProgress {
        let mut progress = self.state.lock().unwrap_or_else(|e| e.into_inner()).clone();
        progress.current_file = self
            .current
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if progress.phase == NativePhase::Downloading
            && progress.current_file.phase == DownloadPhase::Downloading
        {
            progress.downloaded_bytes = progress
                .downloaded_bytes
                .saturating_add(progress.current_file.downloaded_bytes);
        }
        progress
    }
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
    pub fn try_complete(&mut self) -> Option<Result<NativesResult, String>> {
        let result = match self.completed.as_ref()?.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err("Native worker stopped unexpectedly".into()),
        };
        self.completed = None;
        Some(result)
    }
}
impl Drop for NativesTask {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// All filesystem and network work runs on one background worker. Dropping the
/// handle cancels it. Archives always reuse valid shared downloads.
pub fn request_natives(
    paths: LauncherPaths,
    instance_id: String,
    metadata: MinecraftVersionMetadata,
) -> Result<NativesTask, String> {
    start_with(
        paths,
        instance_id,
        metadata,
        Platform::host,
        http::get_library,
    )
}

pub fn request_natives_for_platform(
    paths: LauncherPaths,
    instance_id: String,
    metadata: MinecraftVersionMetadata,
    platform: Platform,
) -> Result<NativesTask, String> {
    start_with(
        paths,
        instance_id,
        metadata,
        move || Ok(platform),
        http::get_library,
    )
}
pub(super) fn start_with(
    paths: LauncherPaths,
    instance_id: String,
    metadata: MinecraftVersionMetadata,
    platform: impl FnOnce() -> Result<Platform, String> + Send + 'static,
    fetch: impl FnMut(&str) -> Result<DownloadResponse, String> + Send + 'static,
) -> Result<NativesTask, String> {
    paths.instance(&instance_id)?;
    paths.client_jar(&instance_id, &metadata.id)?;
    let current = Arc::new(Mutex::new(DownloadProgress {
        phase: DownloadPhase::Preparing,
        downloaded_bytes: 0,
        total_bytes: None,
    }));
    let state = Arc::new(Mutex::new(NativesProgress {
        phase: NativePhase::Preparing,
        archives_total: 0,
        archives_complete: 0,
        archives_reused: 0,
        bytes_complete: 0,
        downloaded_bytes: 0,
        total_bytes: None,
        current_library: None,
        current_file: current.lock().unwrap().clone(),
        entries_extracted: 0,
        extracted_bytes: 0,
    }));
    let cancelled = Arc::new(AtomicBool::new(false));
    let (worker_state, worker_current, worker_cancelled) =
        (state.clone(), current.clone(), cancelled.clone());
    let (sender, completed) = mpsc::channel();
    let (phase_sender, phases) = mpsc::channel();
    std::thread::Builder::new()
        .name("chunk-natives".into())
        .spawn(move || {
            let result = (|| {
                check_cancel(&worker_cancelled)?;
                let platform = platform()?;
                let key = format!(
                    "{}-{}",
                    platform.os,
                    libraries::normalize_arch(&platform.arch)
                );
                let root = paths.prepare_native_directory(&instance_id, &metadata.id, &key)?;
                let _active = ActiveDownload::acquire(&root)?;
                let required = required_natives(&paths, &metadata, &platform)?;
                let _ = phase_sender.send(NativePhase::Downloading);
                {
                    let mut state = worker_state.lock().unwrap_or_else(|e| e.into_inner());
                    state.phase = NativePhase::Downloading;
                    state.archives_total = required.len();
                    state.total_bytes = required
                        .iter()
                        .try_fold(0_u64, |n, l| n.checked_add(l.library.download.size?));
                }
                let archives = libraries::download_required(
                    &paths,
                    required.iter().map(|n| n.library.clone()).collect(),
                    false,
                    &worker_current,
                    &worker_cancelled,
                    |library, file| {
                        let mut state = worker_state.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(file) = file {
                            state.archives_complete += 1;
                            if !file.reused {
                                state.downloaded_bytes =
                                    state.downloaded_bytes.saturating_add(file.bytes);
                            }
                            state.archives_reused += usize::from(file.reused);
                            state.bytes_complete = state.bytes_complete.saturating_add(file.bytes);
                            state.current_library = None;
                        } else {
                            state.current_library = Some(library.name.clone());
                        }
                    },
                    fetch,
                )?;
                // Keep shared archives stable while hashing and extracting them,
                // including against a library-service refresh on another worker.
                let _archives_active = archives
                    .iter()
                    .map(|a| ActiveDownload::acquire(&a.file.path))
                    .collect::<Result<Vec<_>, _>>()?;
                worker_state.lock().unwrap_or_else(|e| e.into_inner()).phase =
                    NativePhase::Extracting;
                let _ = phase_sender.send(NativePhase::Extracting);
                let (directory, reused, files) = extract_generation(
                    &root,
                    &required,
                    &archives,
                    &worker_cancelled,
                    |entries, bytes| {
                        let mut state = worker_state.lock().unwrap_or_else(|e| e.into_inner());
                        state.entries_extracted = entries;
                        state.extracted_bytes = bytes;
                    },
                )?;
                Ok(NativesResult {
                    directory,
                    archives,
                    extraction_reused: reused,
                    files,
                })
            })();
            worker_state.lock().unwrap_or_else(|e| e.into_inner()).phase = if result.is_ok() {
                NativePhase::Complete
            } else if worker_cancelled.load(Ordering::Relaxed) {
                NativePhase::Cancelled
            } else {
                NativePhase::Failed
            };
            if let Err(error) = &result {
                eprintln!("Native preparation failed: {error}");
            }
            let _ = sender.send(result);
        })
        .map_err(|e| format!("Could not start native preparation: {e}"))?;
    Ok(NativesTask {
        phases,
        completed: Some(completed),
        state,
        current,
        cancelled,
    })
}

fn check_cancel(cancelled: &AtomicBool) -> Result<(), String> {
    if cancelled.load(Ordering::Relaxed) {
        Err("Native preparation cancelled".into())
    } else {
        Ok(())
    }
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Stamp {
    sha1: String,
    size: u64,
}
type Receipt = BTreeMap<String, Stamp>;

fn regular_file(path: &Path) -> Result<(), String> {
    let m = fs::symlink_metadata(path)
        .map_err(|e| format!("Could not inspect {}: {e}", path.display()))?;
    if m.is_file() && !m.file_type().is_symlink() {
        Ok(())
    } else {
        Err(format!(
            "Expected a regular native file: {}",
            path.display()
        ))
    }
}
fn stamp(path: &Path, cancelled: &AtomicBool) -> Result<Stamp, String> {
    regular_file(path)?;
    let (hash, size) = download::hash_file(path, cancelled)?;
    Ok(Stamp {
        sha1: hex(&hash),
        size,
    })
}

/// A complete generation is published by a directory rename. Old content-addressed
/// generations remain usable if a new archive fails, or while a caller uses one.
fn extract_generation(
    root: &Path,
    required: &[RequiredNative],
    archives: &[LibraryFileResult],
    cancelled: &AtomicBool,
    mut progress: impl FnMut(usize, u64),
) -> Result<(PathBuf, bool, usize), String> {
    check_cancel(cancelled)?;
    require_directory(root).map_err(|e| e.to_string())?;
    let destination = root.join(generation_name(
        required
            .iter()
            .zip(archives.iter().map(|a| a.file.path.as_path())),
        cancelled,
    )?);
    if fs::symlink_metadata(&destination).is_ok() {
        require_directory(&destination).map_err(|e| e.to_string())?;
        if let Ok(receipt) = verify_generation(&destination, cancelled) {
            check_cancel(cancelled)?;
            progress(
                receipt.len(),
                receipt
                    .values()
                    .fold(0_u64, |n, s| n.saturating_add(s.size)),
            );
            return Ok((destination, true, receipt.len()));
        }
        // Do not replace or remove an existing tree containing links/special files.
        collect_files(&destination, &destination, &mut Vec::new())?;
    }
    let staging = root.join(format!(".extract-{}", crate::instances::new_id()));
    fs::create_dir(&staging).map_err(|e| format!("Could not stage native extraction: {e}"))?;
    let result = (|| {
        let mut names = HashSet::new();
        let mut total = 0_u64;
        let mut entries = 0_usize;
        for (native, archive) in required.iter().zip(archives) {
            check_cancel(cancelled)?;
            regular_file(&archive.file.path)?;
            let file = File::open(&archive.file.path).map_err(|e| e.to_string())?;
            let mut zip = zip::ZipArchive::new(file)
                .map_err(|e| format!("Invalid native archive {}: {e}", native.library.name))?;
            // Reject duplicates inside a JAR rather than relying on ZIP reader
            // selection. Across JARs, the first metadata entry wins, case folded.
            if zip.has_duplicate_names() {
                return Err("Duplicate native archive entries".into());
            }
            if zip.len() > MAX_ENTRIES.saturating_sub(entries) {
                return Err("Too many native entries".into());
            }
            for i in 0..zip.len() {
                check_cancel(cancelled)?;
                entries += 1;
                let mut entry = zip
                    .by_index(i)
                    .map_err(|e| format!("Could not read native entry: {e}"))?;
                let name = entry.name().map_err(|e| e.to_string())?.into_owned();
                let path = validate_asset_name(name.strip_suffix('/').unwrap_or(&name))
                    .map_err(|_| format!("Unsafe native archive entry path: {name:?}"))?;
                if entry.is_symlink()
                    || entry.encrypted()
                    || entry
                        .unix_mode()
                        .is_some_and(|mode| !matches!(mode & 0o170000, 0 | 0o040000 | 0o100000))
                {
                    return Err(format!("Unsafe native archive entry: {name}"));
                }
                if name.eq_ignore_ascii_case(RECEIPT) {
                    return Err("Native archive uses a reserved receipt filename".into());
                }
                if name
                    .split('/')
                    .next()
                    .is_some_and(|s| s.eq_ignore_ascii_case("META-INF"))
                    || native.exclude.iter().any(|p| name.starts_with(p))
                {
                    continue;
                }
                let target = staging.join(&path);
                if entry.is_dir() {
                    prepare_parents(&staging, &path)?;
                    ensure_directory(&target).map_err(|e| e.to_string())?;
                    continue;
                }
                // Consistent collision behavior on case-sensitive and insensitive hosts.
                if !names.insert(name.to_lowercase()) {
                    continue;
                }
                if entry.size() > MAX_EXTRACTED_BYTES.saturating_sub(total) {
                    return Err("Native extraction exceeds 2 GiB".into());
                }
                prepare_parents(&staging, &path)?;
                let mut output = OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .open(&target)
                    .map_err(|e| format!("Could not create native {name}: {e}"))?;
                let mut bytes = 0;
                let mut buffer = [0_u8; 64 * 1024];
                loop {
                    check_cancel(cancelled)?;
                    let n = entry
                        .read(&mut buffer)
                        .map_err(|e| format!("Could not extract {name}: {e}"))?;
                    if n == 0 {
                        break;
                    }
                    bytes += n as u64;
                    total += n as u64;
                    if total > MAX_EXTRACTED_BYTES {
                        return Err("Native extraction exceeds 2 GiB".into());
                    }
                    output
                        .write_all(&buffer[..n])
                        .map_err(|e| format!("Could not write native {name}: {e}"))?;
                    progress(names.len(), total);
                }
                if bytes != entry.size() {
                    return Err(format!("Native entry size mismatch: {name}"));
                }
                output.sync_all().map_err(|e| e.to_string())?;
            }
        }
        let receipt = scan_generation(&staging, cancelled)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(staging.join(RECEIPT))
            .map_err(|e| e.to_string())?;
        serde_json::to_writer(&mut file, &receipt).map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
        drop(file);
        check_cancel(cancelled)?;
        // Normally absent: changed archives produce a new fingerprint. If a
        // generation was damaged, keep it until its replacement is ready.
        let old = if fs::symlink_metadata(&destination).is_ok() {
            let old = root.join(format!(".previous-{}", crate::instances::new_id()));
            fs::rename(&destination, &old).map_err(|e| e.to_string())?;
            Some(old)
        } else {
            None
        };
        if let Err(error) = fs::rename(&staging, &destination) {
            if let Some(old) = &old {
                fs::rename(old, &destination).map_err(|rollback| format!("Could not publish natives: {error}; previous output remains at {} (rollback failed: {rollback})", old.display()))?;
            }
            return Err(format!("Could not publish natives: {error}"));
        }
        if let Some(old) = old {
            if let Err(error) = remove_owned_tree(root, &old) {
                eprintln!("Could not remove replaced native generation: {error}");
            }
        }
        Ok((destination, false, receipt.len()))
    })();
    if result.is_err() {
        if let Err(error) = remove_owned_tree(root, &staging) {
            return Err(format!(
                "{}; extraction cleanup failed: {error}",
                result.unwrap_err()
            ));
        }
    }
    result
}

fn prepare_parents(root: &Path, relative: &Path) -> Result<(), String> {
    super::archive::prepare_parents(root, relative)
}
fn collect_files(root: &Path, directory: &Path, files: &mut Vec<PathBuf>) -> Result<(), String> {
    require_directory(directory).map_err(|e| e.to_string())?;
    for entry in fs::read_dir(directory).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let kind = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        if kind.file_type().is_symlink() {
            return Err("Native directory contains a link".into());
        }
        if kind.is_dir() {
            collect_files(root, &path, files)?;
        } else if kind.is_file() {
            if path != root.join(RECEIPT) {
                files.push(path);
            }
        } else {
            return Err("Native directory contains a special file".into());
        }
    }
    Ok(())
}
fn scan_generation(root: &Path, cancelled: &AtomicBool) -> Result<Receipt, String> {
    let mut files = Vec::new();
    collect_files(root, root, &mut files)?;
    let mut receipt = BTreeMap::new();
    for file in files {
        check_cancel(cancelled)?;
        let name = file
            .strip_prefix(root)
            .map_err(|e| e.to_string())?
            .to_string_lossy()
            .replace('\\', "/");
        receipt.insert(name, stamp(&file, cancelled)?);
    }
    Ok(receipt)
}
fn generation_name<'a>(
    files: impl IntoIterator<Item = (&'a RequiredNative, &'a Path)>,
    cancelled: &AtomicBool,
) -> Result<String, String> {
    let mut signature = Context::new(&SHA1_FOR_LEGACY_USE_ONLY);
    signature.update(b"Chunk native extraction v1\0");
    for (native, file) in files {
        check_cancel(cancelled)?;
        let hash = stamp(file, cancelled)?;
        signature.update(
            &serde_json::to_vec(&(&native.library.relative_path, &native.exclude, hash))
                .map_err(|e| e.to_string())?,
        );
    }
    Ok(hex(signature.finish().as_ref()))
}
/// Validate a recorded generation without downloading or extracting anything.
pub(super) fn validate_installed_extraction(
    paths: &LauncherPaths,
    metadata: &MinecraftVersionMetadata,
    platform: &Platform,
    root: &Path,
    cancelled: &AtomicBool,
) -> Result<(), String> {
    let required = required_natives(paths, metadata, platform)?;
    let archives = required
        .iter()
        .map(|n| paths.library_file(&n.library.relative_path))
        .collect::<Result<Vec<_>, _>>()?;
    let expected = generation_name(
        required.iter().zip(archives.iter().map(|p| p.as_path())),
        cancelled,
    )?;
    if root.file_name().and_then(|n| n.to_str()) != Some(expected.as_str()) {
        return Err(
            "Native extraction is stale for the selected archives; reinstall this version".into(),
        );
    }
    require_directory(root).map_err(|e| e.to_string())?;
    verify_generation(root, cancelled).map(|_| ())
}
fn verify_generation(root: &Path, cancelled: &AtomicBool) -> Result<Receipt, String> {
    let path = root.join(RECEIPT);
    regular_file(&path)?;
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|e| e.to_string())?
        .take(16 * 1024 * 1024)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let receipt: Receipt = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    if scan_generation(root, cancelled)? != receipt {
        return Err("Extracted native verification failed".into());
    }
    Ok(receipt)
}
/// Only launcher-created staging/retired siblings may be recursively removed.
fn remove_owned_tree(root: &Path, path: &Path) -> Result<(), String> {
    require_directory(root).map_err(|e| e.to_string())?;
    require_directory(path).map_err(|e| e.to_string())?;
    let base = fs::canonicalize(root).map_err(|e| e.to_string())?;
    let target = fs::canonicalize(path).map_err(|e| e.to_string())?;
    if target.parent() != Some(base.as_path())
        || !target.file_name().is_some_and(|s| {
            let s = s.to_string_lossy();
            s.starts_with(".extract-") || s.starts_with(".previous-")
        })
    {
        return Err("Refusing to remove an unowned native directory".into());
    }
    collect_files(&target, &target, &mut Vec::new())?;
    fs::remove_dir_all(target).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::minecraft::version_metadata::{Download, Library};
    use serde_json::json;
    use std::{
        io::{self, Cursor},
        time::Duration,
    };
    use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

    struct Temp(LauncherPaths);
    impl Temp {
        fn new() -> Self {
            let root = std::env::temp_dir()
                .join(format!("chunk-natives-test-{}", crate::instances::new_id()));
            let paths = LauncherPaths::at(root);
            assert!(paths.initialize().is_empty());
            let instance = paths.instance("stable-id").unwrap();
            fs::create_dir(&instance.root).unwrap();
            fs::create_dir(&instance.minecraft).unwrap();
            fs::write(instance.metadata, b"original metadata").unwrap();
            Self(paths)
        }
        fn assert_clean(&self) {
            fn visit(root: &Path) {
                for entry in fs::read_dir(root).unwrap() {
                    let path = entry.unwrap().path();
                    let name = path.file_name().unwrap().to_string_lossy();
                    assert!(
                        !name.starts_with(".extract-")
                            && !name.starts_with(".previous-")
                            && !name.ends_with(".part"),
                        "{}",
                        path.display()
                    );
                    if path.is_dir() {
                        visit(&path);
                    }
                }
            }
            visit(self.0.application_data());
            assert_eq!(
                fs::read(self.0.instance("stable-id").unwrap().metadata).unwrap(),
                b"original metadata"
            );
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
                    .starts_with("chunk-natives-test-")
            );
            fs::remove_dir_all(root).unwrap();
        }
    }
    fn platform(os: &str, arch: &str) -> Platform {
        Platform {
            os: os.into(),
            arch: arch.into(),
            version: "10.0".into(),
            features: BTreeMap::new(),
        }
    }
    fn linux() -> Platform {
        platform("linux", "x86_64")
    }
    fn archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in entries {
            zip.start_file(
                name,
                SimpleFileOptions::default().compression_method(CompressionMethod::Deflated),
            )
            .unwrap();
            zip.write_all(bytes).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }
    fn descriptor(path: &str, bytes: &[u8]) -> Download {
        Download {
            url: format!("https://libraries.minecraft.net/{path}"),
            path: Some(path.into()),
            sha1: Some(hex(
                ring::digest::digest(&SHA1_FOR_LEGACY_USE_ONLY, bytes).as_ref()
            )),
            size: Some(bytes.len() as u64),
        }
    }
    fn library(bytes: &[u8]) -> Library {
        serde_json::from_value(json!({"name":"org.test:native:1", "natives":{"linux":"natives-linux"},
            "extract":{"exclude":["META-INF/", "skip/"]}, "downloads":{"classifiers":{"natives-linux":descriptor("org/test/native/1/native-1-natives-linux.jar",bytes)}}})).unwrap()
    }
    fn metadata(libraries: Vec<Library>) -> MinecraftVersionMetadata {
        let mut m = super::super::version_metadata::parse_metadata(
            include_bytes!("fixtures/version_metadata_modern.json"),
            "1.21.8",
        )
        .unwrap();
        m.libraries = libraries;
        m
    }
    fn response(bytes: Vec<u8>) -> DownloadResponse {
        DownloadResponse {
            content_length: Some(bytes.len() as u64),
            reader: Box::new(Cursor::new(bytes)),
        }
    }
    fn run(
        temp: &Temp,
        libraries: Vec<Library>,
        fetch: impl FnMut(&str) -> Result<DownloadResponse, String> + Send + 'static,
    ) -> NativesTask {
        start_with(
            temp.0.clone(),
            "stable-id".into(),
            metadata(libraries),
            || Ok(linux()),
            fetch,
        )
        .unwrap()
    }
    fn finish(mut task: NativesTask) -> (Result<NativesResult, String>, NativesProgress) {
        let result = task
            .completed
            .take()
            .unwrap()
            .recv_timeout(Duration::from_secs(10))
            .unwrap();
        (result, task.progress())
    }
    fn no_network(_: &str) -> Result<DownloadResponse, String> {
        panic!("unexpected network access")
    }

    #[test]
    fn classifier_maps_select_os_arch_and_skip_non_native_libraries() {
        let temp = Temp::new();
        let d = descriptor("native.jar", b"jar");
        let l: Library = serde_json::from_value(json!({"name":"org.test:lib:1", "natives":{"windows":"natives-windows-${arch}","linux":"natives-linux","osx":"natives-macos"},
            "downloads":{"artifact":descriptor("plain.jar", b"plain"),"classifiers":{"natives-windows-32":d,"natives-windows-64":d,"natives-windows-arm64":d,"natives-linux":d,"natives-macos":d,"natives-macos-arm64":d}}})).unwrap();
        for (os, arch, expected) in [
            ("windows", "x86", "natives-windows-32"),
            ("windows", "amd64", "natives-windows-64"),
            ("windows", "arm64", "natives-windows-arm64"),
            ("linux", "x86_64", "natives-linux"),
            ("osx", "aarch64", "natives-macos-arm64"),
        ] {
            let selected =
                required_natives(&temp.0, &metadata(vec![l.clone()]), &platform(os, arch)).unwrap();
            assert_eq!(selected.len(), 1);
            assert_eq!(selected[0].library.classifier.as_deref(), Some(expected));
        }
        let plain: Library =
            serde_json::from_value(json!({"name":"org.test:plain:1","downloads":{"artifact":d}}))
                .unwrap();
        assert!(
            required_natives(&temp.0, &metadata(vec![plain]), &linux())
                .unwrap()
                .is_empty()
        );
        assert!(
            required_natives(
                &temp.0,
                &metadata(vec![library(b"jar")]),
                &platform("windows", "x86_64")
            )
            .unwrap()
            .is_empty()
        );
        assert!(
            required_natives(&temp.0, &metadata(vec![l]), &platform("windows", "riscv64"))
                .unwrap_err()
                .contains("unsupported native architecture")
        );
    }

    #[test]
    fn modern_coordinate_classifiers_and_ordered_rules() {
        let temp = Temp::new();
        let mut libraries = Vec::new();
        for classifier in [
            "natives-linux",
            "natives-linux-arm64",
            "natives-linux-arm32",
            "natives-windows",
            "natives-macos-arm64",
        ] {
            libraries.push(serde_json::from_value::<Library>(json!({"name":format!("org.lwjgl:lwjgl:3:{classifier}"),"downloads":{"artifact":descriptor(&format!("{classifier}.jar"),b"jar")}})).unwrap());
        }
        for (os, arch, expected) in [
            ("linux", "x86_64", "natives-linux"),
            ("linux", "arm64", "natives-linux-arm64"),
            ("linux", "armv7l", "natives-linux-arm32"),
            ("windows", "x86_64", "natives-windows"),
            ("osx", "arm64", "natives-macos-arm64"),
        ] {
            let selected =
                required_natives(&temp.0, &metadata(libraries.clone()), &platform(os, arch))
                    .unwrap();
            assert_eq!(selected.len(), 1);
            assert_eq!(selected[0].library.classifier.as_deref(), Some(expected));
        }
        let mut l = library(b"jar");
        l.rules=Some(serde_json::from_value(json!([{"action":"allow"},{"action":"disallow","os":{"name":"linux"}},{"action":"allow","os":{"name":"linux","arch":"amd64","version":"^10\\."}}])).unwrap());
        assert_eq!(
            required_natives(&temp.0, &metadata(vec![l.clone()]), &linux())
                .unwrap()
                .len(),
            1
        );
        assert!(
            required_natives(
                &temp.0,
                &metadata(vec![l.clone()]),
                &platform("linux", "aarch64")
            )
            .unwrap()
            .is_empty()
        );
        l.clientreq = Some(false);
        assert!(
            required_natives(&temp.0, &metadata(vec![l]), &linux())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn extract_exclude_reuse_and_repair_without_changing_shared_archive() {
        let temp = Temp::new();
        let bytes = archive(&[
            ("liblwjgl.so", b"native"),
            ("nested/other.so", b"other"),
            ("META-INF/MANIFEST.MF", b"excluded"),
            ("skip/data", b"excluded"),
        ]);
        let l = library(&bytes);
        let expected = bytes.clone();
        let (result, progress) = finish(run(&temp, vec![l.clone()], move |_| {
            Ok(response(bytes.clone()))
        }));
        let result = result.unwrap();
        assert_eq!(progress.phase, NativePhase::Complete);
        assert_eq!(progress.archives_complete, 1);
        assert_eq!(progress.entries_extracted, 2);
        assert_eq!(progress.extracted_bytes, 11);
        assert_eq!(result.files, 2);
        assert!(!result.extraction_reused);
        assert_eq!(
            fs::read(result.directory.join("liblwjgl.so")).unwrap(),
            b"native"
        );
        assert!(!result.directory.join("META-INF").exists());
        assert!(!result.directory.join("skip").exists());
        assert!(
            result.directory.starts_with(
                temp.0
                    .native_directory("stable-id", "1.21.8", "linux-x86_64")
                    .unwrap()
            )
        );
        assert_eq!(fs::read(&result.archives[0].file.path).unwrap(), expected);
        let (reused, p) = finish(run(&temp, vec![l.clone()], no_network));
        let reused = reused.unwrap();
        assert!(reused.extraction_reused);
        assert!(reused.archives[0].file.reused);
        assert_eq!(p.archives_reused, 1);
        assert_eq!(result.directory, reused.directory);
        fs::write(result.directory.join("liblwjgl.so"), b"damaged").unwrap();
        let repaired = finish(run(&temp, vec![l], no_network)).0.unwrap();
        assert!(!repaired.extraction_reused);
        assert_eq!(
            fs::read(repaired.directory.join("liblwjgl.so")).unwrap(),
            b"native"
        );
        assert_eq!(fs::read(&repaired.archives[0].file.path).unwrap(), expected);
        temp.assert_clean();
    }

    #[test]
    fn traversal_absolute_and_unsafe_names_are_rejected_and_cleaned() {
        for name in [
            "../escape.so",
            "inside/../escape.so",
            "/absolute.so",
            "C:/native.dll",
            "C:\\native.dll",
            "\\\\server\\native.dll",
            "nested\\native.so",
            "NUL.dll",
            "bad./native.so",
        ] {
            let temp = Temp::new();
            let bytes = archive(&[("good.so", b"good"), (name, b"unsafe")]);
            let l = library(&bytes);
            let result = finish(run(&temp, vec![l], move |_| Ok(response(bytes.clone())))).0;
            assert!(result.is_err(), "{name}");
            temp.assert_clean();
            let root = temp
                .0
                .native_directory("stable-id", "1.21.8", "linux-x86_64")
                .unwrap();
            assert_eq!(fs::read_dir(root).unwrap().count(), 0);
        }
    }

    #[test]
    fn symlinks_inside_archives_are_rejected_even_when_excluded() {
        let temp = Temp::new();
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        zip.add_symlink(
            "META-INF/link",
            "../../outside",
            SimpleFileOptions::default(),
        )
        .unwrap();
        let bytes = zip.finish().unwrap().into_inner();
        let l = library(&bytes);
        assert!(
            finish(run(&temp, vec![l], move |_| Ok(response(bytes.clone()))))
                .0
                .unwrap_err()
                .contains("Unsafe native archive entry")
        );
        temp.assert_clean();
    }

    #[test]
    fn duplicate_files_across_archives_first_metadata_entry_wins() {
        let temp = Temp::new();
        let first = archive(&[("same.so", b"first")]);
        let second = archive(&[
            ("same.so", b"second"),
            ("SAME.SO", b"case collision"),
            ("other.so", b"other"),
        ]);
        let one = library(&first);
        let mut two = library(&second);
        two.name = "org.test:other:1".into();
        two.downloads
            .as_mut()
            .unwrap()
            .classifiers
            .insert("natives-linux".into(), descriptor("other.jar", &second));
        let result = finish(run(&temp, vec![one, two], move |url| {
            Ok(response(if url.ends_with("other.jar") {
                second.clone()
            } else {
                first.clone()
            }))
        }))
        .0
        .unwrap();
        assert_eq!(result.files, 2);
        assert_eq!(
            fs::read(result.directory.join("same.so")).unwrap(),
            b"first"
        );
        assert_eq!(
            fs::read(result.directory.join("other.so")).unwrap(),
            b"other"
        );
        temp.assert_clean();
    }

    #[test]
    fn changed_archive_produces_new_generation_and_failure_preserves_previous() {
        let temp = Temp::new();
        let a = archive(&[("native.so", b"first")]);
        let l = library(&a);
        let first = finish(run(&temp, vec![l], move |_| Ok(response(a.clone()))))
            .0
            .unwrap();
        let second_bytes = archive(&[("native.so", b"second")]);
        let second_lib = library(&second_bytes);
        let second = finish(run(&temp, vec![second_lib.clone()], move |_| {
            Ok(response(second_bytes.clone()))
        }))
        .0
        .unwrap();
        assert_ne!(first.directory, second.directory);
        assert_eq!(
            fs::read(first.directory.join("native.so")).unwrap(),
            b"first"
        );
        assert_eq!(
            fs::read(second.directory.join("native.so")).unwrap(),
            b"second"
        );
        let bad = archive(&[("fine.so", b"okay"), ("../escape.so", b"no")]);
        let mut bad_lib = library(&bad);
        bad_lib.name = "org.test:invalid:1".into();
        bad_lib
            .downloads
            .as_mut()
            .unwrap()
            .classifiers
            .insert("natives-linux".into(), descriptor("invalid.jar", &bad));
        assert!(
            finish(run(&temp, vec![bad_lib], move |_| Ok(response(
                bad.clone()
            ))))
            .0
            .is_err()
        );
        assert_eq!(
            fs::read(second.directory.join("native.so")).unwrap(),
            b"second"
        );
        let mut new = second_lib.clone();
        new.downloads
            .as_mut()
            .unwrap()
            .classifiers
            .get_mut("natives-linux")
            .unwrap()
            .sha1 = Some("0000000000000000000000000000000000000000".into());
        assert!(
            finish(run(&temp, vec![new], |_| Err("offline".into())))
                .0
                .unwrap_err()
                .contains("offline")
        );
        let shared = &second.archives[0].file.path;
        assert!(shared.is_file());
        let before = fs::read(shared).unwrap();
        let retry = finish(run(&temp, vec![second_lib], no_network)).0.unwrap();
        assert!(retry.extraction_reused);
        assert_eq!(before, fs::read(shared).unwrap());
        temp.assert_clean();
    }

    #[test]
    fn wrong_checksum_and_truncated_response_leave_no_partial_archives() {
        let temp = Temp::new();
        let bytes = archive(&[("native.so", b"good")]);
        let l = library(&bytes);
        let mut bad = bytes.clone();
        bad[0] ^= 1;
        assert!(
            finish(run(&temp, vec![l.clone()], move |_| Ok(response(
                bad.clone()
            ))))
            .0
            .unwrap_err()
            .contains("SHA-1")
        );
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("interrupted"))
            }
        }
        assert!(
            finish(run(&temp, vec![l.clone()], |_| Ok(DownloadResponse {
                reader: Box::new(Broken),
                content_length: None
            })))
            .0
            .unwrap_err()
            .contains("interrupted")
        );
        temp.assert_clean();
        assert!(
            finish(run(&temp, vec![l], move |_| Ok(response(bytes.clone()))))
                .0
                .is_ok()
        );
    }

    #[test]
    fn invalid_zip_and_file_directory_conflicts_cleanup_output() {
        for bytes in [
            b"not a zip".to_vec(),
            archive(&[("directory", b"file"), ("directory/child.so", b"conflict")]),
        ] {
            let temp = Temp::new();
            let l = library(&bytes);
            assert!(
                finish(run(&temp, vec![l], move |_| Ok(response(bytes.clone()))))
                    .0
                    .is_err()
            );
            temp.assert_clean();
        }
    }

    #[test]
    fn cancellation_during_download_releases_locks_and_cleans_temporary_files() {
        let temp = Temp::new();
        let bytes = archive(&[("native.so", b"good")]);
        let l = library(&bytes);
        let (started, wait) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let mut task = run(&temp, vec![l.clone()], move |_| {
            started.send(()).unwrap();
            released.recv().unwrap();
            Ok(response(bytes.clone()))
        });
        wait.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(task.progress().phase, NativePhase::Downloading);
        task.cancel();
        release.send(()).unwrap();
        let result = task
            .completed
            .take()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        assert!(result.unwrap_err().contains("cancelled"));
        assert_eq!(task.progress().phase, NativePhase::Cancelled);
        temp.assert_clean();
        let bytes = archive(&[("native.so", b"good")]);
        assert!(
            finish(run(&temp, vec![l], move |_| Ok(response(bytes.clone()))))
                .0
                .is_ok()
        );
    }

    #[test]
    fn cancellation_during_extraction_preserves_prior_output() {
        let temp = Temp::new();
        let bytes = archive(&[("native.so", b"first")]);
        let first = finish(run(&temp, vec![library(&bytes)], move |_| {
            Ok(response(bytes.clone()))
        }))
        .0
        .unwrap();
        let bytes = archive(&[("native.so", &vec![1; 200_000])]);
        let l = library(&bytes);
        let required = required_natives(&temp.0, &metadata(vec![l]), &linux()).unwrap();
        let target = temp
            .0
            .prepare_library_parent(&required[0].library.relative_path)
            .unwrap();
        fs::write(&target, &bytes).unwrap();
        let files = vec![LibraryFileResult {
            library: required[0].library.clone(),
            file: download::DownloadResult {
                path: target,
                bytes: bytes.len() as u64,
                reused: true,
            },
        }];
        let root = temp
            .0
            .prepare_native_directory("stable-id", "1.21.8", "linux-x86_64")
            .unwrap();
        let cancelled = AtomicBool::new(false);
        assert!(
            extract_generation(&root, &required, &files, &cancelled, |_, _| cancelled
                .store(true, Ordering::Relaxed))
            .unwrap_err()
            .contains("cancelled")
        );
        assert_eq!(
            fs::read(first.directory.join("native.so")).unwrap(),
            b"first"
        );
        temp.assert_clean();
    }

    #[test]
    fn duplicate_tasks_are_rejected_without_affecting_active_work() {
        let temp = Temp::new();
        let bytes = archive(&[("native.so", b"good")]);
        let l = library(&bytes);
        let (started, wait) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let first = run(&temp, vec![l.clone()], move |_| {
            started.send(()).unwrap();
            released.recv().unwrap();
            Ok(response(bytes.clone()))
        });
        wait.recv_timeout(Duration::from_secs(5)).unwrap();
        let second = run(&temp, vec![l], no_network);
        assert!(
            finish(second)
                .0
                .unwrap_err()
                .contains("already in progress")
        );
        release.send(()).unwrap();
        assert!(finish(first).0.is_ok());
        temp.assert_clean();
    }

    #[test]
    fn missing_instance_and_no_natives_are_handled_without_network() {
        let temp = Temp::new();
        let empty = finish(run(&temp, vec![], no_network)).0.unwrap();
        assert!(empty.directory.is_dir());
        assert_eq!(empty.files, 0);
        let task = start_with(
            temp.0.clone(),
            "missing".into(),
            metadata(vec![]),
            || Ok(linux()),
            no_network,
        )
        .unwrap();
        assert!(finish(task).0.unwrap_err().contains("unavailable"));
        assert!(
            temp.0
                .native_directory("../bad", "1.21.8", "linux")
                .is_err()
        );
        assert!(
            temp.0
                .native_directory("stable-id", "../bad", "linux")
                .is_err()
        );
        assert!(
            temp.0
                .native_directory("stable-id", "1.21.8", "../bad")
                .is_err()
        );
        temp.assert_clean();
    }
    #[test]
    fn exact_duplicate_names_within_archive_are_rejected() {
        let temp = Temp::new();
        let mut bytes = archive(&[("same.so", b"first"), ("else.so", b"second")]);
        // The writer refuses duplicates; emulate hostile central/local names.
        for i in 0..bytes.len().saturating_sub(6) {
            if &bytes[i..i + 7] == b"else.so" {
                bytes[i..i + 7].copy_from_slice(b"same.so");
            }
        }
        let l = library(&bytes);
        let error = finish(run(&temp, vec![l], move |_| Ok(response(bytes.clone()))))
            .0
            .unwrap_err();
        assert!(
            error.contains("Duplicate native archive entries"),
            "{error}"
        );
        temp.assert_clean();
    }

    #[test]
    fn crc_failure_does_not_publish_partial_output() {
        let temp = Temp::new();
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file(
            "native.so",
            SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
        )
        .unwrap();
        zip.write_all(b"unique payload").unwrap();
        let mut bytes = zip.finish().unwrap().into_inner();
        let offset = bytes
            .windows(14)
            .position(|v| v == b"unique payload")
            .unwrap();
        bytes[offset] ^= 1;
        let l = library(&bytes); // Valid metadata hash, bad ZIP CRC.
        assert!(
            finish(run(&temp, vec![l], move |_| Ok(response(bytes.clone()))))
                .0
                .is_err()
        );
        temp.assert_clean();
        assert_eq!(
            fs::read_dir(
                temp.0
                    .native_directory("stable-id", "1.21.8", "linux-x86_64")
                    .unwrap()
            )
            .unwrap()
            .count(),
            0
        );
    }

    #[test]
    fn native_parent_file_is_not_overwritten() {
        let temp = Temp::new();
        let client = temp.0.client_jar("stable-id", "1.21.8").unwrap();
        fs::create_dir(&client.versions).unwrap();
        fs::create_dir(&client.version).unwrap();
        fs::write(client.version.join("natives"), b"preserve me").unwrap();
        assert!(finish(run(&temp, vec![], no_network)).0.is_err());
        assert_eq!(
            fs::read(client.version.join("natives")).unwrap(),
            b"preserve me"
        );
        temp.assert_clean();
    }

    #[cfg(unix)]
    #[test]
    fn existing_native_parent_symlink_is_not_followed() {
        let temp = Temp::new();
        let client = temp.0.client_jar("stable-id", "1.21.8").unwrap();
        fs::create_dir(&client.versions).unwrap();
        fs::create_dir(&client.version).unwrap();
        let elsewhere = temp.0.application_data().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        fs::write(elsewhere.join("original"), b"preserve me").unwrap();
        std::os::unix::fs::symlink(&elsewhere, client.version.join("natives")).unwrap();
        assert!(finish(run(&temp, vec![], no_network)).0.is_err());
        assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 1);
        assert_eq!(
            fs::read(elsewhere.join("original")).unwrap(),
            b"preserve me"
        );
        fs::remove_file(client.version.join("natives")).unwrap();
        temp.assert_clean();
    }
}
