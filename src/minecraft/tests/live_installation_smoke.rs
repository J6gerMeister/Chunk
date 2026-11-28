//! Opt-in integration coverage through the real coordinator and official services.
//! Run: cargo test live_vanilla_installation -- --ignored --nocapture --test-threads=1
use super::{
    assets,
    installer::{
        self, InstallationProgress, InstallationResult, InstallationState, InstallationTask,
    },
    libraries::Platform,
    version_manifest::{self, ManifestSource, VersionType},
    version_metadata,
};
use crate::{
    instances::{Instance, InstanceIcon},
    storage::paths::LauncherPaths,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant, SystemTime},
};

const INSTANCE_ID: &str = "live-vanilla-smoke";
const DEFAULT_VERSION: &str = "1.21.8";
const TEMP_PREFIX: &str = "chunk-live-installation-smoke-";
const INSTALL_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Own the worker as well as its storage. Cancellation alone is insufficient:
/// drain the coordinator (and thus its children) before deleting an active tree.
struct SmokeStorage {
    paths: LauncherPaths,
    task: Option<InstallationTask>,
    cleaned: bool,
}

impl SmokeStorage {
    fn new() -> Self {
        let root =
            std::env::temp_dir().join(format!("{TEMP_PREFIX}{}", crate::instances::new_id()));
        fs::create_dir(&root).expect("create exclusive smoke-test directory");
        Self {
            paths: LauncherPaths::at(root),
            task: None,
            cleaned: false,
        }
    }

    fn create_instance(&self, version: &str) {
        let errors = self.paths.initialize();
        assert!(
            errors.is_empty(),
            "initialize temporary storage: {errors:?}"
        );
        let location = self.paths.instance(INSTANCE_ID).unwrap();
        fs::create_dir(&location.root).unwrap();
        fs::create_dir(&location.minecraft).unwrap();
        let instance = Instance {
            id: INSTANCE_ID.into(),
            name: "Live Vanilla Smoke Test".into(),
            icon: InstanceIcon::Grass,
            minecraft: version.to_owned().into(),
            loader: "Vanilla".into(),
            loader_version: None,
            java_settings: Default::default(),
            game_directory: location.minecraft.to_string_lossy().into_owned().into(),
            playtime: "0h 0m".into(),
            last_played: "Never".into(),
            java_runtime: "Default".into(),
            memory: "4096 MB".into(),
            jvm_arguments: "".into(),
        };
        fs::write(
            location.metadata,
            serde_json::to_vec_pretty(&instance).unwrap(),
        )
        .unwrap();
    }

    fn install(&mut self, pass: usize) -> InstallationResult {
        assert!(self.task.is_none());
        self.task =
            Some(installer::request_installation(self.paths.clone(), INSTANCE_ID.into()).unwrap());
        let started = Instant::now();
        let mut last_print = Instant::now();
        let mut reported_stages = 0;
        loop {
            let task = self.task.as_mut().unwrap();
            let progress = task.progress();
            let stage_changed = reported_stages != progress.stages.len();
            for stage in &progress.stages[reported_stages..] {
                println!("[pass {pass}] stage: {stage:?}");
            }
            reported_stages = progress.stages.len();
            if stage_changed || last_print.elapsed() >= Duration::from_secs(2) {
                print_progress(pass, &progress);
                last_print = Instant::now();
            }
            if let Some(result) = task.try_complete() {
                // A consumed result must not remain in the cleanup drain loop.
                let finished = self.task.take().unwrap();
                let progress = finished.progress();
                for stage in &progress.stages[reported_stages..] {
                    println!("[pass {pass}] stage: {stage:?}");
                }
                print_progress(pass, &progress);
                for warning in &progress.warnings {
                    println!("[pass {pass}] warning: {warning}");
                }
                let result = result.unwrap_or_else(|error| panic!("[pass {pass}] {error}"));
                assert_eq!(progress.state, InstallationState::Completed);
                assert!(progress.error.is_none());
                assert_stage_order(&progress.stages);
                println!(
                    "[pass {pass}] completed in {:.1}s",
                    started.elapsed().as_secs_f64()
                );
                return result;
            }
            assert!(
                started.elapsed() < INSTALL_TIMEOUT,
                "[pass {pass}] installation exceeded 30 minutes"
            );
            thread::sleep(Duration::from_millis(100));
        }
    }

    fn cleanup(&mut self) -> Result<(), String> {
        if self.cleaned {
            return Ok(());
        }
        if let Some(mut task) = self.task.take() {
            task.cancel();
            eprintln!(
                "Cancelling and draining live installation before temporary storage cleanup..."
            );
            while task.try_complete().is_none() {
                thread::sleep(Duration::from_millis(100));
            }
        }
        // Verify the absolute recursive-deletion target immediately before removal.
        let root = self.paths.application_data();
        let metadata = fs::symlink_metadata(root).map_err(|e| e.to_string())?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err("Refusing to clean an unexpected smoke-test root".into());
        }
        let resolved = fs::canonicalize(root).map_err(|e| e.to_string())?;
        let temporary = fs::canonicalize(std::env::temp_dir()).map_err(|e| e.to_string())?;
        if resolved.parent() != Some(temporary.as_path())
            || !resolved
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with(TEMP_PREFIX))
        {
            return Err(format!(
                "Refusing to clean unexpected directory {}",
                resolved.display()
            ));
        }
        fs::remove_dir_all(&resolved)
            .map_err(|e| format!("Could not clean {}: {e}", resolved.display()))?;
        self.cleaned = true;
        Ok(())
    }
}

