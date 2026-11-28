use super::paths::{
    InstancePaths, LauncherPaths, ensure_directory, require_directory, validate_id,
};
use crate::instances::Instance;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, TryRecvError},
};

type StorageResult<T> = Result<T, Box<dyn std::error::Error>>;

/// The legacy JSON envelope, also used to return the loaded collection to the app.
#[derive(Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedInstances {
    pub instances: Vec<Instance>,
    pub selected_instance_id: Option<String>,
}

/// App-level preferences only. Instance metadata lives exclusively in instance.json.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct StorageState {
    selected_instance_id: Option<String>,
    instance_order: Vec<String>,
    #[serde(default)]
    legacy_migrated: bool,
}

pub struct InstanceStorage {
    paths: LauncherPaths,
    startup_warnings: Vec<String>,
    persisted: HashMap<String, Instance>,
    state: StorageState,
    warnings: Vec<String>,
}

/// A single background copy. No incomplete instance is returned to the application.
pub struct DuplicateTask {
    completed: Option<Receiver<Result<Instance, String>>>,
}

impl InstanceStorage {
    #[cfg(test)]
    pub(crate) fn at(root: PathBuf) -> Self {
        Self {
            paths: LauncherPaths::at(root),
            startup_warnings: Vec::new(),
            persisted: HashMap::new(),
            state: Default::default(),
            warnings: Vec::new(),
        }
    }

    pub fn discover() -> Result<Self, String> {
        let paths = LauncherPaths::discover()?;
        Ok(Self::from_paths(paths))
    }

    fn from_paths(paths: LauncherPaths) -> Self {
        let startup_warnings = paths.initialize();
        for warning in &startup_warnings {
            eprintln!("{warning}");
        }
        Self {
            paths,
            startup_warnings,
            persisted: HashMap::new(),
            state: Default::default(),
            warnings: Vec::new(),
        }
    }

    pub fn paths(&self) -> &LauncherPaths {
        &self.paths
    }

    fn instances_directory(&self) -> PathBuf {
        self.paths.instances()
    }

    fn instance_directory(&self, id: &str) -> StorageResult<PathBuf> {
        Ok(self.paths.instance(id)?.root)
    }

    /// Resolve paths in application state, before serialization; names never form paths.
    pub fn set_game_directory(&self, instance: &mut Instance) {
        if let Ok(paths) = self.paths().instance(&instance.id) {
            instance.game_directory = paths.minecraft.to_string_lossy().into_owned().into();
        }
    }

    pub fn warning(&self) -> Option<String> {
        let warnings: Vec<_> = self
            .startup_warnings
            .iter()
            .chain(&self.warnings)
            .cloned()
            .collect();
        if warnings.is_empty() {
            None
        } else {
            Some(warnings.join("\n"))
        }
    }

    fn ensure_directories(&self) -> StorageResult<()> {
        ensure_directory(self.paths.application_data())?;
        ensure_directory(&self.paths.instances())?;
        Ok(())
    }

    pub fn load(&mut self) -> Result<SavedInstances, String> {
        self.load_inner().map_err(|e| format!(
            "Could not load instances from {}: {e}. Saving is disabled to protect existing data; fix the problem and restart Chunk.", self.paths.application_data().display()))
    }

