//! Individual version JSON only. Download descriptors are data, never fetched here.
use super::{
    http,
    version_manifest::{
        ManifestSource, VersionManifest, VersionMetadata as ManifestVersion, VersionType,
        valid_timestamp,
    },
};
use crate::storage::{cache, paths::LauncherPaths};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    sync::mpsc::{self, Receiver, TryRecvError},
};

const MAX_METADATA_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MinecraftVersionMetadata {
    pub id: String,
    pub main_class: String,
    pub libraries: Vec<Library>,
    #[serde(rename = "type")]
    pub version_type: VersionType,
    pub release_time: String,
    pub time: String,
    pub asset_index: Option<AssetIndex>,
    pub assets: Option<String>,
    pub downloads: Option<VersionDownloads>,
    pub java_version: Option<JavaVersion>,
    pub logging: Option<Logging>,
    pub arguments: Option<Arguments>,
    pub minecraft_arguments: Option<String>,
    pub minimum_launcher_version: Option<u32>,
    pub compliance_level: Option<u32>,
    pub jar: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Download {
    pub url: String,
    pub sha1: Option<String>,
    pub size: Option<u64>,
    pub path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetIndex {
    pub id: String,
    pub total_size: Option<u64>,
    #[serde(flatten)]
    pub download: Download,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VersionDownloads {
    pub client: Option<Download>,
    pub server: Option<Download>,
    pub client_mappings: Option<Download>,
    pub server_mappings: Option<Download>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Library {
    pub name: String,
    // Older metadata describes Maven coordinates/URLs instead of download artifacts.
    pub url: Option<String>,
    pub downloads: Option<LibraryDownloads>,
    pub natives: Option<BTreeMap<String, String>>,
    pub extract: Option<Extract>,
    pub rules: Option<Vec<Rule>>,
    pub clientreq: Option<bool>,
    pub serverreq: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LibraryDownloads {
    pub artifact: Option<Download>,
    #[serde(default)]
    pub classifiers: BTreeMap<String, Download>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Extract {
    #[serde(default)]
    pub exclude: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JavaVersion {
    pub component: Option<String>,
    pub major_version: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Logging {
    pub client: Option<LoggingConfiguration>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LoggingConfiguration {
    pub argument: String,
    #[serde(rename = "type")]
    pub logging_type: String,
    pub file: Option<LoggingFile>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LoggingFile {
    pub id: String,
    #[serde(flatten)]
    pub download: Download,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Arguments {
    #[serde(default)]
    pub game: Vec<Argument>,
    #[serde(default)]
    pub jvm: Vec<Argument>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Argument {
    Plain(String),
    Conditional {
        rules: Vec<Rule>,
        value: ArgumentValue,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ArgumentValue {
    Single(String),
    Multiple(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    pub action: RuleAction,
    pub os: Option<OsRule>,
    pub features: Option<BTreeMap<String, bool>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleAction {
    Allow,
    Disallow,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OsRule {
    pub name: Option<String>,
    pub arch: Option<String>,
    pub version: Option<String>,
}

impl MinecraftVersionMetadata {
    pub(super) fn validate(&self, expected_id: &str) -> Result<(), String> {
        if self.id != expected_id {
            return Err(format!(
                "Metadata ID {:?} does not match requested version {expected_id:?}",
                self.id
            ));
        }
        nonblank("mainClass", &self.main_class)?;
        if !valid_timestamp(&self.time) || !valid_timestamp(&self.release_time) {
            return Err("Invalid releaseTime or time; expected RFC 3339".into());
        }
        if let Some(index) = &self.asset_index {
            nonblank("assetIndex.id", &index.id)?;
            validate_download(&index.download)?;
        }
        if let Some(downloads) = &self.downloads {
            if downloads.client.is_none() {
                return Err("downloads.client is required when downloads is present".into());
            }
            for download in [
                &downloads.client,
                &downloads.server,
                &downloads.client_mappings,
                &downloads.server_mappings,
            ]
            .into_iter()
            .flatten()
            {
                validate_download(download)?;
            }
        }
        if let Some(java) = &self.java_version {
            if java.major_version == 0 {
                return Err("javaVersion.majorVersion must be positive".into());
            }
            if let Some(component) = &java.component {
                nonblank("javaVersion.component", component)?;
            }
        }
        if let Some(logging) = &self.logging {
            if let Some(client) = &logging.client {
                nonblank("logging.client.argument", &client.argument)?;
                nonblank("logging.client.type", &client.logging_type)?;
                if let Some(file) = &client.file {
                    nonblank("logging.client.file.id", &file.id)?;
                    validate_download(&file.download)?;
                }
            }
        }
        if let Some(arguments) = &self.arguments {
            if arguments.game.is_empty() && arguments.jvm.is_empty() {
                return Err("arguments must contain game or JVM entries".into());
            }
        }
        for library in &self.libraries {
            nonblank("library.name", &library.name)?;
            if let Some(url) = &library.url {
                validate_reference_url(url)?;
            }
            if let Some(downloads) = &library.downloads {
                if downloads.artifact.is_none() && downloads.classifiers.is_empty() {
                    return Err(format!("Library {} has empty downloads", library.name));
                }
                for artifact in downloads
                    .artifact
                    .iter()
                    .chain(downloads.classifiers.values())
                {
                    validate_download(artifact)?;
                }
            }
        }
        Ok(())
    }
}

fn nonblank(field: &str, value: &str) -> Result<(), String> {
    if value.trim().is_empty() || value.chars().any(char::is_control) {
        Err(format!(
            "{field} must be nonempty and contain no control characters"
        ))
    } else {
        Ok(())
    }
}

fn validate_reference_url(url: &str) -> Result<(), String> {
    let uri: ureq::http::Uri = url
        .parse()
        .map_err(|_| format!("Invalid download descriptor URL: {url}"))?;
    // Historical descriptors can use HTTP. We only parse them, never fetch them.
    if !matches!(uri.scheme_str(), Some("https" | "http")) || uri.host().is_none() {
        return Err(format!("Invalid HTTP(S) download descriptor URL: {url}"));
    }
    Ok(())
}

fn validate_download(download: &Download) -> Result<(), String> {
    validate_reference_url(&download.url)?;
    if let Some(sha1) = &download.sha1 {
        if sha1.len() != 40 || !sha1.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("Invalid download descriptor SHA-1".into());
        }
    }
    Ok(())
}

pub fn parse_metadata(bytes: &[u8], expected_id: &str) -> Result<MinecraftVersionMetadata, String> {
    if bytes.len() as u64 > MAX_METADATA_BYTES {
        return Err("Version metadata exceeds 16 MiB".into());
    }
    nonblank("version ID", expected_id)?;
    let metadata: MinecraftVersionMetadata = serde_json::from_slice(bytes)
        .map_err(|e| format!("Invalid or unsupported version JSON: {e}"))?;
    metadata.validate(expected_id)?;
    Ok(metadata)
}

#[derive(Debug)]
pub struct MetadataResult {
    pub metadata: MinecraftVersionMetadata,
    pub source: ManifestSource,
    pub warning: Option<String>,
}

pub struct MetadataTask {
    completed: Option<Receiver<Result<MetadataResult, String>>>,
}

impl MetadataTask {
    /// Composition helper for other background services, never UI rendering.
    pub(super) fn wait(mut self) -> Result<MetadataResult, String> {
        self.completed
            .take()
            .ok_or("Metadata result was already consumed")?
            .recv()
            .map_err(|_| "Version metadata worker stopped unexpectedly")?
    }

    pub fn try_complete(&mut self) -> Option<Result<MetadataResult, String>> {
        let result = match self.completed.as_ref()?.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => {
                Err("Version metadata worker stopped unexpectedly".into())
            }
        };
        self.completed = None;
        Some(result)
    }
}

/// Cache-first asynchronous retrieval using the already-loaded official manifest.
pub fn fetch_metadata(
    paths: LauncherPaths,
    manifest: &VersionManifest,
    id: &str,
) -> Result<MetadataTask, String> {
    start_fetch(paths, manifest, id, false, |url| {
        http::get_json(url, MAX_METADATA_BYTES)
    })
}

/// Force a network update. A failed refresh falls back to valid cached metadata.
pub fn refresh_metadata(
    paths: LauncherPaths,
    manifest: &VersionManifest,
    id: &str,
) -> Result<MetadataTask, String> {
    start_fetch(paths, manifest, id, true, |url| {
        http::get_json(url, MAX_METADATA_BYTES)
    })
}

pub(super) fn start_fetch(
    paths: LauncherPaths,
    manifest: &VersionManifest,
    id: &str,
    refresh: bool,
    download: impl FnOnce(&str) -> Result<Vec<u8>, String> + Send + 'static,
) -> Result<MetadataTask, String> {
    paths.version_metadata(id)?;
    let entry = manifest
        .version(id)
        .ok_or_else(|| format!("Unknown Minecraft version ID {id:?} in the loaded manifest"))?
        .clone();
    http::validate_metadata_url(&entry.url).map_err(|e| format!("Cannot retrieve {id}: {e}"))?;
    let (sender, completed) = mpsc::channel();
    std::thread::Builder::new()
        .name("chunk-version-metadata".into())
        .spawn(move || {
            let result = fetch_with(&paths, &entry, refresh, download);
            match &result {
                Ok(result) => {
                    if let Some(warning) = &result.warning {
                        eprintln!("{warning}");
                    }
                }
                Err(error) => eprintln!("{error}"),
            }
            let _ = sender.send(result);
        })
        .map_err(|e| format!("Could not start version metadata retrieval: {e}"))?;
    Ok(MetadataTask {
        completed: Some(completed),
    })
}

fn fetch_with(
    paths: &LauncherPaths,
    entry: &ManifestVersion,
    refresh: bool,
    download: impl FnOnce(&str) -> Result<Vec<u8>, String>,
) -> Result<MetadataResult, String> {
    let cached =
        load_cached_metadata(paths, &entry.id).and_then(|metadata| match_type(metadata, entry));
    if !refresh {
        if let Ok(metadata) = &cached {
            return Ok(MetadataResult {
                metadata: metadata.clone(),
                source: ManifestSource::Cache,
                warning: None,
            });
        }
    }
    let network = download(&entry.url).and_then(|bytes| {
        let metadata = match_type(parse_metadata(&bytes, &entry.id)?, entry)?;
        let path = paths.version_metadata(&entry.id)?;
        let warning = cache::write(paths, &path, &bytes).err().map(|e| {
            format!(
                "Metadata for {} downloaded, but could not save {}: {e}",
                entry.id,
                path.display()
            )
        });
        Ok(MetadataResult {
            metadata,
            source: ManifestSource::Network,
            warning,
        })
    });
    match network {
        Ok(result) => Ok(result),
        Err(network_error) => match cached {
            Ok(metadata) => Ok(MetadataResult {
                metadata,
                source: ManifestSource::Cache,
                warning: Some(format!(
                    "Metadata refresh for {} failed: {network_error}. Using cached metadata.",
                    entry.id
                )),
            }),
            Err(cache_error) => Err(format!(
                "Could not retrieve metadata for {}: {network_error}. Cache fallback also failed: {cache_error}",
                entry.id
            )),
        },
    }
}

fn match_type(
    metadata: MinecraftVersionMetadata,
    entry: &ManifestVersion,
) -> Result<MinecraftVersionMetadata, String> {
    if metadata.version_type != entry.version_type {
        return Err(format!(
            "Metadata type for {} does not match the manifest",
            entry.id
        ));
    }
    Ok(metadata)
}

/// Synchronous disk helper, also usable offline without a loaded manifest.
/// fetch_metadata and refresh_metadata call it on their worker thread.
pub fn load_cached_metadata(
    paths: &LauncherPaths,
    id: &str,
) -> Result<MinecraftVersionMetadata, String> {
    let path = paths.version_metadata(id)?;
    let bytes = cache::read(paths, &path, MAX_METADATA_BYTES)
        .map_err(|e| format!("Could not load {}: {e}", path.display()))?;
    parse_metadata(&bytes, id).map_err(|e| format!("Could not load {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::{fs, time::Duration};

    const MODERN: &[u8] = include_bytes!("fixtures/version_metadata_modern.json");
    const LEGACY: &[u8] = include_bytes!("fixtures/version_metadata_legacy.json");
    const ID: &str = "1.21.8";
    fn manifest() -> VersionManifest {
        super::super::version_manifest::parse_manifest(include_bytes!(
            "fixtures/version_manifest.json"
        ))
        .unwrap()
    }
    struct TestPaths(LauncherPaths);
    impl TestPaths {
        fn new() -> Self {
            Self(LauncherPaths::at(std::env::temp_dir().join(format!(
                "chunk-version-metadata-test-{}",
                crate::instances::new_id()
            ))))
        }
        fn seed(&self) {
            cache::write(&self.0, &self.0.version_metadata(ID).unwrap(), MODERN).unwrap();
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
                        .starts_with("chunk-version-metadata-test-")
                );
                fs::remove_dir_all(root).unwrap();
            }
        }
    }
    fn wait(mut task: MetadataTask) -> Result<MetadataResult, String> {
        let receiver = task.completed.take().unwrap();
        receiver.recv_timeout(Duration::from_secs(5)).unwrap()
    }

    #[test]
    fn parses_modern_downloads_libraries_arguments_java_and_logging() {
        let metadata = parse_metadata(MODERN, ID).unwrap();
        assert_eq!(metadata.id, ID);
        assert_eq!(metadata.main_class, "net.minecraft.client.main.Main");
        assert_eq!(metadata.version_type, VersionType::Release);
        assert_eq!(metadata.asset_index.as_ref().unwrap().id, "fixture-assets");
        assert_eq!(metadata.asset_index.as_ref().unwrap().total_size, Some(42));
        assert_eq!(
            metadata
                .downloads
                .as_ref()
                .unwrap()
                .client
                .as_ref()
                .unwrap()
                .size,
            Some(123)
        );
        assert!(
            metadata
                .downloads
                .as_ref()
                .unwrap()
                .client_mappings
                .is_some()
        );
        assert!(
            metadata.libraries[0]
                .downloads
                .as_ref()
                .unwrap()
                .classifiers
                .contains_key("natives-linux")
        );
        assert_eq!(metadata.java_version.as_ref().unwrap().major_version, 21);
        assert_eq!(
            metadata
                .logging
                .as_ref()
                .unwrap()
                .client
                .as_ref()
                .unwrap()
                .file
                .as_ref()
                .unwrap()
                .id,
            "client.xml"
        );
        assert!(matches!(
            metadata.arguments.as_ref().unwrap().game[2],
            Argument::Conditional {
                value: ArgumentValue::Single(_),
                ..
            }
        ));
        assert!(matches!(
            metadata.arguments.as_ref().unwrap().jvm[0],
            Argument::Conditional {
                value: ArgumentValue::Multiple(_),
                ..
            }
        ));
        assert!(metadata.minecraft_arguments.is_none());
        assert_eq!(
            parse_metadata(&serde_json::to_vec(&metadata).unwrap(), ID).unwrap(),
            metadata
        );
    }

    #[test]
    fn parses_legacy_versions_without_modern_optional_fields() {
        let metadata = parse_metadata(LEGACY, "a1.0.0").unwrap();
        assert_eq!(metadata.version_type, VersionType::OldAlpha);
        assert_eq!(
            metadata.minecraft_arguments.as_deref(),
            Some("${auth_player_name} ${auth_session}")
        );
        assert!(metadata.arguments.is_none());
        assert!(metadata.java_version.is_none());
        assert!(metadata.asset_index.is_none());
        assert!(metadata.downloads.is_none());
        assert!(metadata.logging.is_none());
        assert!(metadata.libraries[0].downloads.is_none());
        assert!(metadata.libraries[1].natives.is_some());
        assert_eq!(
            parse_metadata(&serde_json::to_vec(&metadata).unwrap(), "a1.0.0").unwrap(),
            metadata
        );
    }

    #[test]
    fn rejects_missing_required_fields_and_unsupported_formats() {
        for field in [
            "id",
            "mainClass",
            "libraries",
            "type",
            "time",
            "releaseTime",
        ] {
            let mut value: Value = serde_json::from_slice(MODERN).unwrap();
            value.as_object_mut().unwrap().remove(field);
            assert!(
                parse_metadata(&serde_json::to_vec(&value).unwrap(), ID).is_err(),
                "accepted missing {field}"
            );
        }
        for (pointer, invalid) in [
            ("/mainClass", json!("")),
            ("/id", json!("wrong-version")),
            ("/time", json!("not a timestamp")),
            ("/type", json!("modded")),
            ("/javaVersion/majorVersion", json!(0)),
            ("/downloads/client/sha1", json!("invalid-hash")),
            ("/downloads/client/url", json!("file:///client.jar")),
            ("/libraries/0/downloads", json!({})),
            ("/libraries/0/name", json!("")),
            ("/arguments", json!({})),
            ("/arguments/game", json!([42])),
        ] {
            let mut value: Value = serde_json::from_slice(MODERN).unwrap();
            *value.pointer_mut(pointer).unwrap() = invalid;
            assert!(
                parse_metadata(&serde_json::to_vec(&value).unwrap(), ID).is_err(),
                "accepted {pointer}"
            );
        }
        assert!(
            parse_metadata(b"invalid JSON", ID)
                .unwrap_err()
                .contains("Invalid or unsupported")
        );
        assert!(
            parse_metadata(MODERN, "another-id")
                .unwrap_err()
                .contains("does not match")
        );
    }

    #[test]
    fn unknown_versions_missing_urls_and_unsafe_ids_never_start_network_requests() {
        let paths = TestPaths::new();
        let mut manifest = manifest();
        assert!(
            start_fetch(paths.0.clone(), &manifest, "unknown", false, |_| panic!(
                "must not fetch"
            ))
            .err()
            .unwrap()
            .contains("Unknown Minecraft version")
        );
        manifest.versions[0].url.clear();
        assert!(
            start_fetch(paths.0.clone(), &manifest, ID, false, |_| panic!(
                "must not fetch"
            ))
            .err()
            .unwrap()
            .contains("Missing version metadata URL")
        );
        manifest.versions[0].url = "https://unofficial.example/version.json".into();
        assert!(
            start_fetch(paths.0.clone(), &manifest, ID, false, |_| panic!(
                "must not fetch"
            ))
            .is_err()
        );
        for id in [
            "../escape",
            "a/b",
            "a\\b",
            "C:\\outside",
            "CON",
            "NUL.txt",
            "trailing.",
            "trailing ",
        ] {
            assert!(paths.0.version_metadata(id).is_err());
            assert!(load_cached_metadata(&paths.0, id).is_err());
        }
        assert!(!paths.0.application_data().exists());
    }

    #[test]
    fn cache_paths_preserve_historical_version_names() {
        let paths = TestPaths::new();
        for id in [ID, "3D Shareware v1.34", "20w14∞", "rd-132211"] {
            assert_eq!(
                paths.0.version_metadata(id).unwrap(),
                paths.0.cache().join("versions").join(format!("{id}.json"))
            );
        }
        assert!(!paths.0.application_data().exists());
    }

    #[test]
    fn network_uses_manifest_url_and_caches_only_json() {
        let paths = TestPaths::new();
        let manifest = manifest();
        let url = manifest.version(ID).unwrap().url.clone();
        let task = start_fetch(paths.0.clone(), &manifest, ID, false, move |requested| {
            assert_eq!(requested, url);
            Ok(MODERN.to_vec())
        })
        .unwrap();
        let result = wait(task).unwrap();
        assert_eq!(result.source, ManifestSource::Network);
        assert!(result.warning.is_none());
        assert_eq!(load_cached_metadata(&paths.0, ID).unwrap(), result.metadata);
        assert_eq!(
            fs::read(paths.0.version_metadata(ID).unwrap()).unwrap(),
            MODERN
        );
        assert_eq!(fs::read_dir(paths.0.cached_versions()).unwrap().count(), 1);
        assert_eq!(fs::read_dir(paths.0.application_data()).unwrap().count(), 1);
        assert!(!paths.0.instances().exists());
        assert!(!paths.0.versions().exists());
        assert!(!paths.0.libraries().exists());
        assert!(!paths.0.assets().exists());
    }

    #[test]
    fn valid_cache_is_used_without_network_unless_refreshing() {
        let paths = TestPaths::new();
        paths.seed();
        let task = start_fetch(paths.0.clone(), &manifest(), ID, false, |_| {
            panic!("valid cache must prevent network requests")
        })
        .unwrap();
        let result = wait(task).unwrap();
        assert_eq!(result.source, ManifestSource::Cache);
        assert!(result.warning.is_none());
        let task = start_fetch(paths.0.clone(), &manifest(), ID, true, |_| {
            Err("offline".into())
        })
        .unwrap();
        let result = wait(task).unwrap();
        assert_eq!(result.source, ManifestSource::Cache);
        assert!(result.warning.unwrap().contains("offline"));
    }

    #[test]
    fn failed_refresh_preserves_valid_cache_for_network_and_parse_failures() {
        let paths = TestPaths::new();
        paths.seed();
        let path = paths.0.version_metadata(ID).unwrap();
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        let mut wrong_type: Value = serde_json::from_slice(MODERN).unwrap();
        wrong_type["type"] = json!("snapshot");
        let mut missing_required: Value = serde_json::from_slice(MODERN).unwrap();
        missing_required
            .as_object_mut()
            .unwrap()
            .remove("mainClass");
        for response in [
            Err("network unavailable".into()),
            Ok(b"{bad JSON".to_vec()),
            Ok(serde_json::to_vec(&wrong_type).unwrap()),
            Ok(serde_json::to_vec(&missing_required).unwrap()),
        ] {
            let task =
                start_fetch(paths.0.clone(), &manifest(), ID, true, move |_| response).unwrap();
            let result = wait(task).unwrap();
            assert_eq!(result.source, ManifestSource::Cache);
            assert!(result.warning.is_some());
            assert_eq!(fs::read(&path).unwrap(), MODERN);
            assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
        }
    }

    #[test]
    fn invalid_or_missing_cache_is_reported_or_repaired_from_network() {
        let paths = TestPaths::new();
        assert!(load_cached_metadata(&paths.0, ID).is_err());
        let task = start_fetch(paths.0.clone(), &manifest(), ID, false, |_| {
            Err("mock DNS failure".into())
        })
        .unwrap();
        let error = wait(task).unwrap_err();
        assert!(error.contains("mock DNS failure"));
        assert!(error.contains("Cache fallback also failed"));
        cache::write(
            &paths.0,
            &paths.0.version_metadata(ID).unwrap(),
            b"invalid cached data",
        )
        .unwrap();
        assert!(
            load_cached_metadata(&paths.0, ID)
                .unwrap_err()
                .contains("Invalid or unsupported")
        );
        let task = start_fetch(paths.0.clone(), &manifest(), ID, false, |_| {
            Ok(MODERN.to_vec())
        })
        .unwrap();
        assert_eq!(wait(task).unwrap().source, ManifestSource::Network);
        assert!(load_cached_metadata(&paths.0, ID).is_ok());
        let mut changed: Value = serde_json::from_slice(MODERN).unwrap();
        changed["mainClass"] = json!("updated.Main");
        let task = start_fetch(paths.0.clone(), &manifest(), ID, true, move |_| {
            Ok(serde_json::to_vec(&changed).unwrap())
        })
        .unwrap();
        assert_eq!(wait(task).unwrap().metadata.main_class, "updated.Main");
        assert_eq!(
            load_cached_metadata(&paths.0, ID).unwrap().main_class,
            "updated.Main"
        );
    }

    #[test]
    fn legacy_metadata_uses_same_retrieval_and_cache_pipeline() {
        let paths = TestPaths::new();
        let task = start_fetch(paths.0.clone(), &manifest(), "a1.0.0", false, |_| {
            Ok(LEGACY.to_vec())
        })
        .unwrap();
        let result = wait(task).unwrap();
        assert!(result.metadata.arguments.is_none());
        assert_eq!(
            load_cached_metadata(&paths.0, "a1.0.0").unwrap(),
            result.metadata
        );
    }

    #[test]
    fn retrieval_is_nonblocking_and_completion_is_consumed_once() {
        let paths = TestPaths::new();
        let (entered, entry) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let mut task = start_fetch(paths.0.clone(), &manifest(), ID, false, move |_| {
            entered.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
            Ok(MODERN.to_vec())
        })
        .unwrap();
        entry.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(task.try_complete().is_none());
        release.send(()).unwrap();
        let result = task
            .completed
            .take()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        assert_eq!(result.unwrap().source, ManifestSource::Network);
        let (sender, completed) = mpsc::channel();
        sender.send(Err("mock failure".into())).unwrap();
        let mut task = MetadataTask {
            completed: Some(completed),
        };
        assert_eq!(task.try_complete().unwrap().unwrap_err(), "mock failure");
        assert!(task.try_complete().is_none());
    }

    #[cfg(windows)]
    #[test]
    fn failed_atomic_update_preserves_old_cache_and_reports_warning() {
        let paths = TestPaths::new();
        paths.seed();
        let path = paths.0.version_metadata(ID).unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions).unwrap();
        let task = start_fetch(paths.0.clone(), &manifest(), ID, true, |_| {
            Ok(MODERN.to_vec())
        })
        .unwrap();
        let result = wait(task);
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_readonly(false);
        fs::set_permissions(&path, permissions).unwrap();
        let result = result.unwrap();
        assert_eq!(result.source, ManifestSource::Network);
        assert!(result.warning.unwrap().contains("could not save"));
        assert_eq!(fs::read(path).unwrap(), MODERN);
        assert_eq!(fs::read_dir(paths.0.cached_versions()).unwrap().count(), 1);
    }
}
