//! Shared content-addressed assets and legacy named layouts. No UI or launching.
use super::{
    download::{self, ActiveDownload, DownloadPhase, DownloadProgress},
    http::{self, DownloadResponse},
    version_manifest::ManifestSource,
    version_metadata::{AssetIndex as IndexDescriptor, Download, MinecraftVersionMetadata},
};
use crate::storage::paths::{LauncherPaths, require_directory, validate_asset_name};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
};

const MAX_INDEX_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetObject {
    pub hash: String,
    pub size: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetIndex {
    pub objects: BTreeMap<String, AssetObject>,
    #[serde(default, rename = "virtual")]
    pub virtual_assets: bool,
    #[serde(default)]
    pub map_to_resources: bool,
}

pub fn object_url(hash: &str) -> Result<String, String> {
    download::expected_hash(hash).map_err(|e| format!("Invalid asset hash: {e}"))?;
    let hash = hash.to_ascii_lowercase();
    Ok(format!(
        "https://resources.download.minecraft.net/{}/{}",
        &hash[..2],
        hash
    ))
}

pub fn parse_index(bytes: &[u8]) -> Result<AssetIndex, String> {
    if bytes.len() as u64 > MAX_INDEX_BYTES {
        return Err("Asset index exceeds 32 MiB".into());
    }
    let mut index: AssetIndex =
        serde_json::from_slice(bytes).map_err(|e| format!("Invalid asset index JSON: {e}"))?;
    let mut sizes = BTreeMap::new();
    let mut names = HashSet::new();
    for (name, object) in &mut index.objects {
        validate_asset_name(name)?;
        object_url(&object.hash)?;
        object.hash.make_ascii_lowercase();
        if let Some(size) = object.size {
            if sizes
                .insert(object.hash.clone(), size)
                .is_some_and(|previous| previous != size)
            {
                return Err(format!("Conflicting sizes for asset hash {}", object.hash));
            }
        }
        #[cfg(windows)]
        let key = if index.virtual_assets || index.map_to_resources {
            name.to_lowercase()
        } else {
            name.clone()
        };
        #[cfg(not(windows))]
        let key = name.clone();
        if !names.insert(key) {
            return Err(format!("Asset names collide on this platform: {name}"));
        }
    }
    if index.virtual_assets || index.map_to_resources {
        for name in &names {
            let mut prefix = String::new();
            let components: Vec<_> = name.split('/').collect();
            for component in &components[..components.len() - 1] {
                if !prefix.is_empty() {
                    prefix.push('/');
                }
                prefix.push_str(component);
                if names.contains(&prefix) {
                    return Err(format!("Asset file/directory name conflict: {prefix}"));
                }
            }
        }
    }
    Ok(index)
}

fn read_index(path: &Path) -> Result<AssetIndex, String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err("Asset index must be a regular file".into());
    }
    if metadata.len() > MAX_INDEX_BYTES {
        return Err("Asset index exceeds 32 MiB".into());
    }
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|e| e.to_string())?
        .take(MAX_INDEX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    parse_index(&bytes)
}

/// Bounded, validated offline read; normal requests perform this on their worker.
pub fn load_cached_index(
    paths: &LauncherPaths,
    descriptor: &IndexDescriptor,
) -> Result<AssetIndex, String> {
    for directory in [
        paths.application_data().to_path_buf(),
        paths.assets(),
        paths.asset_indexes(),
    ] {
        require_directory(&directory)
            .map_err(|e| format!("Asset index cache is unavailable: {e}"))?;
    }
    let path = paths.asset_index(&descriptor.id)?;
    let index = read_index(&path)?;
    if descriptor
        .download
        .size
        .is_some_and(|size| fs::metadata(&path).map_or(true, |m| m.len() != size))
    {
        return Err("Cached asset index size does not match version metadata".into());
    }
    if let Some(hash) = &descriptor.download.sha1 {
        let expected = download::expected_hash(hash)?;
        if download::hash_file(&path, &AtomicBool::new(false))?.0 != expected {
            return Err("Cached asset index SHA-1 does not match version metadata".into());
        }
    }
    Ok(index)
}