impl Drop for SmokeStorage {
    fn drop(&mut self) {
        if let Err(error) = self.cleanup() {
            if thread::panicking() {
                eprintln!("Smoke-test cleanup failed: {error}");
            } else {
                panic!("Smoke-test cleanup failed: {error}");
            }
        }
    }
}

fn print_progress(pass: usize, p: &InstallationProgress) {
    println!(
        "[pass {pass}] {:?}: files {}/{}, network bytes {}/{}, item {:?}, stream {:?}",
        p.state,
        p.files_complete,
        p.files_total.map_or_else(|| "?".into(), |n| n.to_string()),
        p.downloaded_bytes,
        p.total_bytes.map_or_else(|| "?".into(), |n| n.to_string()),
        p.current_item,
        p.current_download
    );
}

fn assert_stage_order(stages: &[InstallationState]) {
    use InstallationState::*;
    assert_eq!(
        stages,
        &[
            NotInstalled,
            Preparing,
            DownloadingClient,
            DownloadingLibraries,
            DownloadingNatives,
            ExtractingNatives,
            DownloadingAssets,
            Verifying,
            Completed
        ]
    );
}

/// Only an explicitly supplied override needs preflight: confirm it is an
/// official release using the existing manifest parser, HTTP client and cache.
fn selected_version(paths: &LauncherPaths) -> String {
    let version = match std::env::var("CHUNK_SMOKE_VERSION") {
        Err(std::env::VarError::NotPresent) => return DEFAULT_VERSION.into(),
        other => other.expect("CHUNK_SMOKE_VERSION must be valid Unicode"),
    };
    paths.client_jar(INSTANCE_ID, &version).unwrap();
    let mut task = version_manifest::fetch_manifest(paths.clone()).unwrap();
    // This service has its own network timeout. Drain it before any assertion or
    // failure so the storage guard never races a manifest cache write.
    let result = loop {
        if let Some(result) = task.try_complete() {
            break result;
        }
        thread::sleep(Duration::from_millis(100));
    };
    let manifest = result
        .expect("retrieve official manifest for smoke version override")
        .manifest;
    let entry = manifest
        .version(&version)
        .expect("CHUNK_SMOKE_VERSION must exist in the official manifest");
    assert_eq!(
        entry.version_type,
        VersionType::Release,
        "smoke version must be a release"
    );
    version
}

#[derive(Debug, PartialEq, Eq)]
struct FileStamp {
    size: u64,
    modified: SystemTime,
}
type Resources = BTreeMap<PathBuf, FileStamp>;

fn record_file(files: &mut Resources, path: &Path, size: Option<u64>) {
    let metadata =
        fs::symlink_metadata(path).unwrap_or_else(|e| panic!("missing {}: {e}", path.display()));
    assert!(
        metadata.is_file() && !metadata.file_type().is_symlink(),
        "expected regular file {}",
        path.display()
    );
    if let Some(expected) = size {
        assert_eq!(metadata.len(), expected, "size of {}", path.display());
    }
    files.insert(
        path.to_path_buf(),
        FileStamp {
            size: metadata.len(),
            modified: metadata.modified().unwrap(),
        },
    );
}

fn extracted_files(root: &Path, files: &mut Resources) -> usize {
    let metadata = fs::symlink_metadata(root).unwrap();
    assert!(metadata.is_dir() && !metadata.file_type().is_symlink());
    let mut count = 0;
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        let metadata = fs::symlink_metadata(&path).unwrap();
        assert!(!metadata.file_type().is_symlink());
        if metadata.is_dir() {
            count += extracted_files(&path, files);
        } else {
            record_file(files, &path, None);
            if path.file_name().unwrap() != ".chunk-natives.json" {
                count += 1;
            }
        }
    }
    count
}

