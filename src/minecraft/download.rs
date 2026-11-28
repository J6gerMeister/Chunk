//! Client downloads and shared streaming/verification primitives.
use super::{
    http::{self, DownloadResponse},
    version_manifest::VersionManifest,
    version_metadata::{self, Download, MinecraftVersionMetadata},
};
use crate::storage::paths::{ClientJarPaths, LauncherPaths, ensure_directory, require_directory};
use ring::digest::{Context, SHA1_FOR_LEGACY_USE_ONLY, SHA256};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadPhase {
    Preparing,
    CheckingExisting,
    Downloading,
    Verifying,
    Complete,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadProgress {
    pub phase: DownloadPhase,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
}

#[derive(Debug)]
pub struct DownloadResult {
    pub path: PathBuf,
    pub bytes: u64,
    pub reused: bool,
}

pub struct DownloadTask {
    completed: Option<Receiver<Result<DownloadResult, String>>>,
    progress: Arc<Mutex<DownloadProgress>>,
    cancelled: Arc<AtomicBool>,
}

impl DownloadTask {
    pub fn progress(&self) -> DownloadProgress {
        self.progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
    pub fn try_complete(&mut self) -> Option<Result<DownloadResult, String>> {
        let result = match self.completed.as_ref()?.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => {
                Err("Client download worker stopped unexpectedly".into())
            }
        };
        self.completed = None;
        Some(result)
    }
}
impl Drop for DownloadTask {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Resolve metadata through the existing asynchronous, cache-first service.
/// refresh forces a new JAR transfer; otherwise a verified existing JAR is reused.
pub fn request_client(
    paths: LauncherPaths,
    instance_id: &str,
    manifest: &VersionManifest,
    version_id: &str,
    refresh: bool,
) -> Result<DownloadTask, String> {
    let manifest = manifest.clone();
    let metadata_paths = paths.clone();
    let id = version_id.to_owned();
    start_with(
        paths,
        instance_id,
        version_id,
        refresh,
        move || {
            Ok(
                version_metadata::fetch_metadata(metadata_paths, &manifest, &id)?
                    .wait()?
                    .metadata,
            )
        },
        http::get_client,
    )
}

/// Use metadata that the version metadata service has already retrieved.
pub fn request_client_with_metadata(
    paths: LauncherPaths,
    instance_id: &str,
    metadata: MinecraftVersionMetadata,
    refresh: bool,
) -> Result<DownloadTask, String> {
    let id = metadata.id.clone();
    client_descriptor(&metadata)?;
    start_with(
        paths,
        instance_id,
        &id,
        refresh,
        move || Ok(metadata),
        http::get_client,
    )
}

pub(super) fn start_with(
    paths: LauncherPaths,
    instance_id: &str,
    version_id: &str,
    refresh: bool,
    metadata: impl FnOnce() -> Result<MinecraftVersionMetadata, String> + Send + 'static,
    download: impl FnOnce(&str) -> Result<DownloadResponse, String> + Send + 'static,
) -> Result<DownloadTask, String> {
    let target = paths.client_jar(instance_id, version_id)?;
    let active = ActiveDownload::acquire(&target.jar)?;
    let id = version_id.to_owned();
    let progress = Arc::new(Mutex::new(DownloadProgress {
        phase: DownloadPhase::Preparing,
        downloaded_bytes: 0,
        total_bytes: None,
    }));
    let cancelled = Arc::new(AtomicBool::new(false));
    let worker_progress = progress.clone();
    let worker_cancelled = cancelled.clone();
    let (sender, completed) = mpsc::channel();
    std::thread::Builder::new()
        .name("chunk-client-download".into())
        .spawn(move || {
            let result = (|| {
                check_cancelled(&worker_cancelled)?;
                let metadata = metadata()?;
                if metadata.id != id {
                    return Err(format!(
                        "Metadata ID {} does not match requested version {id}",
                        metadata.id
                    ));
                }
                let descriptor = client_descriptor(&metadata)?;
                transfer(
                    &paths,
                    &target,
                    descriptor,
                    refresh,
                    &worker_progress,
                    &worker_cancelled,
                    download,
                )
            })();
            if let Err(error) = &result {
                let phase = if worker_cancelled.load(Ordering::Relaxed) {
                    DownloadPhase::Cancelled
                } else {
                    DownloadPhase::Failed
                };
                worker_progress
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .phase = phase;
                eprintln!("Client download failed: {error}");
            }
            // Release before publishing completion so an immediate retry can proceed.
            drop(active);
            let _ = sender.send(result);
        })
        .map_err(|e| format!("Could not start client download: {e}"))?;
    Ok(DownloadTask {
        completed: Some(completed),
        progress,
        cancelled,
    })
}

fn client_descriptor(metadata: &MinecraftVersionMetadata) -> Result<&Download, String> {
    let client = metadata
        .downloads
        .as_ref()
        .and_then(|d| d.client.as_ref())
        .ok_or("Version metadata has no client download information")?;
    http::validate_client_url(&client.url)?;
    expected_hash(
        client
            .sha1
            .as_deref()
            .ok_or("Client download is missing its required SHA-1 hash")?,
    )?;
    Ok(client)
}

fn check_cancelled(cancelled: &AtomicBool) -> Result<(), String> {
    if cancelled.load(Ordering::Relaxed) {
        Err("Download cancelled".into())
    } else {
        Ok(())
    }
}

fn update(
    progress: &Mutex<DownloadProgress>,
    phase: DownloadPhase,
    bytes: u64,
    total: Option<u64>,
) {
    *progress.lock().unwrap_or_else(|e| e.into_inner()) = DownloadProgress {
        phase,
        downloaded_bytes: bytes,
        total_bytes: total,
    };
}

fn transfer(
    paths: &LauncherPaths,
    target: &ClientJarPaths,
    descriptor: &Download,
    refresh: bool,
    progress: &Mutex<DownloadProgress>,
    cancelled: &AtomicBool,
    download: impl FnOnce(&str) -> Result<DownloadResponse, String>,
) -> Result<DownloadResult, String> {
    require_directory(paths.application_data()).map_err(|e| e.to_string())?;
    require_directory(&paths.instances()).map_err(|e| e.to_string())?;
    require_directory(&target.instance.root)
        .map_err(|e| format!("Instance directory is unavailable: {e}"))?;
    for directory in [
        &target.instance.minecraft,
        &target.versions,
        &target.version,
    ] {
        ensure_directory(directory)
            .map_err(|e| format!("Could not prepare {}: {e}", directory.display()))?;
    }
    transfer_file(
        &target.jar,
        descriptor,
        refresh,
        progress,
        cancelled,
        download,
    )
}

/// Parents must be prepared and checked by the caller's centralized storage paths.
/// SHA-1 is preferred; without it, only metadata size can validate an existing file.
/// If neither is available, always fetch and validate the response framing/length.
pub(super) fn transfer_file(
    target: &Path,
    descriptor: &Download,
    refresh: bool,
    progress: &Mutex<DownloadProgress>,
    cancelled: &AtomicBool,
    download: impl FnOnce(&str) -> Result<DownloadResponse, String>,
) -> Result<DownloadResult, String> {
    transfer_file_validated(
        target,
        descriptor,
        refresh,
        progress,
        cancelled,
        download,
        |_| Ok(()),
    )
}

/// Optional format validation also runs before publishing a verified temporary file.
pub(super) fn transfer_file_validated(
    target: &Path,
    descriptor: &Download,
    refresh: bool,
    progress: &Mutex<DownloadProgress>,
    cancelled: &AtomicBool,
    download: impl FnOnce(&str) -> Result<DownloadResponse, String>,
    validate: impl Fn(&Path) -> Result<(), String>,
) -> Result<DownloadResult, String> {
    let expected = descriptor
        .sha1
        .as_deref()
        .map(expected_hash)
        .transpose()?
        .map(FileChecksum::Sha1);
    transfer_with_checksum(
        target, descriptor, refresh, progress, cancelled, download, validate, expected,
    )
}

#[derive(Clone, Copy)]
pub(super) enum FileChecksum {
    Sha1([u8; 20]),
    Sha256([u8; 32]),
}
impl FileChecksum {
    pub(super) fn sha256(value: &str) -> Result<Self, String> {
        Ok(Self::Sha256(parse_hex(value, "SHA-256")?))
    }
    fn verify(self, path: &Path, cancelled: &AtomicBool) -> Result<(bool, u64), String> {
        let (expected, algorithm): (&[u8], _) = match &self {
            Self::Sha1(value) => (value, &SHA1_FOR_LEGACY_USE_ONLY),
            Self::Sha256(value) => (value, &SHA256),
        };
        let (actual, size) = digest_file(path, cancelled, algorithm)?;
        Ok((actual == expected, size))
    }
    fn name(self) -> &'static str {
        match self {
            Self::Sha1(_) => "SHA-1",
            Self::Sha256(_) => "SHA-256",
        }
    }
}

/// Shared streaming transfer with the distribution's supplied digest algorithm.
pub(super) fn transfer_with_checksum(
    target: &Path,
    descriptor: &Download,
    refresh: bool,
    progress: &Mutex<DownloadProgress>,
    cancelled: &AtomicBool,
    download: impl FnOnce(&str) -> Result<DownloadResponse, String>,
    validate: impl Fn(&Path) -> Result<(), String>,
    expected: Option<FileChecksum>,
) -> Result<DownloadResult, String> {
    update(
        progress,
        DownloadPhase::CheckingExisting,
        0,
        descriptor.size,
    );
    match fs::symlink_metadata(target) {
        Ok(metadata) => {
            if !metadata.is_file() || metadata.file_type().is_symlink() {
                return Err(
                    "Download destination must be a regular file, not a directory or link".into(),
                );
            }
            if !refresh {
                let bytes = metadata.len();
                let valid = match expected {
                    Some(expected) => {
                        let (valid, size) = expected.verify(target, cancelled)?;
                        valid
                            && descriptor
                                .size
                                .is_none_or(|expected_size| expected_size == size)
                    }
                    None => descriptor.size == Some(bytes),
                };
                if valid && validate(target).is_ok() {
                    update(progress, DownloadPhase::Complete, bytes, Some(bytes));
                    return Ok(DownloadResult {
                        path: target.to_path_buf(),
                        bytes,
                        reused: true,
                    });
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("Could not inspect existing download: {e}")),
    }
    check_cancelled(cancelled)?;
    let mut response = download(&descriptor.url)?;
    if let (Some(size), Some(length)) = (descriptor.size, response.content_length) {
        if size != length {
            return Err(format!(
                "Download Content-Length {length} does not match metadata size {size}"
            ));
        }
    }
    let total = response.content_length.or(descriptor.size);
    update(progress, DownloadPhase::Downloading, 0, total);
    check_cancelled(cancelled)?;
    let temporary = target
        .parent()
        .ok_or("Download target has no parent")?
        .join(format!(".download-{}.part", crate::instances::new_id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|e| format!("Could not create temporary download: {e}"))?;
    let result = (|| -> Result<DownloadResult, String> {
        let mut buffer = [0_u8; 64 * 1024];
        let mut bytes = 0_u64;
        loop {
            check_cancelled(cancelled)?;
            let read = match response.reader.read(&mut buffer) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                other => other.map_err(|e| format!("Download stream was interrupted: {e}"))?,
            };
            if read == 0 {
                break;
            }
            bytes = bytes
                .checked_add(read as u64)
                .ok_or("Download size overflow")?;
            if total.is_some_and(|length| bytes > length) {
                return Err("Download stream exceeds the expected length".into());
            }
            file.write_all(&buffer[..read])
                .map_err(|e| format!("Could not write download: {e}"))?;
            update(progress, DownloadPhase::Downloading, bytes, total);
        }
        if total.is_some_and(|length| bytes != length) {
            return Err(format!(
                "Download ended after {bytes} bytes; expected {}",
                total.unwrap()
            ));
        }
        file.sync_all()
            .map_err(|e| format!("Could not sync download: {e}"))?;
        drop(file);
        update(progress, DownloadPhase::Verifying, bytes, total);
        let verified_bytes = if let Some(expected) = expected {
            let (valid, bytes) = expected.verify(&temporary, cancelled)?;
            if !valid {
                return Err(format!("Download {} verification failed", expected.name()));
            }
            bytes
        } else {
            fs::metadata(&temporary)
                .map_err(|e| format!("Could not verify downloaded size: {e}"))?
                .len()
        };
        if verified_bytes != bytes {
            return Err("Download changed during verification".into());
        }
        validate(&temporary)?;
        check_cancelled(cancelled)?;
        if let Ok(metadata) = fs::symlink_metadata(target) {
            if !metadata.is_file() || metadata.file_type().is_symlink() {
                return Err("Download destination changed to a non-file".into());
            }
        }
        fs::rename(&temporary, target)
            .map_err(|e| format!("Could not publish verified download: {e}"))?;
        update(progress, DownloadPhase::Complete, bytes, Some(bytes));
        Ok(DownloadResult {
            path: target.to_path_buf(),
            bytes,
            reused: false,
        })
    })();
    if result.is_err() {
        if let Err(cleanup) = fs::remove_file(&temporary) {
            return Err(format!(
                "{}; could not remove incomplete file {}: {cleanup}",
                result.unwrap_err(),
                temporary.display()
            ));
        }
    }
    result
}

pub(super) fn hash_file(path: &Path, cancelled: &AtomicBool) -> Result<([u8; 20], u64), String> {
    let (hash, size) = digest_file(path, cancelled, &SHA1_FOR_LEGACY_USE_ONLY)?;
    let mut result = [0; 20];
    result.copy_from_slice(&hash);
    Ok((result, size))
}
pub(super) fn sha256_file(path: &Path, cancelled: &AtomicBool) -> Result<(String, u64), String> {
    let (hash, size) = digest_file(path, cancelled, &SHA256)?;
    Ok((hash.iter().map(|b| format!("{b:02x}")).collect(), size))
}
fn digest_file(
    path: &Path,
    cancelled: &AtomicBool,
    algorithm: &'static ring::digest::Algorithm,
) -> Result<(Vec<u8>, u64), String> {
    let mut file = File::open(path).map_err(|e| {
        format!(
            "Could not read {} for checksum verification: {e}",
            path.display()
        )
    })?;
    let mut hash = Context::new(algorithm);
    let mut bytes = 0;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        check_cancelled(cancelled)?;
        let read = match file.read(&mut buffer) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            other => other.map_err(|e| format!("Could not verify downloaded file: {e}"))?,
        };
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
        bytes += read as u64;
    }
    Ok((hash.finish().as_ref().to_vec(), bytes))
}
pub(super) fn expected_hash(text: &str) -> Result<[u8; 20], String> {
    parse_hex(text, "SHA-1")
}
fn parse_hex<const N: usize>(text: &str, name: &str) -> Result<[u8; N], String> {
    if text.len() != N * 2 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!(
            "{name} must contain exactly {} hexadecimal characters",
            N * 2
        ));
    }
    let mut result = [0; N];
    for (output, pair) in result.iter_mut().zip(text.as_bytes().chunks_exact(2)) {
        fn digit(b: u8) -> u8 {
            if b.is_ascii_digit() {
                b - b'0'
            } else {
                b.to_ascii_lowercase() - b'a' + 10
            }
        }
        *output = digit(pair[0]) * 16 + digit(pair[1]);
    }
    Ok(result)
}