#[derive(Clone, Debug, Default)]
pub struct AssetOptions {
    pub refresh_index: bool,
    /// For map_to_resources indexes, also materialize <instance>/.minecraft/resources.
    /// A shared virtual tree is always produced for either legacy flag.
    pub instance_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssetPhase {
    LoadingIndex,
    DownloadingObjects,
    BuildingLegacy,
    Complete,
    Failed,
    Cancelled,
}
#[derive(Clone, Debug)]
pub struct AssetsProgress {
    pub phase: AssetPhase,
    pub objects_total: usize,
    pub objects_complete: usize,
    pub objects_reused: usize,
    /// Completed network object bytes; current_file reports an in-flight stream.
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub current_asset: Option<String>,
    pub current_file: DownloadProgress,
}
struct State {
    phase: AssetPhase,
    total: usize,
    complete: usize,
    reused: usize,
    downloaded: u64,
    total_bytes: Option<u64>,
    current: Option<String>,
}

#[derive(Debug)]
pub struct AssetsResult {
    pub index: AssetIndex,
    pub index_path: PathBuf,
    pub index_source: ManifestSource,
    pub warning: Option<String>,
    pub objects_downloaded: usize,
    pub objects_reused: usize,
    pub downloaded_bytes: u64,
    pub virtual_directory: Option<PathBuf>,
    pub resources_directory: Option<PathBuf>,
}

pub struct AssetsTask {
    completed: Option<Receiver<Result<AssetsResult, String>>>,
    state: Arc<Mutex<State>>,
    current: Arc<Mutex<DownloadProgress>>,
    cancelled: Arc<AtomicBool>,
}
impl AssetsTask {
    pub fn progress(&self) -> AssetsProgress {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        AssetsProgress {
            phase: state.phase,
            objects_total: state.total,
            objects_complete: state.complete,
            objects_reused: state.reused,
            downloaded_bytes: state.downloaded,
            total_bytes: state.total_bytes,
            current_asset: state.current.clone(),
            current_file: self
                .current
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
        }
    }
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
    pub fn try_complete(&mut self) -> Option<Result<AssetsResult, String>> {
        let result = match self.completed.as_ref()?.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => {
                Err("Asset download worker stopped unexpectedly".into())
            }
        };
        self.completed = None;
        Some(result)
    }
}
impl Drop for AssetsTask {
    fn drop(&mut self) {
        self.cancel();
    }
}

pub fn request_assets(
    paths: LauncherPaths,
    metadata: MinecraftVersionMetadata,
    options: AssetOptions,
) -> Result<AssetsTask, String> {
    start_with(
        paths,
        metadata,
        options,
        |url| http::get_asset_index(url, MAX_INDEX_BYTES),
        http::get_asset_object,
    )
}