    fn load_inner(&mut self) -> StorageResult<SavedInstances> {
        self.ensure_directories()?;
        self.state = read_optional_json(&self.paths.state())?.unwrap_or_default();
        self.migrate_legacy()?;
        let mut instances = Vec::new();
        self.warnings.clear();
        for entry in fs::read_dir(self.instances_directory())? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(id) = name.to_str() else {
                continue;
            };
            // Unrelated files, staging directories and links are never instance roots.
            if validate_id(id).is_err() || !entry.file_type()?.is_dir() {
                continue;
            }
            let metadata_path = self.paths.instance(id)?.metadata;
            match fs::symlink_metadata(&metadata_path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => {
                    self.warnings.push(format!(
                        "Could not load {}: {e}. Left untouched.",
                        metadata_path.display()
                    ));
                    continue;
                }
                Ok(_) => {}
            }
            match self.read_instance(id).and_then(|instance| {
                ensure_directory(&self.paths.instance(id)?.minecraft)?;
                Ok(instance)
            }) {
                Ok(instance) => instances.push(instance),
                Err(e) => self.warnings.push(format!(
                    "Could not load {}: {e}. Left untouched.",
                    metadata_path.display()
                )),
            }
        }
        let order: HashMap<_, _> = self
            .state
            .instance_order
            .iter()
            .enumerate()
            .map(|(n, id)| (id.as_str(), n))
            .collect();
        instances.sort_by(|a, b| {
            order
                .get(a.id.as_str())
                .unwrap_or(&usize::MAX)
                .cmp(order.get(b.id.as_str()).unwrap_or(&usize::MAX))
                .then_with(|| a.id.cmp(&b.id))
        });
        self.persisted = instances
            .iter()
            .map(|i| (i.id.clone(), i.clone()))
            .collect();
        for warning in &self.warnings {
            eprintln!("{warning}");
        }
        Ok(SavedInstances {
            instances,
            selected_instance_id: self.state.selected_instance_id.clone(),
        })
    }

    fn read_instance(&self, id: &str) -> StorageResult<Instance> {
        read_instance(&self.paths, id)
    }

    fn migrate_legacy(&mut self) -> StorageResult<()> {
        if self.state.legacy_migrated {
            return Ok(());
        }
        let legacy_path = self.paths.legacy_instances();
        let Some(mut legacy): Option<SavedInstances> = read_optional_json(&legacy_path)? else {
            return Ok(());
        };
        validate_collection(&legacy.instances)?;
        // Preflight every destination before writing anything. Conflicts must be resolved
        // explicitly; a partially completed migration can resume only when metadata agrees.
        for instance in &mut legacy.instances {
            self.set_game_directory(instance);
            let destination = self.instance_directory(&instance.id)?;
            if fs::symlink_metadata(&destination).is_ok() {
                if self.read_instance(&instance.id)? != *instance {
                    return Err(format!(
                        "Migration conflict at {}; original instances.json retained",
                        destination.display()
                    )
                    .into());
                }
            }
        }
        for instance in &legacy.instances {
            let directory = self.instance_directory(&instance.id)?;
            if !directory.try_exists()? {
                self.create_instance(instance)?;
            }
            ensure_directory(&self.paths.instance(&instance.id)?.minecraft)?;
        }
        // Read back every field from every published file before marking completion.
        for instance in &legacy.instances {
            if self.read_instance(&instance.id)? != *instance {
                return Err(
                    "Migration verification failed; original instances.json retained".into(),
                );
            }
            require_directory(&self.paths.instance(&instance.id)?.minecraft)?;
        }
        let state = StorageState {
            selected_instance_id: legacy.selected_instance_id,
            instance_order: legacy.instances.iter().map(|i| i.id.clone()).collect(),
            legacy_migrated: true,
        };
        atomic_json(&self.paths.state(), &state)?;
        self.state = state;
        // Keep instances.json byte-for-byte as the migration safety copy. The durable
        // marker prevents it from being imported again, including after deleting all instances.
        Ok(())
    }

    fn create_instance(&self, instance: &Instance) -> StorageResult<()> {
        let destination = self.instance_directory(&instance.id)?;
        if fs::symlink_metadata(&destination).is_ok() {
            return Err(format!(
                "Refusing to overwrite existing directory {}",
                destination.display()
            )
            .into());
        }
        let staging = self
            .instances_directory()
            .join(format!(".creating-{}", crate::instances::new_id()));
        fs::create_dir(&staging)?;
        let result = (|| -> StorageResult<()> {
            let staged = InstancePaths::at(staging.clone());
            fs::create_dir(&staged.minecraft)?;
            atomic_json(&staged.metadata, instance)?;
            let verified: Instance = read_json(&staged.metadata)?;
            if verified != *instance {
                return Err("Metadata verification failed".into());
            }
            if fs::symlink_metadata(&destination).is_ok() {
                return Err("Instance directory already exists".into());
            }
            fs::rename(&staging, &destination)?;
            Ok(())
        })();
        if result.is_err() {
            // This is our unpublished staging directory, verified under the storage root.
            let _ = self.remove_owned_directory(&staging);
        }
        result
    }

    /// Copy files off the UI thread. Registration waits for a fully written instance.
    pub fn start_duplicate(&self, source: &Instance) -> Result<DuplicateTask, String> {
        validate_instance(source).map_err(|e| format!("Could not duplicate instance: {e}"))?;
        let source = source.clone();
        let paths = self.paths.clone();
        let (sender, completed) = mpsc::channel();
        std::thread::Builder::new()
            .name("chunk-duplicate-instance".into())
            .spawn(move || {
                let id = crate::instances::new_id();
                let result = duplicate_with(&paths, &source, &id, copy_game_directory, atomic_json)
                    .map_err(|e| format!("Could not duplicate {}: {e}", source.name));
                let _ = sender.send(result);
            })
            .map_err(|e| format!("Could not start instance duplication: {e}"))?;
        Ok(DuplicateTask {
            completed: Some(completed),
        })
    }

    /// Consume completion once and teach the normal save layer about the new file.
    pub fn poll_duplicate(&mut self, task: &mut DuplicateTask) -> Option<Result<Instance, String>> {
        let result = match task.completed.as_ref()?.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => {
                Err("Instance duplication worker stopped unexpectedly".into())
            }
        };
        task.completed = None;
        if let Ok(instance) = &result {
            self.persisted.insert(instance.id.clone(), instance.clone());
        }
        Some(result)
    }

    pub fn save(&mut self, instances: &[Instance], selected: Option<&str>) -> Result<(), String> {
        self.save_inner(instances, selected).map_err(|e| format!(
            "Could not save instances in {}: {e}. Changes remain in memory; retry saving before closing Chunk.", self.paths.application_data().display()))
    }

    fn save_inner(&mut self, instances: &[Instance], selected: Option<&str>) -> StorageResult<()> {
        validate_collection(instances)?;
        self.ensure_directories()?;
        for instance in instances {
            if self.persisted.get(&instance.id) == Some(instance) {
                continue;
            }
            if let Some(previous) = self.persisted.get(&instance.id) {
                if self.read_instance(&instance.id)? != *previous {
                    return Err(format!(
                        "{} was changed outside Chunk; refusing to overwrite it",
                        instance.id
                    )
                    .into());
                }
                ensure_directory(&self.paths.instance(&instance.id)?.minecraft)?;
                atomic_json(&self.paths.instance(&instance.id)?.metadata, instance)?;
            } else {
                self.create_instance(instance)?;
            }
            self.persisted.insert(instance.id.clone(), instance.clone());
        }
        let state = StorageState {
            selected_instance_id: selected.map(str::to_owned),
            instance_order: instances.iter().map(|i| i.id.clone()).collect(),
            legacy_migrated: self.state.legacy_migrated,
        };
        if state != self.state {
            atomic_json(&self.paths.state(), &state)?;
            self.state = state;
        }
        // Absence from a collection is never permission to remove a directory.
        Ok(())
    }

    /// Called only by the application's confirmed delete action, before removing state.
    pub fn delete_instance(&mut self, id: &str) -> Result<(), String> {
        let delete = || -> StorageResult<()> {
            self.ensure_directories()?;
            let previous = self
                .persisted
                .get(id)
                .ok_or("Instance has not been saved; retry saving first")?;
            if self.read_instance(id)? != *previous {
                return Err(
                    "Metadata changed outside Chunk; refusing to delete the instance".into(),
                );
            }
            self.remove_owned_directory(&self.instance_directory(id)?)
        };
        delete().map_err(|e| format!("Could not delete instance {id}: {e}. The instance remains in Chunk; resolve the problem and confirm deletion again."))?;
        self.persisted.remove(id);
        Ok(())
    }

    fn remove_owned_directory(&self, directory: &Path) -> StorageResult<()> {
        remove_owned_directory(&self.paths, directory)
    }
}

