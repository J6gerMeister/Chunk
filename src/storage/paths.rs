//! Launcher-owned paths. Resolving paths never creates files or changes metadata.
use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug)]
pub struct LauncherPaths {
    root: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstancePaths {
    pub root: PathBuf,
    pub minecraft: PathBuf,
    pub metadata: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientJarPaths {
    pub instance: InstancePaths,
    pub versions: PathBuf,
    pub version: PathBuf,
    pub jar: PathBuf,
}

impl InstancePaths {
    // Also used for unpublished instance staging directories.
    pub(super) fn at(root: PathBuf) -> Self {
        Self {
            minecraft: root.join(".minecraft"),
            metadata: root.join("instance.json"),
            root,
        }
    }
}

impl LauncherPaths {
    pub fn discover() -> Result<Self, String> {
        fn variable(name: &str) -> Option<PathBuf> {
            env::var_os(name)
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
        }
        #[cfg(target_os = "windows")]
        let base = variable("APPDATA");
        #[cfg(target_os = "macos")]
        let base = variable("HOME").map(|p| p.join("Library/Application Support"));
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        let base =
            variable("XDG_DATA_HOME").or_else(|| variable("HOME").map(|p| p.join(".local/share")));
        base.map(|base| Self::at(base.join("Chunk")))
            .ok_or_else(|| "Cannot locate the per-user application data directory".into())
    }

    pub(crate) fn at(root: PathBuf) -> Self {
        Self { root }
    }

    pub fn application_data(&self) -> &Path {
        &self.root
    }
    pub fn accounts(&self) -> PathBuf {
        self.root.join("accounts.json")
    }
    pub fn instances(&self) -> PathBuf {
        self.root.join("instances")
    }
    pub fn assets(&self) -> PathBuf {
        self.root.join("assets")
    }
    pub fn asset_indexes(&self) -> PathBuf {
        self.assets().join("indexes")
    }
    pub fn logging_config(&self, id: &str) -> Result<PathBuf, String> {
        validate_version_id(id)?;
        Ok(self.assets().join("log_configs").join(id))
    }
    pub fn asset_index(&self, id: &str) -> Result<PathBuf, String> {
        validate_version_id(id)?;
        Ok(self.asset_indexes().join(format!("{id}.json")))
    }
    pub fn asset_objects(&self) -> PathBuf {
        self.assets().join("objects")
    }
    pub fn asset_object(&self, hash: &str) -> Result<PathBuf, String> {
        if hash.len() != 40 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("Invalid asset SHA-1 hash".into());
        }
        let hash = hash.to_ascii_lowercase();
        Ok(self.asset_objects().join(&hash[..2]).join(hash))
    }
    pub fn asset_virtual(&self, id: &str) -> Result<PathBuf, String> {
        validate_version_id(id)?;
        Ok(self.assets().join("virtual").join(id))
    }
    pub fn asset_virtual_file(&self, id: &str, name: &str) -> Result<PathBuf, String> {
        Ok(self.asset_virtual(id)?.join(validate_asset_name(name)?))
    }
    pub fn asset_resources(&self, instance_id: &str) -> Result<PathBuf, String> {
        Ok(self.instance(instance_id)?.minecraft.join("resources"))
    }
    pub fn asset_resources_file(&self, instance_id: &str, name: &str) -> Result<PathBuf, String> {
        Ok(self
            .asset_resources(instance_id)?
            .join(validate_asset_name(name)?))
    }
    pub(crate) fn prepare_asset_indexes(&self) -> Result<(), String> {
        for path in [self.root.clone(), self.assets(), self.asset_indexes()] {
            ensure_directory(&path)
                .map_err(|e| format!("Could not prepare {}: {e}", path.display()))?;
        }
        Ok(())
    }
    pub(crate) fn prepare_asset_object(&self, hash: &str) -> Result<PathBuf, String> {
        let path = self.asset_object(hash)?;
        for directory in [
            self.root.clone(),
            self.assets(),
            self.asset_objects(),
            path.parent()
                .ok_or("Asset object has no parent")?
                .to_path_buf(),
        ] {
            ensure_directory(&directory)
                .map_err(|e| format!("Could not prepare {}: {e}", directory.display()))?;
        }
        Ok(path)
    }
    pub(crate) fn prepare_asset_virtual(&self, id: &str) -> Result<PathBuf, String> {
        let root = self.asset_virtual(id)?;
        for directory in [
            self.root.clone(),
            self.assets(),
            self.assets().join("virtual"),
            root.clone(),
        ] {
            ensure_directory(&directory).map_err(|e| e.to_string())?;
        }
        Ok(root)
    }
    pub(crate) fn prepare_asset_virtual_file(
        &self,
        id: &str,
        name: &str,
    ) -> Result<PathBuf, String> {
        let target = self.asset_virtual_file(id, name)?;
        let root = self.prepare_asset_virtual(id)?;
        prepare_named_asset(&root, name)?;
        Ok(target)
    }
    pub(crate) fn prepare_asset_resources(&self, instance_id: &str) -> Result<PathBuf, String> {
        let instance = self.instance(instance_id)?;
        for directory in [self.root.clone(), self.instances(), instance.root.clone()] {
            require_directory(&directory).map_err(|e| e.to_string())?;
        }
        ensure_directory(&instance.minecraft).map_err(|e| e.to_string())?;
        let resources = self.asset_resources(instance_id)?;
        ensure_directory(&resources).map_err(|e| e.to_string())?;
        Ok(resources)
    }
    pub(crate) fn prepare_asset_resources_file(
        &self,
        instance_id: &str,
        name: &str,
    ) -> Result<PathBuf, String> {
        let target = self.asset_resources_file(instance_id, name)?;
        let resources = self.prepare_asset_resources(instance_id)?;
        prepare_named_asset(&resources, name)?;
        Ok(target)
    }

    pub fn libraries(&self) -> PathBuf {
        self.root.join("libraries")
    }
    pub fn library_file(&self, relative: &str) -> Result<PathBuf, String> {
        if relative.is_empty() || relative.contains('\\') {
            return Err(format!("Unsafe library path: {relative:?}"));
        }
        let mut path = self.libraries();
        for component in relative.split('/') {
            validate_version_id(component)
                .map_err(|_| format!("Unsafe library path: {relative:?}"))?;
            path.push(component);
        }
        Ok(path)
    }

    pub(crate) fn prepare_library_parent(&self, relative: &str) -> Result<PathBuf, String> {
        let target = self.library_file(relative)?;
        ensure_directory(self.application_data()).map_err(|e| e.to_string())?;
        ensure_directory(&self.libraries()).map_err(|e| e.to_string())?;
        let mut parent = self.libraries();
        let components: Vec<_> = relative.split('/').collect();
        for component in &components[..components.len() - 1] {
            parent.push(component);
            ensure_directory(&parent)
                .map_err(|e| format!("Could not prepare {}: {e}", parent.display()))?;
        }
        Ok(target)
    }

    pub fn versions(&self) -> PathBuf {
        self.root.join("versions")
    }
    pub fn java(&self) -> PathBuf {
        self.root.join("java")
    }
    pub fn managed_java(&self, id: &str) -> Result<PathBuf, String> {
        validate_id(id)?;
        Ok(self.java().join(id))
    }
    pub fn java_downloads(&self) -> PathBuf {
        self.cache().join("java")
    }
    pub fn java_archive(&self, id: &str, extension: &str) -> Result<PathBuf, String> {
        validate_id(id)?;
        if !matches!(extension, "zip" | "tar.gz") {
            return Err("Unsupported Java archive format".into());
        }
        Ok(self.java_downloads().join(format!("{id}.{extension}")))
    }
    pub(crate) fn prepare_java_storage(&self) -> Result<(), String> {
        for directory in [
            self.root.clone(),
            self.java(),
            self.cache(),
            self.java_downloads(),
        ] {
            ensure_directory(&directory)
                .map_err(|e| format!("Could not prepare Java storage: {e}"))?;
        }
        Ok(())
    }
    pub fn cache(&self) -> PathBuf {
        self.root.join("cache")
    }
    pub(super) fn state(&self) -> PathBuf {
        self.root.join("state.json")
    }
    pub(super) fn legacy_instances(&self) -> PathBuf {
        self.root.join("instances.json")
    }

    pub fn version_manifest(&self) -> PathBuf {
        self.cache().join("version_manifest_v2.json")
    }

    pub fn cached_versions(&self) -> PathBuf {
        self.cache().join("versions")
    }

    pub fn version_metadata(&self, id: &str) -> Result<PathBuf, String> {
        validate_version_id(id)?;
        Ok(self.cached_versions().join(format!("{id}.json")))
    }

    pub fn client_jar(
        &self,
        instance_id: &str,
        version_id: &str,
    ) -> Result<ClientJarPaths, String> {
        validate_version_id(version_id)?;
        let instance = self.instance(instance_id)?;
        let versions = instance.minecraft.join("versions");
        let version = versions.join(version_id);
        let jar = version.join(format!("{version_id}.jar"));
        Ok(ClientJarPaths {
            instance,
            versions,
            version,
            jar,
        })
    }

    pub fn instance(&self, id: &str) -> Result<InstancePaths, String> {
        validate_id(id)?;
        Ok(InstancePaths::at(self.instances().join(id)))
    }

    /// Native generations are scoped to an instance, version and platform.
    pub fn native_directory(
        &self,
        instance_id: &str,
        version_id: &str,
        platform: &str,
    ) -> Result<PathBuf, String> {
        validate_version_id(platform)?;
        Ok(self
            .client_jar(instance_id, version_id)?
            .version
            .join("natives")
            .join(platform))
    }

    pub fn installation_state(
        &self,
        instance_id: &str,
        version_id: &str,
    ) -> Result<PathBuf, String> {
        Ok(self
            .client_jar(instance_id, version_id)?
            .version
            .join("chunk-installation.json"))
    }

    pub(crate) fn prepare_version_directory(
        &self,
        instance_id: &str,
        version_id: &str,
    ) -> Result<PathBuf, String> {
        let client = self.client_jar(instance_id, version_id)?;
        for directory in [self.root.clone(), self.instances(), client.instance.root] {
            require_directory(&directory).map_err(|e| e.to_string())?;
        }
        for directory in [
            &client.instance.minecraft,
            &client.versions,
            &client.version,
        ] {
            ensure_directory(directory).map_err(|e| e.to_string())?;
        }
        Ok(client.version)
    }

    pub(crate) fn prepare_native_directory(
        &self,
        instance_id: &str,
        version_id: &str,
        platform: &str,
    ) -> Result<PathBuf, String> {
        let client = self.client_jar(instance_id, version_id)?;
        for directory in [
            self.root.clone(),
            self.instances(),
            client.instance.root.clone(),
            client.instance.minecraft.clone(),
        ] {
            require_directory(&directory)
                .map_err(|e| format!("Native instance directory is unavailable: {e}"))?;
        }
        let root = self.native_directory(instance_id, version_id, platform)?;
        for directory in [
            client.versions,
            client.version.clone(),
            client.version.join("natives"),
            root.clone(),
        ] {
            ensure_directory(&directory).map_err(|e| e.to_string())?;
        }
        Ok(root)
    }

    /// Initialize each launcher directory independently. Errors are reported to the
    /// caller, so a blocked shared directory does not stop instance recovery.
    /// Existing directories and everything inside them are left untouched.
    pub fn initialize(&self) -> Vec<String> {
        let mut errors = Vec::new();
        if let Err(error) = ensure_directory(self.application_data()) {
            errors.push(format!(
                "Could not initialize {}: {error}",
                self.root.display()
            ));
            return errors;
        }
        for path in [
            self.instances(),
            self.assets(),
            self.libraries(),
            self.versions(),
            self.java(),
            self.cache(),
        ] {
            if let Err(error) = ensure_directory(&path) {
                errors.push(format!("Could not initialize {}: {error}", path.display()));
            }
        }
        errors
    }
}

pub(crate) fn validate_asset_name(name: &str) -> Result<PathBuf, String> {
    if name.is_empty() || name.contains('\\') {
        return Err(format!("Unsafe asset name {name:?}"));
    }
    let mut relative = PathBuf::new();
    for component in name.split('/') {
        validate_version_id(component).map_err(|_| format!("Unsafe asset name {name:?}"))?;
        relative.push(component);
    }
    Ok(relative)
}

fn prepare_named_asset(root: &Path, name: &str) -> Result<PathBuf, String> {
    let relative = validate_asset_name(name)?;
    let mut directory = root.to_path_buf();
    for component in relative.parent().into_iter().flat_map(Path::components) {
        directory.push(component.as_os_str());
        ensure_directory(&directory)
            .map_err(|e| format!("Could not prepare {}: {e}", directory.display()))?;
    }
    Ok(root.join(relative))
}

fn validate_version_id(id: &str) -> Result<(), String> {
    // Official historical IDs include spaces, periods and Unicode (20w14∞).
    // Reject path components and Windows-reserved filenames on all platforms.
    let base = id.split('.').next().unwrap_or("").to_ascii_uppercase();
    if id.is_empty()
        || id.len() > 200
        || matches!(id, "." | "..")
        || id.ends_with(['.', ' '])
        || id
            .chars()
            .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
        || [
            "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
            "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
        ]
        .contains(&base.as_str())
    {
        return Err(format!(
            "Version ID {id:?} cannot be used as a safe version filename"
        ));
    }
    Ok(())
}

/// Drafts can exist before storage discovery succeeds; keep their relative path
/// construction here as well. Persisted instances use LauncherPaths::instance.
pub fn relative_game_directory(id: &str) -> Result<String, String> {
    validate_id(id)?;
    Ok(format!("instances/{id}/.minecraft"))
}

pub(super) fn validate_id(id: &str) -> Result<(), String> {
    let upper = id.to_ascii_uppercase();
    let reserved = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        || reserved.contains(&upper.as_str())
    {
        return Err("Invalid instance directory ID".into());
    }
    Ok(())
}

pub(crate) fn require_directory(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(io::Error::other(format!(
            "{} must be a directory, not a link",
            path.display()
        )));
    }
    Ok(())
}