pub(super) fn start_with(
    paths: LauncherPaths,
    metadata: MinecraftVersionMetadata,
    options: AssetOptions,
    index_download: impl FnOnce(&str) -> Result<DownloadResponse, String> + Send + 'static,
    mut object_download: impl FnMut(&str) -> Result<DownloadResponse, String> + Send + 'static,
) -> Result<AssetsTask, String> {
    let descriptor = metadata
        .asset_index
        .ok_or("Selected version has no asset index metadata")?;
    paths.asset_index(&descriptor.id)?;
    http::validate_metadata_url(&descriptor.download.url)?;
    if let Some(hash) = &descriptor.download.sha1 {
        download::expected_hash(hash)?;
    }
    if let Some(id) = &options.instance_id {
        paths.instance(id)?;
    }
    let state = Arc::new(Mutex::new(State {
        phase: AssetPhase::LoadingIndex,
        total: 0,
        complete: 0,
        reused: 0,
        downloaded: 0,
        total_bytes: None,
        current: None,
    }));
    let current = Arc::new(Mutex::new(DownloadProgress {
        phase: DownloadPhase::Preparing,
        downloaded_bytes: 0,
        total_bytes: descriptor.download.size,
    }));
    let cancelled = Arc::new(AtomicBool::new(false));
    let worker_state = state.clone();
    let worker_current = current.clone();
    let worker_cancelled = cancelled.clone();
    let (sender, completed) = mpsc::channel();
    std::thread::Builder::new()
        .name("chunk-assets-download".into())
        .spawn(move || {
            let result = (|| -> Result<AssetsResult, String> {
                check_cancel(&worker_cancelled)?;
                let (index, index_source, warning) = retrieve_index(
                    &paths,
                    &descriptor,
                    options.refresh_index,
                    &worker_current,
                    &worker_cancelled,
                    index_download,
                )?;
                let mut objects: BTreeMap<String, AssetObject> = BTreeMap::new();
                for object in index.objects.values() {
                    let value = objects
                        .entry(object.hash.clone())
                        .or_insert_with(|| object.clone());
                    if value.size.is_none() {
                        value.size = object.size;
                    }
                }
                let targets = objects
                    .keys()
                    .map(|hash| paths.asset_object(hash))
                    .collect::<Result<Vec<_>, _>>()?;
                let _active = targets
                    .iter()
                    .map(|target| ActiveDownload::acquire(target))
                    .collect::<Result<Vec<_>, _>>()?;
                {
                    let mut state = worker_state.lock().unwrap_or_else(|e| e.into_inner());
                    state.phase = AssetPhase::DownloadingObjects;
                    state.total = objects.len();
                    state.total_bytes = objects
                        .values()
                        .try_fold(0_u64, |n, object| n.checked_add(object.size?));
                }
                let mut downloaded = 0;
                let mut reused = 0;
                let mut bytes = 0_u64;
                for object in objects.values() {
                    check_cancel(&worker_cancelled)?;
                    worker_state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .current = Some(object.hash.clone());
                    let target = paths.prepare_asset_object(&object.hash)?;
                    let download = object_descriptor(object)?;
                    let file = download::transfer_file(
                        &target,
                        &download,
                        false,
                        &worker_current,
                        &worker_cancelled,
                        |url| object_download(url),
                    )
                    .map_err(|e| format!("Asset {}: {e}", object.hash))?;
                    if file.reused {
                        reused += 1;
                    } else {
                        downloaded += 1;
                        bytes = bytes.saturating_add(file.bytes);
                    }
                    let mut state = worker_state.lock().unwrap_or_else(|e| e.into_inner());
                    state.complete += 1;
                    state.reused = reused;
                    state.downloaded = bytes;
                    state.current = None;
                }
                let mut virtual_directory = None;
                let mut resources_directory = None;
                if index.virtual_assets || index.map_to_resources {
                    worker_state.lock().unwrap_or_else(|e| e.into_inner()).phase =
                        AssetPhase::BuildingLegacy;
                    // An empty legacy index still has a valid named layout root.
                    virtual_directory = Some(paths.prepare_asset_virtual(&descriptor.id)?);
                    if index.map_to_resources {
                        if let Some(instance) = &options.instance_id {
                            resources_directory = Some(paths.prepare_asset_resources(instance)?);
                        }
                    }
                    for (name, object) in &index.objects {
                        check_cancel(&worker_cancelled)?;
                        worker_state
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .current = Some(name.clone());
                        let source = paths.asset_object(&object.hash)?;
                        let target = paths.prepare_asset_virtual_file(&descriptor.id, name)?;
                        materialize(&source, &target, object, &worker_current, &worker_cancelled)?;
                        if index.map_to_resources {
                            if let Some(instance) = &options.instance_id {
                                let target = paths.prepare_asset_resources_file(instance, name)?;
                                materialize(
                                    &source,
                                    &target,
                                    object,
                                    &worker_current,
                                    &worker_cancelled,
                                )?;
                            }
                        }
                    }
                }
                Ok(AssetsResult {
                    index,
                    index_path: paths.asset_index(&descriptor.id)?,
                    index_source,
                    warning,
                    objects_downloaded: downloaded,
                    objects_reused: reused,
                    downloaded_bytes: bytes,
                    virtual_directory,
                    resources_directory,
                })
            })();
            {
                let mut state = worker_state.lock().unwrap_or_else(|e| e.into_inner());
                state.phase = if result.is_ok() {
                    AssetPhase::Complete
                } else if worker_cancelled.load(Ordering::Relaxed) {
                    AssetPhase::Cancelled
                } else {
                    AssetPhase::Failed
                };
                if result.is_ok() {
                    state.current = None;
                }
            }
            if let Err(error) = &result {
                eprintln!("Asset download failed: {error}");
            }
            let _ = sender.send(result);
        })
        .map_err(|e| format!("Could not start asset downloads: {e}"))?;
    Ok(AssetsTask {
        completed: Some(completed),
        state,
        current,
        cancelled,
    })
}

fn check_cancel(cancelled: &AtomicBool) -> Result<(), String> {
    if cancelled.load(Ordering::Relaxed) {
        Err("Asset download cancelled".into())
    } else {
        Ok(())
    }
}
fn object_descriptor(object: &AssetObject) -> Result<Download, String> {
    Ok(Download {
        url: object_url(&object.hash)?,
        sha1: Some(object.hash.clone()),
        size: object.size,
        path: None,
    })
}