/// The destination is exclusively created, and instance.json is written last.
/// Startup ignores directories without metadata, so partial copies are never loaded.
fn duplicate_with(
    paths: &LauncherPaths,
    source: &Instance,
    new_id: &str,
    copy: impl FnOnce(&Path, &Path) -> StorageResult<()>,
    write_metadata: impl FnOnce(&Path, &Instance) -> StorageResult<()>,
) -> StorageResult<Instance> {
    validate_instance(source)?;
    if source.id == new_id {
        return Err("Duplicate must have a new instance ID".into());
    }
    let original = paths.instance(&source.id)?;
    let destination = paths.instance(new_id)?;
    require_directory(paths.application_data())?;
    require_directory(&paths.instances())?;
    require_directory(&original.root).map_err(|e| {
        format!(
            "Source instance directory {} is unavailable: {e}",
            original.root.display()
        )
    })?;
    let disk: Instance = read_json(&original.metadata).map_err(|e| {
        format!(
            "Source metadata {} is unavailable or invalid: {e}",
            original.metadata.display()
        )
    })?;
    if disk != *source {
        return Err(
            "Source metadata differs from application state; save or reload before duplicating"
                .into(),
        );
    }
    require_directory(&original.minecraft).map_err(|e| {
        format!(
            "Source game directory {} is unavailable: {e}",
            original.minecraft.display()
        )
    })?;
    let mut duplicate = source.clone();
    duplicate.id = new_id.to_owned();
    duplicate.name = format!("{} (Copy)", source.name).into();
    duplicate.game_directory = destination.minecraft.to_string_lossy().into_owned().into();
    duplicate.playtime = "0h 0m".into();
    duplicate.last_played = "Never".into();
    validate_instance(&duplicate)?;

    // create_dir is exclusive on every supported platform. In particular, never
    // rename over an existing empty directory or clean up a directory we did not create.
    fs::create_dir(&destination.root).map_err(|e| format!("Could not create duplicate directory {} (existing destinations are never overwritten): {e}", destination.root.display()))?;
    let result = (|| -> StorageResult<()> {
        copy(&original.minecraft, &destination.minecraft)?;
        write_metadata(&destination.metadata, &duplicate)?;
        let verified: Instance = read_json(&destination.metadata)?;
        if verified != duplicate {
            return Err("Duplicate metadata verification failed".into());
        }
        Ok(())
    })();
    if let Err(error) = result {
        if let Err(cleanup) = remove_owned_directory(paths, &destination.root) {
            return Err(format!(
                "{error}; cleanup of {} also failed: {cleanup}",
                destination.root.display()
            )
            .into());
        }
        return Err(error);
    }
    Ok(duplicate)
}

fn copy_game_directory(source: &Path, destination: &Path) -> StorageResult<()> {
    require_directory(source)?;
    fs::create_dir(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let original = entry.path();
        let target = destination.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            copy_game_directory(&original, &target)?;
        } else if file_type.is_file() {
            // Separate file data, never hard links. Default writable permissions also
            // allow cleanup of failed copies when source files were read-only.
            let copy_file = || -> io::Result<()> {
                let mut input = File::open(&original)?;
                let mut output = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&target)?;
                io::copy(&mut input, &mut output)?;
                output.sync_all()?;
                Ok(())
            };
            copy_file().map_err(|e| {
                format!(
                    "Could not copy {} to {}: {e}",
                    original.display(),
                    target.display()
                )
            })?;
        } else {
            // Following links could escape the instance, introduce cycles or leave
            // the duplicate referencing the original. Report them rather than skip files.
            return Err(format!(
                "Cannot duplicate link or special file {}",
                original.display()
            )
            .into());
        }
    }
    Ok(())
}

fn remove_owned_directory(paths: &LauncherPaths, directory: &Path) -> StorageResult<()> {
    require_directory(directory)?;
    let parent = fs::canonicalize(paths.instances())?;
    let resolved = fs::canonicalize(directory)?;
    if resolved.parent() != Some(parent.as_path()) {
        return Err("Refusing to remove a directory outside Chunk/instances".into());
    }
    fs::remove_dir_all(resolved)?;
    Ok(())
}

/// Read exactly one instance without scanning, migrating or modifying storage.
pub fn load_instance(paths: &LauncherPaths, id: &str) -> Result<Instance, String> {
    read_instance(paths, id).map_err(|e| format!("Could not load instance {id:?}: {e}"))
}

/// Fresh reference check for managed Java removal. Reuses the instance reader;
/// unreadable instance metadata prevents deletion instead of hiding references.
pub(crate) fn java_runtime_references(
    paths: &LauncherPaths,
) -> Result<Vec<(String, PathBuf)>, String> {
    let mut references = Vec::new();
    let entries = match fs::read_dir(paths.instances()) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(references),
        Err(e) => return Err(format!("Cannot check saved Java selections: {e}")),
    };
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        let Some(id) = name.to_str() else {
            continue;
        };
        let Ok(location) = paths.instance(id) else {
            continue;
        };
        if !entry.file_type().map_err(|e| e.to_string())?.is_dir() {
            continue;
        }
        match fs::symlink_metadata(&location.metadata) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.to_string()),
            Ok(_) => {}
        }
        let instance = load_instance(paths, id).map_err(|e| {
            format!("Cannot safely remove Java until saved instance {id:?} can be checked: {e}")
        })?;
        if let Some(path) = instance.java_settings.selected_executable() {
            references.push((instance.id, path));
        }
    }
    Ok(references)
}

fn read_instance(paths: &LauncherPaths, id: &str) -> StorageResult<Instance> {
    let location = paths.instance(id)?;
    for directory in [
        paths.application_data().to_path_buf(),
        paths.instances(),
        location.root,
    ] {
        require_directory(&directory)?;
    }
    let instance: Instance = read_json(&location.metadata)?;
    validate_instance(&instance)?;
    if instance.id != id {
        return Err("Metadata ID does not match its directory".into());
    }
    Ok(instance)
}

