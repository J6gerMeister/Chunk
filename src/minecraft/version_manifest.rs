//! Official Java Edition version metadata only; no game files are downloaded.
use crate::storage::{cache, paths::LauncherPaths};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    sync::mpsc::{self, Receiver, TryRecvError},
};

pub const MANIFEST_URL: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
const MAX_MANIFEST_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionManifest {
    pub latest: LatestVersions,
    pub versions: Vec<VersionMetadata>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LatestVersions {
    pub release: String,
    pub snapshot: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VersionType {
    Release,
    Snapshot,
    OldAlpha,
    OldBeta,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionMetadata {
    pub id: String,
    #[serde(rename = "type")]
    pub version_type: VersionType,
    pub release_time: String,
    pub time: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha1: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compliance_level: Option<u32>,
}

impl VersionManifest {
    pub fn latest_release(&self) -> &str {
        &self.latest.release
    }
    #[allow(dead_code)] // Kept for the future, separately selectable snapshot list.
    pub fn latest_snapshot(&self) -> &str {
        &self.latest.snapshot
    }
    pub fn available_versions(&self) -> &[VersionMetadata] {
        &self.versions
    }

    pub fn version(&self, id: &str) -> Option<&VersionMetadata> {
        self.versions.iter().find(|version| version.id == id)
    }

    fn validate(&self) -> Result<(), String> {
        if self.versions.is_empty() {
            return Err("versions must not be empty".into());
        }
        let mut ids = HashSet::new();
        for version in &self.versions {
            if version.id.trim().is_empty() || version.id.chars().any(char::is_control) {
                return Err("version ID must not be blank or contain control characters".into());
            }
            if !ids.insert(version.id.as_str()) {
                return Err(format!("duplicate version ID: {}", version.id));
            }
            if !valid_timestamp(&version.release_time) || !valid_timestamp(&version.time) {
                return Err(format!(
                    "{} has an invalid releaseTime or time; expected RFC 3339",
                    version.id
                ));
            }
            super::http::validate_metadata_url(&version.url)
                .map_err(|e| format!("{}: {e}", version.id))?;
            if let Some(sha1) = &version.sha1 {
                if sha1.len() != 40 || !sha1.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(format!("{} has an invalid sha1", version.id));
                }
            }
        }
        let release = self
            .versions
            .iter()
            .find(|v| v.id == self.latest.release)
            .ok_or("latest.release must reference an available version")?;
        if release.version_type != VersionType::Release {
            return Err("latest.release must reference a release".into());
        }
        let snapshot = self
            .versions
            .iter()
            .find(|v| v.id == self.latest.snapshot)
            .ok_or("latest.snapshot must reference an available version")?;
        // Mojang also points latest.snapshot at the release when it is the newest version.
        if !matches!(
            snapshot.version_type,
            VersionType::Release | VersionType::Snapshot
        ) {
            return Err("latest.snapshot must reference a release or snapshot".into());
        }
        Ok(())
    }
}

pub fn parse_manifest(bytes: &[u8]) -> Result<VersionManifest, String> {
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err("manifest exceeds the 8 MiB limit".into());
    }
    let manifest: VersionManifest =
        serde_json::from_slice(bytes).map_err(|e| format!("Invalid manifest JSON: {e}"))?;
    manifest
        .validate()
        .map_err(|e| format!("Invalid manifest: {e}"))?;
    Ok(manifest)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManifestSource {
    Network,
    Cache,
}

#[derive(Debug)]
pub struct ManifestResult {
    pub manifest: VersionManifest,
    pub source: ManifestSource,
    /// Offline fallback or a failed cache write does not hide usable version data.
    pub warning: Option<String>,
}

pub struct ManifestTask {
    completed: Option<Receiver<Result<ManifestResult, String>>>,
}

impl ManifestTask {
    /// Nonblocking: None means pending (or the result was already consumed).
    pub fn try_complete(&mut self) -> Option<Result<ManifestResult, String>> {
        let result = match self.completed.as_ref()?.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => {
                Err("Manifest worker stopped before returning a result".into())
            }
        };
        self.completed = None;
        Some(result)
    }
}

/// Starts network, parsing, fallback and cache writes on a worker thread. The UI
/// can poll ManifestTask::try_complete; no async runtime or UI integration is required.
pub fn fetch_manifest(paths: LauncherPaths) -> Result<ManifestTask, String> {
    start_fetch(paths, download_manifest)
}

/// Test transport injection still runs the real parser, worker and cache fallback.
#[cfg(test)]
pub(super) fn fetch_with_test_transport(
    paths: LauncherPaths,
    download: impl FnOnce() -> Result<Vec<u8>, String> + Send + 'static,
) -> Result<ManifestTask, String> {
    start_fetch(paths, move || {
        download().map(|bytes| ManifestResponse {
            status: 200,
            content_type: Some("application/json".into()),
            bytes,
        })
    })
}

fn start_fetch(
    paths: LauncherPaths,
    download: impl FnOnce() -> Result<ManifestResponse, String> + Send + 'static,
) -> Result<ManifestTask, String> {
    let (sender, completed) = mpsc::channel();
    std::thread::Builder::new()
        .name("chunk-version-manifest".into())
        .spawn(move || {
            let result = fetch_with(&paths, download);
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
        .map_err(|e| format!("Could not start manifest retrieval: {e}"))?;
    Ok(ManifestTask {
        completed: Some(completed),
    })
}

struct ManifestResponse {
    status: u16,
    content_type: Option<String>,
    bytes: Vec<u8>,
}

fn download_manifest() -> Result<ManifestResponse, String> {
    let bytes = super::http::get_json(MANIFEST_URL, MAX_MANIFEST_BYTES)?;
    Ok(ManifestResponse {
        status: 200,
        content_type: Some("application/json".into()),
        bytes,
    })
}

fn parse_response(response: &ManifestResponse) -> Result<VersionManifest, String> {
    if response.status != 200 {
        return Err(format!(
            "Manifest request returned HTTP {}",
            response.status
        ));
    }
    if let Some(content_type) = &response.content_type {
        if !content_type
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .eq_ignore_ascii_case("application/json")
        {
            return Err(format!(
                "Manifest response has unexpected Content-Type {content_type}"
            ));
        }
    }
    parse_manifest(&response.bytes)
}

fn fetch_with(
    paths: &LauncherPaths,
    download: impl FnOnce() -> Result<ManifestResponse, String>,
) -> Result<ManifestResult, String> {
    let network = download().and_then(|response| {
        let manifest = parse_response(&response)?;
        // Only validated responses reach the cache writer; keep original JSON fields.
        let warning = save_cache(paths, &response.bytes).err();
        Ok(ManifestResult {
            manifest,
            source: ManifestSource::Network,
            warning,
        })
    });
    match network {
        Ok(result) => Ok(result),
        Err(network_error) => match load_cached_manifest(paths) {
            Ok(manifest) => Ok(ManifestResult {
                manifest,
                source: ManifestSource::Cache,
                warning: Some(format!(
                    "Manifest update failed: {network_error}. Using the cached manifest."
                )),
            }),
            Err(cache_error) => Err(format!(
                "Could not retrieve the Minecraft version manifest: {network_error}. Cache fallback also failed: {cache_error}"
            )),
        },
    }
}

/// Synchronous disk helper. fetch_manifest performs this fallback on its worker.
pub fn load_cached_manifest(paths: &LauncherPaths) -> Result<VersionManifest, String> {
    let path = paths.version_manifest();
    let bytes = cache::read(paths, &path, MAX_MANIFEST_BYTES)
        .map_err(|e| format!("Could not load {}: {e}", path.display()))?;
    parse_manifest(&bytes).map_err(|e| format!("Could not load {}: {e}", path.display()))
}

fn save_cache(paths: &LauncherPaths, bytes: &[u8]) -> Result<(), String> {
    let path = paths.version_manifest();
    cache::write(paths, &path, bytes).map_err(|e| {
        format!(
            "Manifest downloaded, but could not save {}: {e}",
            path.display()
        )
    })
}

// Validate RFC 3339 calendar values without introducing a date/time dependency.
// Keep the original offset and fractional seconds exactly as Mojang supplies them.
pub(super) fn valid_timestamp(value: &str) -> bool {
    let b = value.as_bytes();
    if b.len() < 20
        || !value.is_ascii()
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
    {
        return false;
    }
    fn number(b: &[u8]) -> Option<u32> {
        b.iter().try_fold(0, |n, b| {
            b.is_ascii_digit().then(|| n * 10 + u32::from(b - b'0'))
        })
    }
    let Some(year) = number(&b[..4]) else {
        return false;
    };
    let Some(month) = number(&b[5..7]) else {
        return false;
    };
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        _ => return false,
    };
    if !matches!(number(&b[8..10]), Some(day) if day > 0 && day <= days)
        || !matches!(number(&b[11..13]), Some(0..=23))
        || !matches!(number(&b[14..16]), Some(0..=59))
        || !matches!(number(&b[17..19]), Some(0..=60))
    {
        return false;
    }
    let mut offset = 19;
    if b.get(offset) == Some(&b'.') {
        offset += 1;
        let first = offset;
        while b.get(offset).is_some_and(u8::is_ascii_digit) {
            offset += 1;
        }
        if offset == first {
            return false;
        }
    }
    let zone = &b[offset..];
    zone == b"Z"
        || (zone.len() == 6
            && matches!(zone[0], b'+' | b'-')
            && zone[3] == b':'
            && matches!(number(&zone[1..3]), Some(0..=23))
            && matches!(number(&zone[4..6]), Some(0..=59)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::{fs, time::Duration};

    const FIXTURE: &[u8] = include_bytes!("fixtures/version_manifest.json");
    struct TestPaths(LauncherPaths);
    impl TestPaths {
        fn new() -> Self {
            Self(LauncherPaths::at(std::env::temp_dir().join(format!(
                "chunk-manifest-test-{}",
                crate::instances::new_id()
            ))))
        }
        fn seed(&self) {
            save_cache(&self.0, FIXTURE).unwrap();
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
                        .starts_with("chunk-manifest-test-")
                );
                fs::remove_dir_all(root).unwrap();
            }
        }
    }
    fn response(bytes: Vec<u8>) -> ManifestResponse {
        ManifestResponse {
            status: 200,
            content_type: Some("application/json; charset=utf-8".into()),
            bytes,
        }
    }
    fn fixture_value() -> Value {
        serde_json::from_slice(FIXTURE).unwrap()
    }

    #[test]
    fn parses_all_types_latest_fields_and_original_dates() {
        let manifest = parse_manifest(FIXTURE).unwrap();
        assert_eq!(manifest.latest_release(), "1.21.8");
        assert_eq!(manifest.latest_snapshot(), "25w99a");
        let versions = manifest.available_versions();
        assert_eq!(versions.len(), 4);
        assert_eq!(
            versions.iter().map(|v| v.version_type).collect::<Vec<_>>(),
            vec![
                VersionType::Release,
                VersionType::Snapshot,
                VersionType::OldAlpha,
                VersionType::OldBeta
            ]
        );
        assert_eq!(versions[0].time, "2026-11-27T12:09:12+02:00");
        assert_eq!(versions[1].release_time, "2026-11-27T12:00:00.123Z");
        assert_eq!(versions[0].compliance_level, Some(1));
        assert!(
            versions[0]
                .url
                .starts_with("https://piston-meta.mojang.com/")
        );
        assert_eq!(
            parse_manifest(&serde_json::to_vec(&manifest).unwrap()).unwrap(),
            manifest
        );
        let mut latest_release = fixture_value();
        latest_release["latest"]["snapshot"] = json!("1.21.8");
        assert!(parse_manifest(&serde_json::to_vec(&latest_release).unwrap()).is_ok());
    }

    #[test]
    fn rejects_missing_required_fields() {
        for field in ["id", "type", "url", "releaseTime", "time"] {
            let mut value = fixture_value();
            value["versions"][0].as_object_mut().unwrap().remove(field);
            assert!(
                parse_manifest(&serde_json::to_vec(&value).unwrap()).is_err(),
                "accepted missing {field}"
            );
        }
        for field in ["latest", "versions"] {
            let mut value = fixture_value();
            value.as_object_mut().unwrap().remove(field);
            assert!(parse_manifest(&serde_json::to_vec(&value).unwrap()).is_err());
        }
        for field in ["release", "snapshot"] {
            let mut value = fixture_value();
            value["latest"].as_object_mut().unwrap().remove(field);
            assert!(parse_manifest(&serde_json::to_vec(&value).unwrap()).is_err());
        }
    }

    #[test]
    fn rejects_invalid_fields_dates_urls_and_references() {
        for (pointer, invalid) in [
            ("/versions/0/id", json!("  ")),
            ("/versions/0/id", json!("bad\nID")),
            ("/versions/0/id", json!("25w99a")),
            ("/versions/0/type", json!("unofficial")),
            ("/versions/0/type", json!("snapshot")),
            ("/versions/0/releaseTime", json!("2025-02-29T12:00:00Z")),
            ("/versions/0/time", json!("2026-11-27T25:00:00Z")),
            ("/versions/0/time", Value::Null),
            ("/versions/0/url", json!("not a URL")),
            (
                "/versions/0/url",
                json!("http://piston-meta.mojang.com/version.json"),
            ),
            (
                "/versions/0/url",
                json!("https://unofficial.example/version.json"),
            ),
            ("/versions/0/sha1", json!("invalid hash")),
            ("/latest/release", json!("missing-version")),
            ("/latest/snapshot", json!("a1.0.0")),
            ("/versions", json!([])),
        ] {
            let mut value = fixture_value();
            *value.pointer_mut(pointer).unwrap() = invalid;
            assert!(
                parse_manifest(&serde_json::to_vec(&value).unwrap()).is_err(),
                "accepted invalid {pointer}"
            );
        }
        assert!(parse_manifest(b"not JSON").is_err());
        assert!(parse_manifest(&vec![b' '; MAX_MANIFEST_BYTES as usize + 1]).is_err());
    }

    #[test]
    fn timestamp_validation_checks_calendar_and_offsets_without_normalizing() {
        for valid in [
            "2024-02-29T12:00:00Z",
            "2000-02-29T23:59:60+02:00",
            "2026-11-27T00:00:00.123456789-05:30",
        ] {
            assert!(valid_timestamp(valid), "rejected {valid}");
        }
        for invalid in [
            "",
            "yesterday",
            "1900-02-29T12:00:00Z",
            "2024-04-31T12:00:00Z",
            "2024-01-00T12:00:00Z",
            "2024-01-01T12:00:00",
            "2024-01-01T12:00:00.Z",
            "2024-01-01T12:00:00+24:00",
            "2024-01-01T12:00:00+00:60",
            "2024-01-01T12:00:00Zextra",
        ] {
            assert!(!valid_timestamp(invalid), "accepted {invalid}");
        }
    }

    #[test]
    fn loads_cache_and_reports_missing_or_malformed_cache() {
        let paths = TestPaths::new();
        assert!(
            load_cached_manifest(&paths.0)
                .unwrap_err()
                .contains("version_manifest_v2.json")
        );
        assert!(!paths.0.application_data().exists());
        paths.seed();
        assert_eq!(
            load_cached_manifest(&paths.0).unwrap(),
            parse_manifest(FIXTURE).unwrap()
        );
        fs::write(paths.0.version_manifest(), b"invalid cached JSON").unwrap();
        assert!(
            load_cached_manifest(&paths.0)
                .unwrap_err()
                .contains("Invalid manifest JSON")
        );
        assert_eq!(
            fs::read(paths.0.version_manifest()).unwrap(),
            b"invalid cached JSON"
        );
    }

    #[test]
    fn successful_network_response_creates_cache_preserving_original_json_fields() {
        let paths = TestPaths::new();
        let mut value = fixture_value();
        value["futureField"] = json!({ "preserved": true });
        let bytes = serde_json::to_vec(&value).unwrap();
        let result = fetch_with(&paths.0, || Ok(response(bytes.clone()))).unwrap();
        assert_eq!(result.source, ManifestSource::Network);
        assert!(result.warning.is_none());
        assert_eq!(fs::read(paths.0.version_manifest()).unwrap(), bytes);
        assert_eq!(load_cached_manifest(&paths.0).unwrap(), result.manifest);
        assert!(!paths.0.instances().exists());
        assert_eq!(fs::read_dir(paths.0.application_data()).unwrap().count(), 1);
    }

    #[test]
    fn network_failure_falls_back_to_validated_cache() {
        let paths = TestPaths::new();
        paths.seed();
        let result = fetch_with(&paths.0, || Err("simulated network timeout".into())).unwrap();
        assert_eq!(result.source, ManifestSource::Cache);
        assert_eq!(result.manifest, parse_manifest(FIXTURE).unwrap());
        assert!(
            result
                .warning
                .unwrap()
                .contains("simulated network timeout")
        );
        assert_eq!(fs::read(paths.0.version_manifest()).unwrap(), FIXTURE);
    }

    #[test]
    fn network_and_cache_failures_are_both_reported() {
        let paths = TestPaths::new();
        let error = fetch_with(&paths.0, || Err("simulated DNS failure".into())).unwrap_err();
        assert!(error.contains("simulated DNS failure"));
        assert!(error.contains("Cache fallback also failed"));
        assert!(error.contains("version_manifest_v2.json"));
        assert!(!paths.0.application_data().exists());
    }

    #[test]
    fn malformed_and_unsuccessful_responses_never_replace_valid_cache() {
        let paths = TestPaths::new();
        paths.seed();
        let modified = fs::metadata(paths.0.version_manifest())
            .unwrap()
            .modified()
            .unwrap();
        let mut invalid = fixture_value();
        invalid["latest"]["release"] = json!("nonexistent-version");
        let responses = [
            response(b"{malformed network JSON".to_vec()),
            response(serde_json::to_vec(&invalid).unwrap()),
            ManifestResponse {
                status: 503,
                ..response(FIXTURE.to_vec())
            },
            ManifestResponse {
                status: 302,
                ..response(FIXTURE.to_vec())
            },
            ManifestResponse {
                content_type: Some("text/html".into()),
                ..response(FIXTURE.to_vec())
            },
        ];
        for response in responses {
            let result = fetch_with(&paths.0, || Ok(response)).unwrap();
            assert_eq!(result.source, ManifestSource::Cache);
            assert!(result.warning.is_some());
            assert_eq!(fs::read(paths.0.version_manifest()).unwrap(), FIXTURE);
            assert_eq!(
                fs::metadata(paths.0.version_manifest())
                    .unwrap()
                    .modified()
                    .unwrap(),
                modified
            );
        }
    }

    #[test]
    fn malformed_response_without_cache_returns_error_without_writes() {
        let paths = TestPaths::new();
        let error = fetch_with(&paths.0, || {
            Ok(response(b"<html>server error</html>".to_vec()))
        })
        .unwrap_err();
        assert!(error.contains("Invalid manifest JSON"));
        assert!(!paths.0.application_data().exists());
    }

    #[test]
    fn cache_write_failure_keeps_network_result_and_reports_warning() {
        let paths = TestPaths::new();
        fs::create_dir_all(paths.0.application_data()).unwrap();
        fs::write(paths.0.cache(), b"existing blocking file").unwrap();
        let result = fetch_with(&paths.0, || Ok(response(FIXTURE.to_vec()))).unwrap();
        assert_eq!(result.source, ManifestSource::Network);
        assert!(result.warning.unwrap().contains("could not save"));
        assert_eq!(
            fs::read(paths.0.cache()).unwrap(),
            b"existing blocking file"
        );
    }

    #[cfg(windows)]
    #[test]
    fn failed_atomic_cache_replacement_preserves_previous_valid_cache() {
        let paths = TestPaths::new();
        paths.seed();
        let path = paths.0.version_manifest();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions).unwrap();
        let mut changed = fixture_value();
        changed["versions"][0]["time"] = json!("2026-11-28T00:00:00Z");
        let result = fetch_with(&paths.0, || {
            Ok(response(serde_json::to_vec(&changed).unwrap()))
        });
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_readonly(false);
        fs::set_permissions(&path, permissions).unwrap();
        assert!(result.unwrap().warning.unwrap().contains("could not save"));
        assert_eq!(fs::read(path).unwrap(), FIXTURE);
        assert_eq!(fs::read_dir(paths.0.cache()).unwrap().count(), 1);
    }

    #[test]
    fn fetching_returns_task_while_network_is_still_pending() {
        let paths = TestPaths::new();
        let (entered, entry) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        let mut task = start_fetch(paths.0.clone(), move || {
            entered.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
            Ok(response(FIXTURE.to_vec()))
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
            .unwrap()
            .unwrap();
        assert_eq!(result.source, ManifestSource::Network);
    }

    #[test]
    fn task_polling_delivers_result_once_and_reports_disconnected_worker() {
        let (sender, completed) = mpsc::channel();
        let mut task = ManifestTask {
            completed: Some(completed),
        };
        sender.send(Err("simulated failure".into())).unwrap();
        assert_eq!(
            task.try_complete().unwrap().unwrap_err(),
            "simulated failure"
        );
        assert!(task.try_complete().is_none());
        let (sender, completed) = mpsc::channel();
        drop(sender);
        let mut task = ManifestTask {
            completed: Some(completed),
        };
        assert!(
            task.try_complete()
                .unwrap()
                .unwrap_err()
                .contains("worker stopped")
        );
        assert!(task.try_complete().is_none());
    }
}