fn retrieve_index(
    paths: &LauncherPaths,
    descriptor: &IndexDescriptor,
    refresh: bool,
    progress: &Mutex<DownloadProgress>,
    cancelled: &AtomicBool,
    download: impl FnOnce(&str) -> Result<DownloadResponse, String>,
) -> Result<(AssetIndex, ManifestSource, Option<String>), String> {
    let target = paths.asset_index(&descriptor.id)?;
    let _active = ActiveDownload::acquire(&target)?;
    let cached = load_cached_index(paths, descriptor);
    if !refresh {
        if let Ok(index) = &cached {
            return Ok((index.clone(), ManifestSource::Cache, None));
        }
    }
    let network = (|| -> Result<AssetIndex, String> {
        paths.prepare_asset_indexes()?;
        download::transfer_file_validated(
            &target,
            &descriptor.download,
            true,
            progress,
            cancelled,
            download,
            |temporary| read_index(temporary).map(|_| ()),
        )?;
        read_index(&target)
    })();
    match network {
        Ok(index) => Ok((index, ManifestSource::Network, None)),
        Err(error) => match cached {
            Ok(index) => {
                let warning = format!(
                    "Asset index refresh failed: {error}. Using the validated cached index."
                );
                eprintln!("{warning}");
                Ok((index, ManifestSource::Cache, Some(warning)))
            }
            Err(cache_error) => Err(format!(
                "Could not retrieve asset index {}: {error}. Cache fallback also failed: {cache_error}",
                descriptor.id
            )),
        },
    }
}