fn validate_instance(instance: &Instance) -> StorageResult<()> {
    validate_id(&instance.id)?;
    if !(crate::java_memory::MIN_MEMORY_MB..=crate::java_memory::MAX_MEMORY_MB)
        .contains(&instance.java_settings.memory_mb)
    {
        return Err("Invalid Java runtime or memory allocation".into());
    }
    Ok(())
}

fn validate_collection(instances: &[Instance]) -> StorageResult<()> {
    let mut ids = HashSet::new();
    for instance in instances {
        validate_instance(instance)?;
        if !ids.insert(&instance.id) {
            return Err("Duplicate instance ID".into());
        }
    }
    Ok(())
}

fn read_optional_json<T: serde::de::DeserializeOwned>(path: &Path) -> StorageResult<Option<T>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
        Ok(_) => read_json(path).map(Some),
    }
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> StorageResult<T> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(format!("{} must be a regular metadata file", path.display()).into());
    }
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}

pub(crate) fn atomic_json(path: &Path, value: &impl Serialize) -> StorageResult<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    let directory = path.parent().ok_or("Missing storage directory")?;
    require_directory(directory)?;
    if let Ok(metadata) = fs::symlink_metadata(path) {
        if !metadata.is_file() || metadata.file_type().is_symlink() {
            return Err("Refusing to replace non-file metadata".into());
        }
    }
    let temporary = directory.join(format!(".metadata-{}.tmp", crate::instances::new_id()));
    let result = (|| -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;

    struct TestStorage(InstanceStorage);
    impl TestStorage {
        fn new() -> Self {
            Self(InstanceStorage::at(env::temp_dir().join(format!(
                "chunk-directory-test-{}",
                crate::instances::new_id()
            ))))
        }
        fn sample(&self) -> Instance {
            let (mut instance, _) = crate::instance_creation::test_draft()
                .into_instance()
                .unwrap();
            instance.name = "A name with / path characters".into();
            instance.icon = crate::instances::InstanceIcon::Diamond;
            instance.minecraft = "custom-minecraft".into();
            instance.loader = "Fabric".into();
            instance.loader_version = Some("custom-loader".into());
            instance.java_settings.memory_mb = 8192;
            instance.java_settings.runtime_index = Some(2);
            instance.java_runtime = "Zulu Java 21.0.5".into();
            instance.memory = "8192 MB".into();
            instance.jvm_arguments = "-Dexample=true".into();
            instance.last_played = "2026-11-27".into();
            instance.playtime = "12h 5m".into();
            self.0.set_game_directory(&mut instance);
            instance
        }
        fn legacy(
            &self,
            instances: Vec<Instance>,
            selected_instance_id: Option<String>,
        ) -> Vec<u8> {
            fs::create_dir_all(&self.0.paths.application_data()).unwrap();
            let bytes = serde_json::to_vec_pretty(&SavedInstances {
                instances,
                selected_instance_id,
            })
            .unwrap();
            fs::write(
                self.0.paths.application_data().join("instances.json"),
                &bytes,
            )
            .unwrap();
            bytes
        }
    }
    impl Drop for TestStorage {
        fn drop(&mut self) {
            if let Ok(root) = fs::canonicalize(&self.0.paths.application_data()) {
                let temp = fs::canonicalize(env::temp_dir()).unwrap();
                assert_eq!(root.parent(), Some(temp.as_path()));
                assert!(
                    root.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with("chunk-directory-test-")
                );
                let _ = fs::remove_dir_all(root);
            }
        }
    }

    fn await_duplicate(
        storage: &mut InstanceStorage,
        mut task: DuplicateTask,
    ) -> Result<Instance, String> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Some(result) = storage.poll_duplicate(&mut task) {
                assert!(storage.poll_duplicate(&mut task).is_none());
                return result;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "duplication worker timed out"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    fn saved_source(test: &mut TestStorage) -> Instance {
        test.0.load().unwrap();
        let source = test.sample();
        test.0
            .save(std::slice::from_ref(&source), Some(&source.id))
            .unwrap();
        source
    }

    #[test]
    fn installation_version_selection_persists_without_replacing_other_configuration() {
        let mut test = TestStorage::new();
        let mut source = saved_source(&mut test);
        let original = source.clone();
        let versions = crate::minecraft::versions::VersionCatalog::from_fixture();
        let before = crate::installation::InstallationSettings::from_instance(&source);
        assert_eq!(before.minecraft_version, source.minecraft);
        before.apply_changes(&before, &mut source);
        assert_eq!(source, original);
        let mut settings = before.clone();
        settings.minecraft_version = versions.latest_release().unwrap().to_owned();
        settings.apply_changes(&before, &mut source);
        let mut expected = original;
        expected.minecraft = versions.latest_release().unwrap().to_owned().into();
        assert_eq!(source, expected);
        test.0
            .save(std::slice::from_ref(&source), Some(&source.id))
            .unwrap();
        let reopened = InstanceStorage::at(test.0.paths.application_data().to_path_buf())
            .load()
            .unwrap();
        assert_eq!(reopened.instances, vec![expected]);
        assert_eq!(
            crate::installation::InstallationSettings::from_instance(&reopened.instances[0])
                .minecraft_version,
            versions.latest_release().unwrap()
        );
    }

    #[test]
    fn duplication_copies_recursively_resets_usage_and_preserves_every_other_field() {
        let mut test = TestStorage::new();
        let source = saved_source(&mut test);
        let original = test.0.paths.instance(&source.id).unwrap();
        fs::create_dir_all(original.minecraft.join("saves/World One/region")).unwrap();
        fs::create_dir_all(original.minecraft.join("mods")).unwrap();
        fs::create_dir_all(original.minecraft.join("empty-directory")).unwrap();
        let files = [
            ("options.txt", b"original options".as_slice()),
            (
                "saves/World One/region/r.0.0.mca",
                b"\x00\x01\xffbinary region data".as_slice(),
            ),
            ("mods/example mod.jar", b"example mod".as_slice()),
            ("unicode-\u{00e4}.txt", b"unicode filename".as_slice()),
            ("empty-file", b"".as_slice()),
        ];
        for (relative, bytes) in files {
            fs::write(original.minecraft.join(relative), bytes).unwrap();
        }
        let original_json = fs::read(&original.metadata).unwrap();
        let original_modified = fs::metadata(&original.metadata)
            .unwrap()
            .modified()
            .unwrap();
        let file_times: Vec<_> = files
            .iter()
            .map(|(p, _)| {
                fs::metadata(original.minecraft.join(p))
                    .unwrap()
                    .modified()
                    .unwrap()
            })
            .collect();
        let task = test.0.start_duplicate(&source).unwrap();
        let duplicate = await_duplicate(&mut test.0, task).unwrap();
        assert_ne!(duplicate.id, source.id);
        let copied = test.0.paths.instance(&duplicate.id).unwrap();
        let mut expected = source.clone();
        expected.id = duplicate.id.clone();
        expected.name = format!("{} (Copy)", source.name).into();
        expected.game_directory = copied.minecraft.to_string_lossy().into_owned().into();
        expected.playtime = "0h 0m".into();
        expected.last_played = "Never".into();
        assert_eq!(duplicate, expected);
        assert_eq!(test.0.read_instance(&duplicate.id).unwrap(), duplicate);
        assert!(copied.minecraft.join("empty-directory").is_dir());
        for ((relative, bytes), modified) in files.iter().zip(file_times) {
            assert_eq!(fs::read(copied.minecraft.join(relative)).unwrap(), *bytes);
            assert_eq!(fs::read(original.minecraft.join(relative)).unwrap(), *bytes);
            assert_eq!(
                fs::metadata(original.minecraft.join(relative))
                    .unwrap()
                    .modified()
                    .unwrap(),
                modified
            );
        }
        fs::write(
            copied.minecraft.join("options.txt"),
            b"independent copied options",
        )
        .unwrap();
        assert_eq!(
            fs::read(original.minecraft.join("options.txt")).unwrap(),
            b"original options"
        );
        fs::write(
            original.minecraft.join("mods/example mod.jar"),
            b"changed original mod",
        )
        .unwrap();
        assert_eq!(
            fs::read(copied.minecraft.join("mods/example mod.jar")).unwrap(),
            b"example mod"
        );
        test.0
            .save(&[source.clone(), duplicate.clone()], Some(&duplicate.id))
            .unwrap();
        assert_eq!(fs::read(&original.metadata).unwrap(), original_json);
        assert_eq!(
            fs::metadata(&original.metadata)
                .unwrap()
                .modified()
                .unwrap(),
            original_modified
        );
        let loaded = InstanceStorage::at(test.0.paths.application_data().to_path_buf())
            .load()
            .unwrap();
        assert_eq!(loaded.instances, vec![source, duplicate.clone()]);
        assert_eq!(
            loaded.selected_instance_id.as_deref(),
            Some(duplicate.id.as_str())
        );
    }

    #[test]
    fn repeated_duplicates_generate_new_stable_ids() {
        let mut test = TestStorage::new();
        let source = saved_source(&mut test);
        let task = test.0.start_duplicate(&source).unwrap();
        let first = await_duplicate(&mut test.0, task).unwrap();
        let task = test.0.start_duplicate(&source).unwrap();
        let second = await_duplicate(&mut test.0, task).unwrap();
        let ids: HashSet<_> = [&source.id, &first.id, &second.id].into_iter().collect();
        assert_eq!(ids.len(), 3);
        for duplicate in [&first, &second] {
            validate_id(&duplicate.id).unwrap();
            assert_eq!(
                test.0.read_instance(&duplicate.id).unwrap().id,
                duplicate.id
            );
        }
    }

    #[test]
    fn missing_source_components_never_register_or_leave_partial_duplicates() {
        for missing in ["root", "metadata", "minecraft", "malformed-metadata"] {
            let mut test = TestStorage::new();
            let source = saved_source(&mut test);
            let original = test.0.paths.instance(&source.id).unwrap();
            match missing {
                "root" => test.0.remove_owned_directory(&original.root).unwrap(),
                "metadata" => fs::remove_file(&original.metadata).unwrap(),
                "minecraft" => fs::remove_dir(&original.minecraft).unwrap(),
                _ => fs::write(&original.metadata, b"malformed source JSON").unwrap(),
            }
            let before: HashSet<_> = fs::read_dir(test.0.paths.instances())
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            let task = test.0.start_duplicate(&source).unwrap();
            let error = await_duplicate(&mut test.0, task).unwrap_err();
            assert!(error.contains("Could not duplicate"), "{error}");
            assert!(error.contains("Source"), "{error}");
            let after: HashSet<_> = fs::read_dir(test.0.paths.instances())
                .unwrap()
                .map(|e| e.unwrap().file_name())
                .collect();
            assert_eq!(before, after);
            assert_eq!(test.0.persisted.len(), 1);
            if missing == "malformed-metadata" {
                assert_eq!(
                    fs::read(original.metadata).unwrap(),
                    b"malformed source JSON"
                );
            }
        }
    }

    #[test]
    fn copy_failure_removes_partial_destination_and_does_not_write_metadata() {
        let mut test = TestStorage::new();
        let source = saved_source(&mut test);
        let original = test.0.paths.instance(&source.id).unwrap();
        fs::write(original.minecraft.join("source.txt"), b"original").unwrap();
        let before = fs::read(&original.metadata).unwrap();
        let mut wrote_metadata = false;
        let result = duplicate_with(
            &test.0.paths,
            &source,
            "failed-copy",
            |_, target| {
                fs::create_dir(target)?;
                fs::write(target.join("partially-copied.txt"), b"partial")?;
                Err("simulated file copy failure".into())
            },
            |_, _| {
                wrote_metadata = true;
                Ok(())
            },
        );
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("simulated file copy failure")
        );
        assert!(!wrote_metadata);
        assert!(!test.0.paths.instance("failed-copy").unwrap().root.exists());
        assert_eq!(fs::read(original.metadata).unwrap(), before);
        assert_eq!(
            fs::read(original.minecraft.join("source.txt")).unwrap(),
            b"original"
        );
        assert_eq!(test.0.persisted.len(), 1);
    }

    #[test]
    fn metadata_failure_removes_all_copied_files() {
        let mut test = TestStorage::new();
        let source = saved_source(&mut test);
        let original = test.0.paths.instance(&source.id).unwrap();
        fs::write(original.minecraft.join("source.txt"), b"original").unwrap();
        let before = fs::read(&original.metadata).unwrap();
        let result = duplicate_with(
            &test.0.paths,
            &source,
            "failed-metadata",
            copy_game_directory,
            |_, _| Err("simulated metadata serialization failure".into()),
        );
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("serialization failure")
        );
        assert!(
            !test
                .0
                .paths
                .instance("failed-metadata")
                .unwrap()
                .root
                .exists()
        );
        assert_eq!(fs::read(original.metadata).unwrap(), before);
        assert_eq!(
            fs::read(original.minecraft.join("source.txt")).unwrap(),
            b"original"
        );
        assert_eq!(test.0.persisted.len(), 1);
        // An actual metadata write failure takes the same cleanup path.
        let result = duplicate_with(
            &test.0.paths,
            &source,
            "failed-write",
            copy_game_directory,
            |path, instance| {
                fs::create_dir(path)?;
                atomic_json(path, instance)
            },
        );
        assert!(result.is_err());
        assert!(!test.0.paths.instance("failed-write").unwrap().root.exists());
    }

    #[test]
    fn duplication_never_overwrites_existing_destinations_or_reuses_original_id() {
        for existing in ["empty-directory", "directory-with-data", "file"] {
            let mut test = TestStorage::new();
            let source = saved_source(&mut test);
            let destination = test.0.paths.instance("already-exists").unwrap();
            match existing {
                "file" => fs::write(&destination.root, b"existing file").unwrap(),
                _ => {
                    fs::create_dir(&destination.root).unwrap();
                    if existing == "directory-with-data" {
                        fs::write(destination.root.join("keep.txt"), b"existing data").unwrap();
                    }
                }
            }
            let result = duplicate_with(
                &test.0.paths,
                &source,
                "already-exists",
                |_, _| panic!("must not copy"),
                atomic_json,
            );
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("never overwritten")
            );
            match existing {
                "file" => assert_eq!(fs::read(destination.root).unwrap(), b"existing file"),
                "directory-with-data" => assert_eq!(
                    fs::read(destination.root.join("keep.txt")).unwrap(),
                    b"existing data"
                ),
                _ => assert_eq!(fs::read_dir(destination.root).unwrap().count(), 0),
            }
            assert!(
                duplicate_with(
                    &test.0.paths,
                    &source,
                    &source.id,
                    copy_game_directory,
                    atomic_json
                )
                .is_err()
            );
            assert_eq!(test.0.read_instance(&source.id).unwrap(), source);
        }
    }

    #[cfg(windows)]
    #[test]
    fn locked_source_file_causes_copy_failure_and_cleanup() {
        use std::os::windows::fs::OpenOptionsExt;
        let mut test = TestStorage::new();
        let source = saved_source(&mut test);
        let original = test.0.paths.instance(&source.id).unwrap();
        let path = original.minecraft.join("locked.dat");
        fs::write(&path, b"protected original data").unwrap();
        let locked = OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        let task = test.0.start_duplicate(&source).unwrap();
        let result = await_duplicate(&mut test.0, task);
        drop(locked);
        assert!(result.unwrap_err().contains("Could not copy"));
        assert_eq!(fs::read(path).unwrap(), b"protected original data");
        assert_eq!(fs::read_dir(test.0.paths.instances()).unwrap().count(), 1);
        assert_eq!(test.0.persisted.len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn linked_source_files_are_reported_and_partial_copy_is_removed() {
        let mut test = TestStorage::new();
        let source = saved_source(&mut test);
        let original = test.0.paths.instance(&source.id).unwrap();
        fs::write(
            original.minecraft.join("original"),
            b"independent data required",
        )
        .unwrap();
        std::os::unix::fs::symlink("original", original.minecraft.join("link")).unwrap();
        let task = test.0.start_duplicate(&source).unwrap();
        assert!(
            await_duplicate(&mut test.0, task)
                .unwrap_err()
                .contains("link or special file")
        );
        assert_eq!(
            fs::read(original.minecraft.join("original")).unwrap(),
            b"independent data required"
        );
        assert_eq!(fs::read_dir(test.0.paths.instances()).unwrap().count(), 1);
    }

    #[test]
    fn create_restart_rename_and_confirmed_delete() {
        let mut test = TestStorage::new();
        assert!(test.0.load().unwrap().instances.is_empty());
        let mut first = test.sample();
        let second = test.sample();
        let selected = Some(second.id.as_str());
        test.0
            .save(&[first.clone(), second.clone()], selected)
            .unwrap();
        let directory = test.0.instance_directory(&first.id).unwrap();
        assert!(directory.join("instance.json").is_file());
        assert_eq!(
            fs::read_dir(directory.join(".minecraft")).unwrap().count(),
            0
        );
        assert_eq!(
            Path::new(first.game_directory.as_ref()),
            directory.join(".minecraft")
        );
        let mut reopened = InstanceStorage::at(test.0.paths.application_data().to_path_buf());
        assert_eq!(
            reopened.load().unwrap(),
            SavedInstances {
                instances: vec![first.clone(), second.clone()],
                selected_instance_id: Some(second.id.clone())
            }
        );
        first.name = "Renamed".into();
        let untouched = fs::metadata(
            test.0
                .instance_directory(&second.id)
                .unwrap()
                .join("instance.json"),
        )
        .unwrap()
        .modified()
        .unwrap();
        reopened
            .save(&[first.clone(), second.clone()], selected)
            .unwrap();
        assert_eq!(
            fs::metadata(
                test.0
                    .instance_directory(&second.id)
                    .unwrap()
                    .join("instance.json")
            )
            .unwrap()
            .modified()
            .unwrap(),
            untouched
        );
        assert!(directory.is_dir());
        assert_eq!(reopened.read_instance(&first.id).unwrap(), first);
        // Saving a subset never implicitly deletes folders.
        reopened
            .save(std::slice::from_ref(&second), selected)
            .unwrap();
        assert!(directory.is_dir());
        // Only the explicit confirmed-delete API removes the folder, including game files.
        fs::write(directory.join(".minecraft/future-game-file"), b"test").unwrap();
        reopened.delete_instance(&first.id).unwrap();
        assert!(!directory.exists());
        reopened
            .save(std::slice::from_ref(&second), selected)
            .unwrap();
        assert_eq!(
            InstanceStorage::at(test.0.paths.application_data().to_path_buf())
                .load()
                .unwrap()
                .instances,
            vec![second]
        );
    }

    #[test]
    fn migration_preserves_metadata_selection_order_and_original_bytes() {
        let mut test = TestStorage::new();
        let mut first = test.sample();
        let second = test.sample();
        first.game_directory = "instances/old editable name/.minecraft".into();
        let legacy = test.legacy(vec![second.clone(), first.clone()], Some(first.id.clone()));
        test.0.set_game_directory(&mut first);
        let loaded = test.0.load().unwrap();
        assert_eq!(loaded.instances, vec![second.clone(), first.clone()]);
        assert_eq!(
            loaded.selected_instance_id.as_deref(),
            Some(first.id.as_str())
        );
        for instance in &loaded.instances {
            assert_eq!(test.0.read_instance(&instance.id).unwrap(), *instance);
            let directory = test.0.instance_directory(&instance.id).unwrap();
            assert_eq!(
                fs::read_dir(directory.join(".minecraft")).unwrap().count(),
                0
            );
        }
        assert_eq!(
            fs::read(test.0.paths.application_data().join("instances.json")).unwrap(),
            legacy
        );
        assert!(test.0.state.legacy_migrated);
        test.0.delete_instance(&first.id).unwrap();
        test.0.delete_instance(&second.id).unwrap();
        test.0.save(&[], None).unwrap();
        // A stale legacy file must never resurrect deleted instances after restart.
        assert!(
            InstanceStorage::at(test.0.paths.application_data().to_path_buf())
                .load()
                .unwrap()
                .instances
                .is_empty()
        );
        assert_eq!(
            fs::read(test.0.paths.application_data().join("instances.json")).unwrap(),
            legacy
        );
    }

    #[test]
    fn failed_migration_retains_original_and_never_overwrites_conflicts() {
        let mut test = TestStorage::new();
        let instance = test.sample();
        let legacy = test.legacy(vec![instance.clone()], None);
        test.0.ensure_directories().unwrap();
        let mut conflict = instance.clone();
        conflict.name = "Existing new-format data".into();
        test.0.create_instance(&conflict).unwrap();
        assert!(test.0.load().is_err());
        assert_eq!(test.0.read_instance(&instance.id).unwrap(), conflict);
        assert_eq!(
            fs::read(test.0.paths.application_data().join("instances.json")).unwrap(),
            legacy
        );
        assert!(!test.0.paths.application_data().join("state.json").exists());
    }

    #[test]
    fn partial_migration_resumes_without_rewriting_completed_instances() {
        let mut test = TestStorage::new();
        let first = test.sample();
        let second = test.sample();
        test.legacy(vec![first.clone(), second.clone()], Some(second.id.clone()));
        test.0.ensure_directories().unwrap();
        test.0.create_instance(&first).unwrap();
        let path = test
            .0
            .instance_directory(&first.id)
            .unwrap()
            .join("instance.json");
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(test.0.load().unwrap().instances, vec![first, second]);
        assert_eq!(fs::metadata(path).unwrap().modified().unwrap(), modified);
    }

    #[test]
    fn malformed_individual_files_and_unrelated_entries_are_left_untouched() {
        let mut test = TestStorage::new();
        test.0.load().unwrap();
        let valid = test.sample();
        test.0
            .save(std::slice::from_ref(&valid), Some(&valid.id))
            .unwrap();
        let malformed = test.0.instances_directory().join("malformed");
        fs::create_dir(&malformed).unwrap();
        fs::write(malformed.join("instance.json"), b"invalid JSON").unwrap();
        fs::create_dir(test.0.instances_directory().join("unrelated-folder")).unwrap();
        fs::write(test.0.instances_directory().join("notes.txt"), b"unrelated").unwrap();
        let mut mismatched = valid.clone();
        mismatched.id = "another-id".into();
        let mismatch = test.0.instances_directory().join("mismatch");
        fs::create_dir(&mismatch).unwrap();
        atomic_json(&mismatch.join("instance.json"), &mismatched).unwrap();
        assert_eq!(test.0.load().unwrap().instances, vec![valid.clone()]);
        assert_eq!(test.0.warnings.len(), 2);
        test.0.save(&[], None).unwrap();
        assert_eq!(
            fs::read(malformed.join("instance.json")).unwrap(),
            b"invalid JSON"
        );
        assert!(test.0.instance_directory(&valid.id).unwrap().exists());
        assert!(test.0.instances_directory().join("notes.txt").exists());
    }

    #[test]
    fn invalid_legacy_ids_and_duplicate_ids_do_not_escape_storage() {
        let mut test = TestStorage::new();
        let mut instance = test.sample();
        instance.id = "../escape".into();
        let bytes = test.legacy(vec![instance.clone()], None);
        assert!(test.0.load().is_err());
        assert_eq!(
            fs::read(test.0.paths.application_data().join("instances.json")).unwrap(),
            bytes
        );
        assert!(test.0.save(&[instance], None).is_err());
        assert!(test.0.delete_instance("../escape").is_err());
        let valid = test.sample();
        test.legacy(vec![valid.clone(), valid], None);
        assert!(test.0.load().is_err());
        assert_eq!(
            fs::read_dir(test.0.instances_directory()).unwrap().count(),
            0
        );
    }

    #[test]
    fn malformed_legacy_data_is_retained_without_completing_migration() {
        let mut test = TestStorage::new();
        fs::create_dir_all(&test.0.paths.application_data()).unwrap();
        let path = test.0.paths.application_data().join("instances.json");
        fs::write(&path, b"invalid legacy JSON").unwrap();
        assert!(test.0.load().is_err());
        assert_eq!(fs::read(path).unwrap(), b"invalid legacy JSON");
        assert!(!test.0.paths.application_data().join("state.json").exists());
        assert_eq!(
            fs::read_dir(test.0.instances_directory()).unwrap().count(),
            0
        );
    }

    #[test]
    fn restart_restores_missing_empty_game_directory() {
        let mut test = TestStorage::new();
        test.0.load().unwrap();
        let instance = test.sample();
        test.0.save(std::slice::from_ref(&instance), None).unwrap();
        let game = test
            .0
            .instance_directory(&instance.id)
            .unwrap()
            .join(".minecraft");
        fs::remove_dir(&game).unwrap();
        assert_eq!(
            InstanceStorage::at(test.0.paths.application_data().to_path_buf())
                .load()
                .unwrap()
                .instances,
            vec![instance]
        );
        assert_eq!(fs::read_dir(game).unwrap().count(), 0);
    }

    #[test]
    fn shared_directory_failures_do_not_prevent_recovering_existing_metadata() {
        let mut test = TestStorage::new();
        test.0.load().unwrap();
        let instance = test.sample();
        test.0
            .save(std::slice::from_ref(&instance), Some(&instance.id))
            .unwrap();
        let paths = test.0.paths().clone();
        let metadata = paths.instance(&instance.id).unwrap().metadata;
        let original = fs::read(&metadata).unwrap();
        let modified = fs::metadata(&metadata).unwrap().modified().unwrap();
        let state = fs::read(paths.state()).unwrap();
        for path in [
            paths.assets(),
            paths.libraries(),
            paths.versions(),
            paths.java(),
            paths.cache(),
        ] {
            fs::write(path, b"existing file blocking directory creation").unwrap();
        }
        // This is the same initialization/load sequence used by application startup,
        // with an explicitly supplied temporary root rather than OS discovery.
        let mut reopened = InstanceStorage::from_paths(paths.clone());
        assert_eq!(reopened.startup_warnings.len(), 5);
        let loaded = reopened.load().unwrap();
        assert_eq!(loaded.instances, vec![instance.clone()]);
        assert_eq!(
            loaded.selected_instance_id.as_deref(),
            Some(instance.id.as_str())
        );
        assert!(reopened.warning().unwrap().contains("Could not initialize"));
        assert_eq!(fs::read(&metadata).unwrap(), original);
        assert_eq!(
            fs::metadata(&metadata).unwrap().modified().unwrap(),
            modified
        );
        assert_eq!(fs::read(paths.state()).unwrap(), state);
        reopened
            .save(&loaded.instances, loaded.selected_instance_id.as_deref())
            .unwrap();
        assert_eq!(fs::read(&metadata).unwrap(), original);
        assert_eq!(
            fs::metadata(&metadata).unwrap().modified().unwrap(),
            modified
        );
        assert!(reopened.warning().is_some());
    }

    #[test]
    fn external_edits_are_not_overwritten_or_deleted() {
        let mut test = TestStorage::new();
        test.0.load().unwrap();
        let mut instance = test.sample();
        test.0.save(std::slice::from_ref(&instance), None).unwrap();
        let path = test
            .0
            .instance_directory(&instance.id)
            .unwrap()
            .join("instance.json");
        fs::write(&path, b"external data").unwrap();
        instance.name = "Changed in memory".into();
        assert!(test.0.save(std::slice::from_ref(&instance), None).is_err());
        assert!(test.0.delete_instance(&instance.id).is_err());
        assert_eq!(fs::read(path).unwrap(), b"external data");
    }

    #[cfg(windows)]
    #[test]
    fn migration_write_failure_keeps_original_and_can_be_retried() {
        let mut test = TestStorage::new();
        let instance = test.sample();
        let legacy = test.legacy(vec![instance.clone()], None);
        test.0.ensure_directories().unwrap();
        // Block the final completion marker; published instances can be verified on retry.
        fs::create_dir(test.0.paths.application_data().join("state.json")).unwrap();
        assert!(test.0.migrate_legacy().is_err());
        assert_eq!(
            fs::read(test.0.paths.application_data().join("instances.json")).unwrap(),
            legacy
        );
        assert!(!test.0.state.legacy_migrated);
        fs::remove_dir(test.0.paths.application_data().join("state.json")).unwrap();
        assert_eq!(test.0.load().unwrap().instances, vec![instance]);
    }

    #[cfg(windows)]
    #[test]
    fn permission_failure_keeps_previous_metadata_and_retries() {
        let mut test = TestStorage::new();
        test.0.load().unwrap();
        let mut instance = test.sample();
        test.0.save(std::slice::from_ref(&instance), None).unwrap();
        let path = test
            .0
            .instance_directory(&instance.id)
            .unwrap()
            .join("instance.json");
        let previous = fs::read(&path).unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions).unwrap();
        instance.name = "Renamed".into();
        let result = test.0.save(std::slice::from_ref(&instance), None);
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_readonly(false);
        fs::set_permissions(&path, permissions).unwrap();
        assert!(result.is_err());
        assert_eq!(fs::read(&path).unwrap(), previous);
        test.0.save(std::slice::from_ref(&instance), None).unwrap();
        assert_eq!(test.0.read_instance(&instance.id).unwrap(), instance);
    }
}