fn verify_installation(
    paths: &LauncherPaths,
    version: &str,
    result: &InstallationResult,
) -> Resources {
    assert_eq!(result.instance_id, INSTANCE_ID);
    assert_eq!(result.version_id, version);
    let metadata = version_metadata::load_cached_metadata(paths, version).unwrap();
    assert_eq!(metadata.version_type, VersionType::Release);
    let platform = Platform::host().unwrap();
    let mut files = BTreeMap::new();
    assert_eq!(
        result.client.path,
        paths.client_jar(INSTANCE_ID, version).unwrap().jar
    );
    record_file(
        &mut files,
        &result.client.path,
        metadata
            .downloads
            .as_ref()
            .unwrap()
            .client
            .as_ref()
            .unwrap()
            .size,
    );
    assert!(result.client.bytes > 0);

    let required = super::libraries::required_artifacts(paths, &metadata, &platform).unwrap();
    assert!(!required.is_empty());
    assert_eq!(result.libraries.files.len(), required.len());
    for (file, required) in result.libraries.files.iter().zip(&required) {
        assert_eq!(&file.library, required);
        assert_eq!(
            file.file.path,
            paths.library_file(&required.relative_path).unwrap()
        );
        record_file(&mut files, &file.file.path, required.download.size);
    }
    let natives = super::natives::required_natives(paths, &metadata, &platform).unwrap();
    assert!(
        !natives.is_empty(),
        "selected release should exercise platform native archives"
    );
    assert_eq!(result.natives.archives.len(), natives.len());
    for (file, required) in result.natives.archives.iter().zip(&natives) {
        assert_eq!(file.library, required.library);
        assert_eq!(
            file.file.path,
            paths.library_file(&required.library.relative_path).unwrap()
        );
        record_file(&mut files, &file.file.path, required.library.download.size);
    }
    assert!(result.natives.files > 0, "no native files were extracted");
    let native_root = paths
        .native_directory(
            INSTANCE_ID,
            version,
            &format!(
                "{}-{}",
                platform.os,
                super::libraries::normalize_arch(&platform.arch)
            ),
        )
        .unwrap();
    assert_eq!(
        result.natives.directory.parent(),
        Some(native_root.as_path())
    );
    assert_eq!(
        extracted_files(&result.natives.directory, &mut files),
        result.natives.files
    );

    let descriptor = metadata.asset_index.as_ref().unwrap();
    assert_eq!(
        result.assets.index_path,
        paths.asset_index(&descriptor.id).unwrap()
    );
    record_file(
        &mut files,
        &result.assets.index_path,
        descriptor.download.size,
    );
    let index = assets::load_cached_index(paths, descriptor).unwrap();
    assert_eq!(result.assets.index, index);
    assert!(!index.objects.is_empty());
    let mut hashes = BTreeSet::new();
    for object in index.objects.values() {
        record_file(
            &mut files,
            &paths.asset_object(&object.hash).unwrap(),
            object.size,
        );
        hashes.insert(&object.hash);
    }
    assert_eq!(
        result.assets.objects_downloaded + result.assets.objects_reused,
        hashes.len()
    );
    let record = installer::load_installation_record(paths, INSTANCE_ID, version)
        .unwrap()
        .unwrap();
    assert_eq!(record.state, InstallationState::Completed);
    assert!(record.error.is_none());
    assert_eq!(
        record.native_directory.as_ref(),
        Some(&result.natives.directory)
    );
    assert!(result.status_file.is_file());
    println!(
        "Verified client, {} libraries, {} native archives / {} extracted files, index and {} unique asset objects",
        required.len(),
        natives.len(),
        result.natives.files,
        hashes.len()
    );
    files
}

#[test]
#[ignore = "live official Minecraft downloads; opt in explicitly (see README.md)"]
fn live_vanilla_installation() {
    let mut storage = SmokeStorage::new();
    println!(
        "Temporary smoke storage: {}",
        storage.paths.application_data().display()
    );
    let version = selected_version(&storage.paths);
    storage.create_instance(&version);
    println!(
        "Installing official Minecraft Java release {version} for stable test ID {INSTANCE_ID}"
    );
    let metadata_path = storage.paths.instance(INSTANCE_ID).unwrap().metadata;
    let original_instance = fs::read(&metadata_path).unwrap();
    let first = storage.install(1);
    let first_files = verify_installation(&storage.paths, &version, &first);
    let second = storage.install(2);
    let second_files = verify_installation(&storage.paths, &version, &second);
    assert!(second.client.reused);
    assert!(second.libraries.files.iter().all(|file| file.file.reused));
    assert!(second.natives.archives.iter().all(|file| file.file.reused));
    assert!(second.natives.extraction_reused);
    assert_eq!(second.natives.directory, first.natives.directory);
    assert_eq!(second.assets.index_source, ManifestSource::Cache);
    assert_eq!(second.assets.objects_downloaded, 0);
    assert_eq!(second.assets.downloaded_bytes, 0);
    assert_eq!(
        first_files, second_files,
        "verified resources must retain paths, sizes and modification times on reuse"
    );
    assert_eq!(fs::read(metadata_path).unwrap(), original_instance);
    let root = storage.paths.application_data().to_path_buf();
    storage.cleanup().unwrap();
    assert!(!root.exists());
    println!(
        "Both installations completed; verified resource reuse and removed temporary storage."
    );
}

#[test]
fn smoke_storage_cleans_up_on_failure_without_network() {
    let storage = SmokeStorage::new();
    let root = storage.paths.application_data().to_path_buf();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let storage = storage;
        storage.create_instance(DEFAULT_VERSION);
        panic!("simulated smoke-test failure after creating temporary instance");
    }));
    assert!(result.is_err());
    assert!(!root.exists(), "panic cleanup left temporary data behind");
}