fn materialize(
    source: &Path,
    target: &Path,
    object: &AssetObject,
    progress: &Mutex<DownloadProgress>,
    cancelled: &AtomicBool,
) -> Result<(), String> {
    let _active = ActiveDownload::acquire(target)?;
    let descriptor = object_descriptor(object)?;
    download::transfer_file(target, &descriptor, false, progress, cancelled, |_| {
        let metadata = fs::symlink_metadata(source).map_err(|e| e.to_string())?;
        if !metadata.is_file() || metadata.file_type().is_symlink() {
            return Err("Asset object must be a regular file".into());
        }
        Ok(DownloadResponse {
            reader: Box::new(File::open(source).map_err(|e| e.to_string())?),
            content_length: Some(metadata.len()),
        })
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{
        io::{self, Cursor},
        sync::atomic::AtomicUsize,
        time::Duration,
    };
    const HASH: &str = "a9993e364706816aba3e25717850c26c9cd0d89d";
    const INDEX_ID: &str = "fixture-index";

    struct TestPaths(LauncherPaths);
    impl TestPaths {
        fn new() -> Self {
            Self(LauncherPaths::at(std::env::temp_dir().join(format!(
                "chunk-assets-test-{}",
                crate::instances::new_id()
            ))))
        }
        fn seed_index(&self, bytes: &[u8]) {
            self.0.prepare_asset_indexes().unwrap();
            fs::write(self.0.asset_index(INDEX_ID).unwrap(), bytes).unwrap();
        }
        fn seed_object(&self, bytes: &[u8]) {
            fs::write(self.0.prepare_asset_object(HASH).unwrap(), bytes).unwrap();
        }
        fn assert_no_partial(&self) {
            fn visit(path: &Path) {
                if !path.is_dir() {
                    return;
                }
                for entry in fs::read_dir(path).unwrap() {
                    let path = entry.unwrap().path();
                    assert!(
                        !path
                            .file_name()
                            .unwrap()
                            .to_string_lossy()
                            .ends_with(".part")
                    );
                    if path.is_dir() {
                        visit(&path);
                    }
                }
            }
            visit(self.0.application_data());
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
                        .starts_with("chunk-assets-test-")
                );
                fs::remove_dir_all(root).unwrap();
            }
        }
    }
    fn index_bytes(virtual_assets: bool, map_to_resources: bool) -> Vec<u8> {
        serde_json::to_vec(&json!({"objects": {
            "sounds/original name.ogg": {"hash": HASH, "size": 3},
            "texts/another-name.txt": {"hash": HASH, "size": 3}
        }, "virtual":virtual_assets, "map_to_resources":map_to_resources}))
        .unwrap()
    }
    fn metadata(index: &[u8]) -> MinecraftVersionMetadata {
        let mut metadata = super::super::version_metadata::parse_metadata(
            include_bytes!("fixtures/version_metadata_modern.json"),
            "1.21.8",
        )
        .unwrap();
        let descriptor = metadata.asset_index.as_mut().unwrap();
        descriptor.id = INDEX_ID.into();
        let digest = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, index);
        descriptor.download.sha1 =
            Some(digest.as_ref().iter().map(|b| format!("{b:02x}")).collect());
        descriptor.download.size = Some(index.len() as u64);
        metadata
    }
    fn response(bytes: &[u8]) -> DownloadResponse {
        DownloadResponse {
            reader: Box::new(Cursor::new(bytes.to_vec())),
            content_length: Some(bytes.len() as u64),
        }
    }
    fn start(
        paths: &TestPaths,
        index: Vec<u8>,
        options: AssetOptions,
        download: impl FnMut(&str) -> Result<DownloadResponse, String> + Send + 'static,
    ) -> AssetsTask {
        let metadata = metadata(&index);
        let expected_url = metadata.asset_index.as_ref().unwrap().download.url.clone();
        start_with(
            paths.0.clone(),
            metadata,
            options,
            move |url| {
                assert_eq!(url, expected_url);
                Ok(response(&index))
            },
            download,
        )
        .unwrap()
    }
    fn finish(mut task: AssetsTask) -> (Result<AssetsResult, String>, AssetsProgress) {
        let result = task
            .completed
            .take()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        (result, task.progress())
    }

    #[test]
    fn parses_index_flags_names_hashes_and_optional_sizes() {
        let bytes = index_bytes(true, false);
        let index = parse_index(&bytes).unwrap();
        assert!(index.virtual_assets);
        assert!(!index.map_to_resources);
        assert_eq!(index.objects.len(), 2);
        assert_eq!(index.objects["sounds/original name.ogg"].size, Some(3));
        let no_size = format!(r#"{{"objects":{{"asset":{{"hash":"{HASH}"}}}}}}"#);
        assert!(
            parse_index(no_size.as_bytes()).unwrap().objects["asset"]
                .size
                .is_none()
        );
        assert!(parse_index(br#"{"objects":{}}"#).is_ok());
    }

    #[test]
    fn rejects_invalid_indexes_hashes_and_unsafe_legacy_names() {
        for invalid in [b"not JSON".as_slice(), br#"{}"#, br#"{"objects":{"asset":{"hash":"invalid","size":3}}}"#, br#"{"objects":{"asset":{"hash":"a9993e364706816aba3e25717850c26c9cd0d89d","size":-1}}}"#] {
            assert!(parse_index(invalid).is_err());
        }
        for name in [
            "../outside",
            "/outside",
            "a\\b",
            "a/../outside",
            "C:/outside",
            "a//b",
            "CON/file",
            "trailing./file",
        ] {
            let bytes = serde_json::to_vec(
                &json!({"objects":{name:{"hash":HASH,"size":3}},"virtual":true}),
            )
            .unwrap();
            assert!(parse_index(&bytes).is_err(), "accepted {name}");
        }
        let conflicting = serde_json::to_vec(
            &json!({"objects":{"one":{"hash":HASH,"size":3},"two":{"hash":HASH,"size":4}}}),
        )
        .unwrap();
        assert!(
            parse_index(&conflicting)
                .unwrap_err()
                .contains("Conflicting sizes")
        );
        let names = serde_json::to_vec(
            &json!({"objects":{"a":{"hash":HASH},"a/b":{"hash":HASH}},"virtual":true}),
        )
        .unwrap();
        assert!(parse_index(&names).unwrap_err().contains("conflict"));
    }

    #[test]
    fn object_url_and_storage_paths_are_derived_only_from_valid_hashes() {
        let paths = TestPaths::new();
        assert_eq!(
            object_url(HASH).unwrap(),
            format!("https://resources.download.minecraft.net/a9/{HASH}")
        );
        assert_eq!(
            object_url(&HASH.to_uppercase()).unwrap(),
            object_url(HASH).unwrap()
        );
        assert_eq!(
            paths.0.asset_object(HASH).unwrap(),
            paths.0.assets().join("objects/a9").join(HASH)
        );
        assert_eq!(
            paths.0.asset_index(INDEX_ID).unwrap(),
            paths.0.assets().join("indexes/fixture-index.json")
        );
        for hash in [
            "",
            "../outside",
            "a999",
            "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz",
        ] {
            assert!(object_url(hash).is_err());
            assert!(paths.0.asset_object(hash).is_err());
        }
        assert!(paths.0.asset_index("../outside").is_err());
        assert!(!paths.0.application_data().exists());
    }

    #[test]
    fn downloads_index_and_unique_objects_with_overall_progress() {
        let paths = TestPaths::new();
        let index = index_bytes(false, false);
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let (result, progress) = finish(start(
            &paths,
            index.clone(),
            AssetOptions::default(),
            move |url| {
                assert_eq!(url, object_url(HASH).unwrap());
                counter.fetch_add(1, Ordering::Relaxed);
                Ok(response(b"abc"))
            },
        ));
        let result = result.unwrap();
        assert_eq!(result.index_source, ManifestSource::Network);
        assert_eq!(result.objects_downloaded, 1);
        assert_eq!(result.objects_reused, 0);
        assert_eq!(result.downloaded_bytes, 3);
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(progress.phase, AssetPhase::Complete);
        assert_eq!(progress.objects_total, 1);
        assert_eq!(progress.objects_complete, 1);
        assert_eq!(progress.total_bytes, Some(3));
        assert_eq!(
            fs::read(paths.0.asset_index(INDEX_ID).unwrap()).unwrap(),
            index
        );
        assert_eq!(
            fs::read(paths.0.asset_object(HASH).unwrap()).unwrap(),
            b"abc"
        );
        assert!(result.virtual_directory.is_none());
        assert!(!paths.0.instances().exists());
        assert!(!paths.0.libraries().exists());
        paths.assert_no_partial();
    }

    #[test]
    fn incorrect_hashes_and_network_errors_never_publish_objects() {
        let paths = TestPaths::new();
        let index = index_bytes(false, false);
        let result = finish(start(
            &paths,
            index.clone(),
            AssetOptions::default(),
            |_| Ok(response(b"bad")),
        ))
        .0;
        assert!(result.unwrap_err().contains("SHA-1 verification failed"));
        assert!(!paths.0.asset_object(HASH).unwrap().exists());
        paths.assert_no_partial();
        let result = finish(start(&paths, index, AssetOptions::default(), |_| {
            Err("mock network failure".into())
        }))
        .0;
        assert!(result.unwrap_err().contains("mock network failure"));
        assert!(!paths.0.asset_object(HASH).unwrap().exists());
        paths.assert_no_partial();
    }

    #[test]
    fn valid_cached_index_and_objects_work_offline_without_network() {
        let paths = TestPaths::new();
        let bytes = index_bytes(false, false);
        let metadata = metadata(&bytes);
        paths.seed_index(&bytes);
        paths.seed_object(b"abc");
        let modified = fs::metadata(paths.0.asset_object(HASH).unwrap())
            .unwrap()
            .modified()
            .unwrap();
        let task = start_with(
            paths.0.clone(),
            metadata.clone(),
            AssetOptions::default(),
            |_| panic!("cached index must not fetch"),
            |_| panic!("verified object must not fetch"),
        )
        .unwrap();
        let result = finish(task).0.unwrap();
        assert_eq!(result.index_source, ManifestSource::Cache);
        assert_eq!(result.objects_reused, 1);
        assert_eq!(result.downloaded_bytes, 0);
        assert_eq!(
            load_cached_index(&paths.0, metadata.asset_index.as_ref().unwrap()).unwrap(),
            result.index
        );
        assert_eq!(
            fs::metadata(paths.0.asset_object(HASH).unwrap())
                .unwrap()
                .modified()
                .unwrap(),
            modified
        );
    }

    #[test]
    fn failed_index_refresh_preserves_valid_cache_and_falls_back_offline() {
        let paths = TestPaths::new();
        let bytes = index_bytes(false, false);
        paths.seed_index(&bytes);
        paths.seed_object(b"abc");
        let original_modified = fs::metadata(paths.0.asset_index(INDEX_ID).unwrap())
            .unwrap()
            .modified()
            .unwrap();
        for invalid in [None, Some(b"bad".to_vec())] {
            let task = start_with(
                paths.0.clone(),
                metadata(&bytes),
                AssetOptions {
                    refresh_index: true,
                    ..Default::default()
                },
                move |_| match invalid {
                    None => Err("offline".into()),
                    Some(bytes) => Ok(response(&bytes)),
                },
                |_| panic!("must reuse object"),
            )
            .unwrap();
            let result = finish(task).0.unwrap();
            assert_eq!(result.index_source, ManifestSource::Cache);
            assert!(result.warning.is_some());
            assert_eq!(
                fs::read(paths.0.asset_index(INDEX_ID).unwrap()).unwrap(),
                bytes
            );
            assert_eq!(
                fs::metadata(paths.0.asset_index(INDEX_ID).unwrap())
                    .unwrap()
                    .modified()
                    .unwrap(),
                original_modified
            );
            paths.assert_no_partial();
        }
    }

    #[test]
    fn valid_hash_but_invalid_json_never_overwrites_previous_index() {
        let paths = TestPaths::new();
        let previous = index_bytes(false, false);
        paths.seed_index(&previous);
        let malformed = b"not valid JSON".to_vec();
        let changed = metadata(&malformed);
        let task = start_with(
            paths.0.clone(),
            changed,
            AssetOptions {
                refresh_index: true,
                ..Default::default()
            },
            move |_| Ok(response(&malformed)),
            |_| panic!("invalid index must stop objects"),
        )
        .unwrap();
        assert!(
            finish(task)
                .0
                .unwrap_err()
                .contains("Invalid asset index JSON")
        );
        assert_eq!(
            fs::read(paths.0.asset_index(INDEX_ID).unwrap()).unwrap(),
            previous
        );
        paths.assert_no_partial();
    }

    #[test]
    fn missing_invalid_cache_and_missing_metadata_return_useful_errors() {
        let paths = TestPaths::new();
        let bytes = index_bytes(false, false);
        let mut version = metadata(&bytes);
        assert!(load_cached_index(&paths.0, version.asset_index.as_ref().unwrap()).is_err());
        let task = start_with(
            paths.0.clone(),
            version.clone(),
            AssetOptions::default(),
            |_| Err("mock DNS failure".into()),
            |_| panic!("must not fetch objects"),
        )
        .unwrap();
        let error = finish(task).0.unwrap_err();
        assert!(error.contains("mock DNS failure"));
        assert!(error.contains("Cache fallback also failed"));
        paths.seed_index(b"invalid cache");
        assert!(load_cached_index(&paths.0, version.asset_index.as_ref().unwrap()).is_err());
        assert!(
            finish(start(&paths, bytes, AssetOptions::default(), |_| Ok(
                response(b"abc")
            )))
            .0
            .is_ok()
        );
        version.asset_index = None;
        assert!(
            request_assets(paths.0.clone(), version, AssetOptions::default())
                .err()
                .unwrap()
                .contains("no asset index")
        );
    }

    #[test]
    fn legacy_virtual_names_are_preserved_without_duplicate_object_downloads() {
        let paths = TestPaths::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let result = finish(start(
            &paths,
            index_bytes(true, false),
            AssetOptions::default(),
            move |_| {
                counter.fetch_add(1, Ordering::Relaxed);
                Ok(response(b"abc"))
            },
        ))
        .0
        .unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        let root = result.virtual_directory.unwrap();
        assert_eq!(root, paths.0.assets().join("virtual/fixture-index"));
        assert_eq!(
            fs::read(root.join("sounds/original name.ogg")).unwrap(),
            b"abc"
        );
        assert_eq!(
            fs::read(root.join("texts/another-name.txt")).unwrap(),
            b"abc"
        );
        fs::write(root.join("sounds/original name.ogg"), b"edited layout").unwrap();
        assert_eq!(
            fs::read(paths.0.asset_object(HASH).unwrap()).unwrap(),
            b"abc"
        );
        assert_eq!(
            fs::read(root.join("texts/another-name.txt")).unwrap(),
            b"abc"
        );
        let task = start_with(
            paths.0.clone(),
            metadata(&index_bytes(true, false)),
            AssetOptions::default(),
            |_| panic!("index is cached"),
            |_| panic!("object is verified"),
        )
        .unwrap();
        let result = finish(task).0.unwrap();
        assert_eq!(result.objects_reused, 1);
        assert_eq!(
            fs::read(root.join("sounds/original name.ogg")).unwrap(),
            b"abc"
        );
        paths.assert_no_partial();
    }

    #[test]
    fn map_to_resources_uses_stable_instance_id_and_preserves_metadata() {
        let paths = TestPaths::new();
        let instance = paths.0.instance("stable-instance").unwrap();
        fs::create_dir_all(&instance.root).unwrap();
        fs::write(&instance.metadata, b"original metadata").unwrap();
        let options = AssetOptions {
            instance_id: Some("stable-instance".into()),
            ..Default::default()
        };
        let result = finish(start(&paths, index_bytes(false, true), options, |_| {
            Ok(response(b"abc"))
        }))
        .0
        .unwrap();
        assert!(result.index.map_to_resources);
        assert_eq!(
            result.resources_directory.unwrap(),
            instance.minecraft.join("resources")
        );
        assert_eq!(
            fs::read(
                instance
                    .minecraft
                    .join("resources/sounds/original name.ogg")
            )
            .unwrap(),
            b"abc"
        );
        assert_eq!(fs::read(instance.metadata).unwrap(), b"original metadata");
        assert!(
            result
                .virtual_directory
                .unwrap()
                .join("texts/another-name.txt")
                .is_file()
        );
    }

    #[test]
    fn empty_legacy_index_creates_layout_roots_without_object_downloads() {
        let paths = TestPaths::new();
        let instance = paths.0.instance("stable-instance").unwrap();
        fs::create_dir_all(&instance.root).unwrap();
        let bytes = br#"{"objects":{},"map_to_resources":true}"#.to_vec();
        let options = AssetOptions {
            instance_id: Some("stable-instance".into()),
            ..Default::default()
        };
        let result = finish(start(&paths, bytes, options, |_| {
            panic!("empty index has no downloads")
        }))
        .0
        .unwrap();
        assert!(result.virtual_directory.unwrap().is_dir());
        let resources = result.resources_directory.unwrap();
        assert!(resources.is_dir());
        assert_eq!(fs::read_dir(resources).unwrap().count(), 0);
        assert_eq!(result.objects_downloaded, 0);
    }

    #[test]
    fn object_size_is_checked_even_when_existing_sha1_matches() {
        let paths = TestPaths::new();
        paths.seed_object(b"abc");
        let bytes =
            serde_json::to_vec(&json!({"objects":{"asset":{"hash":HASH,"size":4}}})).unwrap();
        let result = finish(start(&paths, bytes, AssetOptions::default(), |_| {
            Ok(response(b"abc"))
        }))
        .0;
        assert!(result.unwrap_err().contains("Content-Length"));
        assert_eq!(
            fs::read(paths.0.asset_object(HASH).unwrap()).unwrap(),
            b"abc"
        );
        paths.assert_no_partial();
    }

    struct InterruptedReader;
    impl Read for InterruptedReader {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "mock interrupted asset stream",
            ))
        }
    }
    #[test]
    fn interrupted_object_and_failed_refresh_preserve_valid_objects() {
        let paths = TestPaths::new();
        let bytes = index_bytes(false, false);
        let result = finish(start(
            &paths,
            bytes.clone(),
            AssetOptions::default(),
            |_| {
                Ok(DownloadResponse {
                    reader: Box::new(InterruptedReader),
                    content_length: Some(3),
                })
            },
        ))
        .0;
        assert!(result.unwrap_err().contains("interrupted"));
        paths.assert_no_partial();
        paths.seed_object(b"abc");
        let modified = fs::metadata(paths.0.asset_object(HASH).unwrap())
            .unwrap()
            .modified()
            .unwrap();
        let task = start_with(
            paths.0.clone(),
            metadata(&bytes),
            AssetOptions {
                refresh_index: true,
                ..Default::default()
            },
            |_| Err("offline refresh".into()),
            |_| panic!("existing verified object must remain in use"),
        )
        .unwrap();
        assert_eq!(finish(task).0.unwrap().objects_reused, 1);
        assert_eq!(
            fs::read(paths.0.asset_object(HASH).unwrap()).unwrap(),
            b"abc"
        );
        assert_eq!(
            fs::metadata(paths.0.asset_object(HASH).unwrap())
                .unwrap()
                .modified()
                .unwrap(),
            modified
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
    fn progress_and_duplicate_prevention_apply_to_shared_objects_across_indexes() {
        let paths = TestPaths::new();
        let bytes = index_bytes(false, false);
        let (entered, entry) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let mut wait = Some(wait);
        let mut task = start(&paths, bytes.clone(), AssetOptions::default(), move |_| {
            Ok(DownloadResponse {
                reader: Box::new(GatedReader {
                    stage: 0,
                    entered: entered.clone(),
                    release: wait.take().unwrap(),
                }),
                content_length: Some(3),
            })
        });
        entry.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(task.try_complete().is_none());
        let progress = task.progress();
        assert_eq!(progress.phase, AssetPhase::DownloadingObjects);
        assert_eq!(progress.objects_total, 1);
        assert_eq!(progress.objects_complete, 0);
        assert_eq!(progress.current_file.downloaded_bytes, 1);
        let mut other_metadata = metadata(&bytes);
        other_metadata.asset_index.as_mut().unwrap().id = "other-index".into();
        let other = start_with(
            paths.0.clone(),
            other_metadata,
            AssetOptions::default(),
            move |_| Ok(response(&bytes)),
            |_| panic!("duplicate object must not start HTTP"),
        )
        .unwrap();
        assert!(finish(other).0.unwrap_err().contains("already in progress"));
        release.send(()).unwrap();
        assert_eq!(finish(task).0.unwrap().objects_downloaded, 1);
    }

    #[test]
    fn cancellation_cleans_temporary_objects_and_releases_locks() {
        let paths = TestPaths::new();
        let bytes = index_bytes(false, false);
        let (entered, entry) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let mut wait = Some(wait);
        let task = start(&paths, bytes.clone(), AssetOptions::default(), move |_| {
            Ok(DownloadResponse {
                reader: Box::new(GatedReader {
                    stage: 0,
                    entered: entered.clone(),
                    release: wait.take().unwrap(),
                }),
                content_length: Some(3),
            })
        });
        entry.recv_timeout(Duration::from_secs(5)).unwrap();
        task.cancel();
        release.send(()).unwrap();
        let (result, progress) = finish(task);
        assert!(result.unwrap_err().contains("cancelled"));
        assert_eq!(progress.phase, AssetPhase::Cancelled);
        assert!(!paths.0.asset_object(HASH).unwrap().exists());
        paths.assert_no_partial();
        assert!(
            finish(start(&paths, bytes, AssetOptions::default(), |_| Ok(
                response(b"abc")
            )))
            .0
            .is_ok()
        );
    }
}