pub(crate) fn ensure_directory(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => require_directory(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(path)?;
            require_directory(path)
        }
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TemporaryRoot(PathBuf);
    impl TemporaryRoot {
        fn new() -> Self {
            let root =
                env::temp_dir().join(format!("chunk-paths-test-{}", crate::instances::new_id()));
            fs::create_dir(&root).unwrap();
            Self(root)
        }
        fn paths(&self) -> LauncherPaths {
            LauncherPaths::at(self.0.join("Chunk"))
        }
    }
    impl Drop for TemporaryRoot {
        fn drop(&mut self) {
            let root = fs::canonicalize(&self.0).unwrap();
            let temp = fs::canonicalize(env::temp_dir()).unwrap();
            assert_eq!(root.parent(), Some(temp.as_path()));
            assert!(
                root.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("chunk-paths-test-")
            );
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn initializes_all_missing_directories_under_application_data() {
        let temporary = TemporaryRoot::new();
        let paths = temporary.paths();
        assert!(!paths.application_data().exists());
        assert!(paths.initialize().is_empty());
        for path in [
            paths.instances(),
            paths.assets(),
            paths.libraries(),
            paths.versions(),
            paths.java(),
            paths.cache(),
        ] {
            assert!(path.is_dir());
            assert_eq!(path.parent(), Some(paths.application_data()));
            assert_eq!(fs::read_dir(path).unwrap().count(), 0);
        }
        assert_eq!(fs::read_dir(paths.application_data()).unwrap().count(), 6);
    }

    #[test]
    fn repeated_initialization_preserves_contents_and_metadata_bytes() {
        let temporary = TemporaryRoot::new();
        let paths = temporary.paths();
        assert!(paths.initialize().is_empty());
        let instance = paths.instance("stable-id-123").unwrap();
        fs::create_dir(&instance.root).unwrap();
        fs::create_dir(&instance.minecraft).unwrap();
        let mut files = Vec::new();
        files.push(instance.metadata);
        files.push(instance.minecraft.join("existing-game-file"));
        for directory in [
            paths.assets(),
            paths.libraries(),
            paths.versions(),
            paths.java(),
            paths.cache(),
        ] {
            let nested = directory.join("existing-subdirectory");
            fs::create_dir(&nested).unwrap();
            files.push(nested.join("existing-file"));
        }
        for file in &files {
            fs::write(file, b"preserve these exact bytes").unwrap();
        }
        let times: Vec<_> = files
            .iter()
            .map(|p| fs::metadata(p).unwrap().modified().unwrap())
            .collect();
        assert!(paths.initialize().is_empty());
        assert!(paths.initialize().is_empty());
        for (file, modified) in files.iter().zip(times) {
            assert_eq!(fs::read(file).unwrap(), b"preserve these exact bytes");
            assert_eq!(fs::metadata(file).unwrap().modified().unwrap(), modified);
        }
    }

    #[test]
    fn resolves_instance_root_game_and_metadata_by_stable_id() {
        let temporary = TemporaryRoot::new();
        let paths = temporary.paths();
        let (mut instance, _) = crate::instance_creation::test_draft()
            .into_instance()
            .unwrap();
        let original = paths.instance(&instance.id).unwrap();
        instance.name = "A renamed instance / with path characters".into();
        assert_eq!(paths.instance(&instance.id).unwrap(), original);
        assert_eq!(original.root, paths.instances().join(&instance.id));
        assert_eq!(original.minecraft, original.root.join(".minecraft"));
        assert_eq!(original.metadata, original.root.join("instance.json"));
        assert_ne!(paths.instance("different-id").unwrap().root, original.root);
        // Accessors have no filesystem side effects.
        assert!(!paths.application_data().exists());
        assert_eq!(
            relative_game_directory(&instance.id).unwrap(),
            format!("instances/{}/.minecraft", instance.id)
        );
    }

    #[test]
    fn rejects_ids_that_could_escape_or_replace_directory_components() {
        let temporary = TemporaryRoot::new();
        let paths = temporary.paths();
        for id in [
            "",
            ".",
            "..",
            "../outside",
            "a/b",
            "a\\b",
            "C:\\outside",
            "/outside",
            "CON",
            "trailing.",
        ] {
            assert!(paths.instance(id).is_err(), "accepted {id:?}");
            assert!(relative_game_directory(id).is_err(), "accepted {id:?}");
        }
        assert!(!paths.application_data().exists());
    }

    #[test]
    fn blocked_shared_directory_reports_error_and_continues_initialization() {
        let temporary = TemporaryRoot::new();
        let paths = temporary.paths();
        fs::create_dir(paths.application_data()).unwrap();
        fs::write(paths.assets(), b"existing blocking file").unwrap();
        let errors = paths.initialize();
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains(&paths.assets().display().to_string()));
        assert_eq!(fs::read(paths.assets()).unwrap(), b"existing blocking file");
        for path in [
            paths.instances(),
            paths.libraries(),
            paths.versions(),
            paths.java(),
            paths.cache(),
        ] {
            assert!(path.is_dir());
        }
    }

    #[test]
    fn blocked_application_root_reports_error_without_overwriting_it() {
        let temporary = TemporaryRoot::new();
        let paths = temporary.paths();
        fs::write(paths.application_data(), b"existing root file").unwrap();
        let errors = paths.initialize();
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains(&paths.application_data().display().to_string()));
        assert_eq!(
            fs::read(paths.application_data()).unwrap(),
            b"existing root file"
        );
        assert_eq!(fs::read_dir(&temporary.0).unwrap().count(), 1);
    }
}