static ACTIVE: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
pub(super) struct ActiveDownload(PathBuf);
impl ActiveDownload {
    pub(super) fn acquire(target: &Path) -> Result<Self, String> {
        let absolute = std::path::absolute(target)
            .map_err(|e| format!("Invalid download target path: {e}"))?;
        let mut key = PathBuf::new();
        for component in absolute.components() {
            match component {
                Component::ParentDir => {
                    key.pop();
                }
                Component::CurDir => {}
                other => key.push(other.as_os_str()),
            }
        }
        #[cfg(windows)]
        let key = PathBuf::from(key.to_string_lossy().to_lowercase());
        if !ACTIVE
            .get_or_init(Default::default)
            .lock()
            .map_err(|_| "Download registry is unavailable")?
            .insert(key.clone())
        {
            return Err("A download for this target is already in progress".into());
        }
        Ok(Self(key))
    }
}
impl Drop for ActiveDownload {
    fn drop(&mut self) {
        ACTIVE
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Cursor, time::Duration};
    const INSTANCE: &str = "stable-instance-id";
    const VERSION: &str = "1.21.8";
    const ABC_SHA1: &str = "a9993e364706816aba3e25717850c26c9cd0d89d";

    struct TestPaths(LauncherPaths);
    impl TestPaths {
        fn new() -> Self {
            let paths = LauncherPaths::at(
                std::env::temp_dir()
                    .join(format!("chunk-client-test-{}", crate::instances::new_id())),
            );
            fs::create_dir_all(paths.instance(INSTANCE).unwrap().root).unwrap();
            Self(paths)
        }
        fn target(&self) -> ClientJarPaths {
            self.0.client_jar(INSTANCE, VERSION).unwrap()
        }
        fn seed(&self, bytes: &[u8]) {
            let target = self.target();
            fs::create_dir_all(&target.version).unwrap();
            fs::write(target.jar, bytes).unwrap();
        }
        fn assert_no_partial_files(&self) {
            let directory = self.target().version;
            if directory.exists() {
                for entry in fs::read_dir(directory).unwrap() {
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
            let root = fs::canonicalize(self.0.application_data()).unwrap();
            let temp = fs::canonicalize(std::env::temp_dir()).unwrap();
            assert_eq!(root.parent(), Some(temp.as_path()));
            assert!(
                root.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("chunk-client-test-")
            );
            fs::remove_dir_all(root).unwrap();
        }
    }
    fn metadata() -> MinecraftVersionMetadata {
        let mut metadata = version_metadata::parse_metadata(
            include_bytes!("fixtures/version_metadata_modern.json"),
            VERSION,
        )
        .unwrap();
        let client = metadata
            .downloads
            .as_mut()
            .unwrap()
            .client
            .as_mut()
            .unwrap();
        client.sha1 = Some(ABC_SHA1.into());
        client.size = Some(3);
        metadata
    }
    fn response(bytes: &[u8], length: Option<u64>) -> DownloadResponse {
        DownloadResponse {
            reader: Box::new(Cursor::new(bytes.to_vec())),
            content_length: length,
        }
    }
    fn start(
        paths: &TestPaths,
        refresh: bool,
        download: impl FnOnce(&str) -> Result<DownloadResponse, String> + Send + 'static,
    ) -> DownloadTask {
        start_with(
            paths.0.clone(),
            INSTANCE,
            VERSION,
            refresh,
            || Ok(metadata()),
            download,
        )
        .unwrap()
    }
    fn finish(mut task: DownloadTask) -> (Result<DownloadResult, String>, DownloadProgress) {
        let result = task
            .completed
            .take()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        (result, task.progress())
    }

    #[test]
    fn successful_download_verifies_known_sha1_and_uses_stable_instance_path() {
        let paths = TestPaths::new();
        let expected_url = metadata().downloads.unwrap().client.unwrap().url;
        let task = start(&paths, false, move |url| {
            assert_eq!(url, expected_url);
            Ok(response(b"abc", Some(3)))
        });
        let (result, progress) = finish(task);
        let result = result.unwrap();
        assert_eq!(result.path, paths.target().jar);
        assert_eq!(
            result.path,
            paths
                .0
                .instance(INSTANCE)
                .unwrap()
                .minecraft
                .join("versions/1.21.8/1.21.8.jar")
        );
        assert_eq!(result.bytes, 3);
        assert!(!result.reused);
        assert_eq!(fs::read(result.path).unwrap(), b"abc");
        assert_eq!(progress.phase, DownloadPhase::Complete);
        assert_eq!(progress.downloaded_bytes, 3);
        assert_eq!(progress.total_bytes, Some(3));
        assert!(!paths.0.assets().exists());
        assert!(!paths.0.libraries().exists());
        paths.assert_no_partial_files();
    }

    #[test]
    fn incorrect_sha1_is_rejected_without_publishing_a_file() {
        let paths = TestPaths::new();
        let task = start(&paths, false, |_| Ok(response(b"bad", Some(3))));
        let (result, progress) = finish(task);
        assert!(result.unwrap_err().contains("SHA-1 verification failed"));
        assert_eq!(progress.phase, DownloadPhase::Failed);
        assert!(!paths.target().jar.exists());
        paths.assert_no_partial_files();
    }

    #[test]
    fn missing_client_information_hash_and_non_https_urls_are_reported() {
        let paths = TestPaths::new();
        for variant in [
            "downloads",
            "client",
            "hash",
            "invalid-hash",
            "http",
            "unofficial",
        ] {
            let mut metadata = metadata();
            match variant {
                "downloads" => metadata.downloads = None,
                "client" => metadata.downloads.as_mut().unwrap().client = None,
                "hash" => {
                    metadata
                        .downloads
                        .as_mut()
                        .unwrap()
                        .client
                        .as_mut()
                        .unwrap()
                        .sha1 = None
                }
                "invalid-hash" => {
                    metadata
                        .downloads
                        .as_mut()
                        .unwrap()
                        .client
                        .as_mut()
                        .unwrap()
                        .sha1 = Some("invalid".into())
                }
                "http" => {
                    metadata
                        .downloads
                        .as_mut()
                        .unwrap()
                        .client
                        .as_mut()
                        .unwrap()
                        .url = "http://piston-data.mojang.com/client.jar".into()
                }
                _ => {
                    metadata
                        .downloads
                        .as_mut()
                        .unwrap()
                        .client
                        .as_mut()
                        .unwrap()
                        .url = "https://unofficial.example/client.jar".into()
                }
            }
            assert!(
                request_client_with_metadata(paths.0.clone(), INSTANCE, metadata, false).is_err(),
                "accepted {variant}"
            );
        }
        assert!(!paths.target().version.exists());
    }

    #[test]
    fn network_and_metadata_failures_do_not_leave_downloads_or_locks() {
        let paths = TestPaths::new();
        let task = start(&paths, false, |_| Err("mock network failure".into()));
        assert!(finish(task).0.unwrap_err().contains("mock network failure"));
        paths.assert_no_partial_files();
        let task = start_with(
            paths.0.clone(),
            INSTANCE,
            VERSION,
            false,
            || Err("mock metadata failure".into()),
            |_| panic!("must not request JAR"),
        )
        .unwrap();
        assert!(
            finish(task)
                .0
                .unwrap_err()
                .contains("mock metadata failure")
        );
        // Failed requests release the target so a subsequent attempt can succeed.
        assert!(
            finish(start(&paths, false, |_| Ok(response(b"abc", Some(3)))))
                .0
                .is_ok()
        );
    }

    struct InterruptedReader {
        first: bool,
    }
    impl Read for InterruptedReader {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if self.first {
                self.first = false;
                buffer[..2].copy_from_slice(b"ab");
                Ok(2)
            } else {
                Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "mock connection lost",
                ))
            }
        }
    }

    #[test]
    fn interrupted_and_truncated_streams_are_cleaned_up() {
        let paths = TestPaths::new();
        let task = start(&paths, false, |_| {
            Ok(DownloadResponse {
                reader: Box::new(InterruptedReader { first: true }),
                content_length: Some(3),
            })
        });
        assert!(finish(task).0.unwrap_err().contains("interrupted"));
        assert!(!paths.target().jar.exists());
        paths.assert_no_partial_files();
        let task = start(&paths, false, |_| Ok(response(b"ab", Some(3))));
        assert!(finish(task).0.unwrap_err().contains("ended after 2 bytes"));
        assert!(!paths.target().jar.exists());
        paths.assert_no_partial_files();
        let task = start(&paths, false, |_| Ok(response(b"abc", Some(4))));
        assert!(finish(task).0.unwrap_err().contains("Content-Length"));
        paths.assert_no_partial_files();
    }

    #[test]
    fn valid_existing_file_is_hashed_and_reused_without_network() {
        let paths = TestPaths::new();
        paths.seed(b"abc");
        let modified = fs::metadata(paths.target().jar)
            .unwrap()
            .modified()
            .unwrap();
        let (result, progress) = finish(start(&paths, false, |_| {
            panic!("verified client must be reused")
        }));
        assert!(result.unwrap().reused);
        assert_eq!(progress.phase, DownloadPhase::Complete);
        assert_eq!(
            fs::metadata(paths.target().jar)
                .unwrap()
                .modified()
                .unwrap(),
            modified
        );
        assert_eq!(fs::read(paths.target().jar).unwrap(), b"abc");
    }

    #[test]
    fn failed_refresh_preserves_existing_valid_file_and_removes_temporary_data() {
        let paths = TestPaths::new();
        paths.seed(b"abc");
        let path = paths.target().jar;
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        for bytes in [None, Some(b"bad".as_slice())] {
            let task = start(&paths, true, move |_| match bytes {
                None => Err("mock refresh failure".into()),
                Some(bytes) => Ok(response(bytes, Some(3))),
            });
            assert!(finish(task).0.is_err());
            assert_eq!(fs::read(&path).unwrap(), b"abc");
            assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
            paths.assert_no_partial_files();
        }
    }

    #[test]
    fn invalid_existing_file_is_only_replaced_after_successful_verification() {
        let paths = TestPaths::new();
        paths.seed(b"old broken data");
        assert!(
            finish(start(&paths, false, |_| Ok(response(b"bad", Some(3)))))
                .0
                .is_err()
        );
        assert_eq!(fs::read(paths.target().jar).unwrap(), b"old broken data");
        let (result, _) = finish(start(&paths, false, |_| Ok(response(b"abc", Some(3)))));
        assert!(!result.unwrap().reused);
        assert_eq!(fs::read(paths.target().jar).unwrap(), b"abc");
        paths.assert_no_partial_files();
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
    fn gated_task(paths: &TestPaths) -> (DownloadTask, mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (entered, entry) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let task = start(paths, false, move |_| {
            Ok(DownloadResponse {
                reader: Box::new(GatedReader {
                    stage: 0,
                    entered,
                    release: wait,
                }),
                content_length: Some(3),
            })
        });
        (task, entry, release)
    }

    #[test]
    fn progress_is_visible_while_streaming_and_duplicate_targets_are_prevented() {
        let paths = TestPaths::new();
        let (mut task, entry, release) = gated_task(&paths);
        entry.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(task.try_complete().is_none());
        assert_eq!(
            task.progress(),
            DownloadProgress {
                phase: DownloadPhase::Downloading,
                downloaded_bytes: 1,
                total_bytes: Some(3)
            }
        );
        let duplicate = start_with(
            paths.0.clone(),
            INSTANCE,
            VERSION,
            false,
            || panic!("duplicate must not load metadata"),
            |_| panic!("duplicate must not start HTTP"),
        );
        assert!(duplicate.err().unwrap().contains("already in progress"));
        release.send(()).unwrap();
        assert!(finish(task).0.is_ok());
        assert!(
            finish(start(&paths, false, |_| panic!("must reuse")))
                .0
                .unwrap()
                .reused
        );
    }

    #[test]
    fn cancellation_removes_temporary_files_and_releases_target() {
        let paths = TestPaths::new();
        let (task, entry, release) = gated_task(&paths);
        entry.recv_timeout(Duration::from_secs(5)).unwrap();
        task.cancel();
        release.send(()).unwrap();
        let (result, progress) = finish(task);
        assert!(result.unwrap_err().contains("cancelled"));
        assert_eq!(progress.phase, DownloadPhase::Cancelled);
        assert!(!paths.target().jar.exists());
        paths.assert_no_partial_files();
        assert!(
            finish(start(&paths, false, |_| Ok(response(b"abc", None))))
                .0
                .is_ok()
        );
    }

    #[test]
    fn unknown_content_length_is_supported_and_instance_targets_are_independent() {
        let paths = TestPaths::new();
        fs::create_dir_all(paths.0.instance("other-instance").unwrap().root).unwrap();
        let (task, entry, release) = gated_task(&paths);
        entry.recv_timeout(Duration::from_secs(5)).unwrap();
        let other = start_with(
            paths.0.clone(),
            "other-instance",
            VERSION,
            false,
            || {
                let mut metadata = metadata();
                metadata
                    .downloads
                    .as_mut()
                    .unwrap()
                    .client
                    .as_mut()
                    .unwrap()
                    .size = None;
                Ok(metadata)
            },
            |_| Ok(response(b"abc", None)),
        )
        .unwrap();
        let (result, progress) = finish(other);
        assert_eq!(
            result.unwrap().path,
            paths.0.client_jar("other-instance", VERSION).unwrap().jar
        );
        assert_eq!(progress.phase, DownloadPhase::Complete);
        release.send(()).unwrap();
        assert!(finish(task).0.is_ok());
    }

    #[test]
    fn unsafe_targets_and_mismatched_metadata_are_rejected() {
        let paths = TestPaths::new();
        assert!(paths.0.client_jar("../outside", VERSION).is_err());
        assert!(paths.0.client_jar(INSTANCE, "../outside").is_err());
        let task = start_with(
            paths.0.clone(),
            INSTANCE,
            VERSION,
            false,
            || {
                let mut metadata = metadata();
                metadata.id = "different-version".into();
                Ok(metadata)
            },
            |_| panic!("must not download"),
        )
        .unwrap();
        assert!(finish(task).0.unwrap_err().contains("does not match"));
        assert!(!paths.target().jar.exists());
    }

    #[cfg(windows)]
    #[test]
    fn publish_failure_preserves_original_verified_file() {
        let paths = TestPaths::new();
        paths.seed(b"abc");
        let path = paths.target().jar;
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions).unwrap();
        let result = finish(start(&paths, true, |_| Ok(response(b"abc", Some(3))))).0;
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_readonly(false);
        fs::set_permissions(&path, permissions).unwrap();
        assert!(result.unwrap_err().contains("Could not publish"));
        assert_eq!(fs::read(path).unwrap(), b"abc");
        paths.assert_no_partial_files();
    }
}
