//! Shared, single-request manifest state for all Minecraft version selectors.
use super::version_manifest::{self, ManifestSource, ManifestTask, VersionManifest, VersionType};

#[derive(Default)]
pub struct VersionCatalog {
    manifest: Option<VersionManifest>,
    task: Option<ManifestTask>,
    error: Option<String>,
    source: Option<ManifestSource>,
}

impl VersionCatalog {
    /// Retries and refreshes coalesce while a request is in flight. A completed
    /// request is consumed before another can start, so stale results cannot win.
    pub fn request_load(&mut self) {
        self.request_with(|| {
            crate::storage::paths::LauncherPaths::discover()
                .and_then(version_manifest::fetch_manifest)
        });
    }

    fn request_with(&mut self, start: impl FnOnce() -> Result<ManifestTask, String>) {
        if self.task.is_some() {
            return;
        }
        self.error = None;
        match start() {
            Ok(task) => self.task = Some(task),
            Err(error) => {
                eprintln!("{error}");
                self.error = Some(error);
            }
        }
    }

    pub fn poll(&mut self) {
        let Some(result) = self.task.as_mut().and_then(ManifestTask::try_complete) else {
            return;
        };
        self.task = None;
        match result {
            Ok(result) => {
                self.manifest = Some(result.manifest);
                self.source = Some(result.source);
                self.error = None;
            }
            Err(error) => {
                eprintln!("{error}");
                self.error = Some(error);
            }
        }
    }

    pub fn is_loading(&self) -> bool {
        self.task.is_some()
    }
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
    pub fn is_cached(&self) -> bool {
        self.source == Some(ManifestSource::Cache)
    }
    pub fn releases(&self) -> impl Iterator<Item = &str> {
        self.manifest
            .iter()
            .flat_map(VersionManifest::available_versions)
            .filter(|version| version.version_type == VersionType::Release)
            .map(|version| version.id.as_str())
    }
    pub fn has_releases(&self) -> bool {
        self.releases().next().is_some()
    }
    pub fn has_release(&self, id: &str) -> bool {
        self.releases().any(|version| version == id)
    }
    pub fn latest_release(&self) -> Option<&str> {
        self.manifest.as_ref().map(VersionManifest::latest_release)
    }

    /// Metadata is requested explicitly by future consumers, never by rendering.
    #[allow(dead_code)]
    pub fn request_metadata(
        &self,
        paths: crate::storage::paths::LauncherPaths,
        id: &str,
        refresh: bool,
    ) -> Result<super::version_metadata::MetadataTask, String> {
        let manifest = self
            .manifest
            .as_ref()
            .ok_or("Minecraft version manifest has not loaded")?;
        if refresh {
            super::version_metadata::refresh_metadata(paths, manifest, id)
        } else {
            super::version_metadata::fetch_metadata(paths, manifest, id)
        }
    }

    #[cfg(test)]
    pub(crate) fn from_fixture() -> Self {
        Self {
            manifest: Some(
                version_manifest::parse_manifest(include_bytes!("fixtures/version_manifest.json"))
                    .unwrap(),
            ),
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        installation::InstallationSettings, instance_creation::CreationDraft,
        storage::paths::LauncherPaths,
    };
    use std::{
        fs,
        sync::mpsc,
        time::{Duration, Instant},
    };

    const FIXTURE: &[u8] = include_bytes!("fixtures/version_manifest.json");
    struct TestPaths(LauncherPaths);
    impl TestPaths {
        fn new() -> Self {
            Self(LauncherPaths::at(std::env::temp_dir().join(format!(
                "chunk-version-catalog-test-{}",
                crate::instances::new_id()
            ))))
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
                        .starts_with("chunk-version-catalog-test-")
                );
                fs::remove_dir_all(root).unwrap();
            }
        }
    }
    fn settle(catalog: &mut VersionCatalog) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while catalog.is_loading() {
            catalog.poll();
            assert!(Instant::now() < deadline, "manifest test task timed out");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    fn request(
        catalog: &mut VersionCatalog,
        paths: &LauncherPaths,
        result: Result<Vec<u8>, String>,
    ) {
        catalog.request_with(|| {
            version_manifest::fetch_with_test_transport(paths.clone(), move || result)
        });
    }

    #[test]
    fn shared_manifest_exposes_only_releases_and_defaults_new_instances_to_latest() {
        let paths = TestPaths::new();
        let mut catalog = VersionCatalog::default();
        let mut draft = CreationDraft::default();
        assert!(!draft.is_valid());
        assert!(draft.installation.minecraft_version.is_empty());
        request(&mut catalog, &paths.0, Ok(FIXTURE.to_vec()));
        settle(&mut catalog);
        assert_eq!(catalog.releases().collect::<Vec<_>>(), vec!["1.21.8"]);
        assert!(!catalog.has_release("25w99a"));
        assert!(!catalog.has_release("a1.0.0"));
        assert!(!catalog.has_release("b1.0"));
        draft.refresh_versions(&catalog);
        assert_eq!(draft.installation.minecraft_version, "1.21.8");
        assert!(draft.is_valid());
        assert_eq!(draft.into_instance().unwrap().0.minecraft, "1.21.8");
    }

    #[test]
    fn cache_fallback_is_ready_data_for_both_selectors() {
        let paths = TestPaths::new();
        fs::create_dir_all(paths.0.cache()).unwrap();
        fs::write(paths.0.version_manifest(), FIXTURE).unwrap();
        let mut catalog = VersionCatalog::default();
        request(&mut catalog, &paths.0, Err("offline".into()));
        settle(&mut catalog);
        assert!(catalog.is_cached());
        assert!(catalog.error().is_none());
        assert!(catalog.has_releases());
        let mut draft = CreationDraft::default();
        draft.refresh_versions(&catalog);
        let mut instance = crate::instance_creation::test_draft()
            .into_instance()
            .unwrap()
            .0;
        instance.minecraft = "an-existing-snapshot".into();
        let mut installation = InstallationSettings::from_instance(&instance);
        // Both actual interfaces render the same immutable manifest instance.
        let context = eframe::egui::Context::default();
        let mut retry = false;
        let mut output = context.run_ui(Default::default(), |ctx| {
            eframe::egui::CentralPanel::default().show(ctx, |ui| {
                crate::ui::instance_creation::show(ui, &mut draft, &catalog, &mut retry);
                ui.separator();
                crate::ui::installation::show(ui, &mut installation, &catalog, &mut retry);
            });
        });
        output.textures_delta.clear();
        assert_eq!(draft.installation.minecraft_version, "1.21.8");
        assert_eq!(installation.minecraft_version, "an-existing-snapshot");
        assert!(!retry);
    }

    #[test]
    fn loading_does_not_block_and_requests_coalesce_until_completion() {
        let paths = TestPaths::new();
        let mut catalog = VersionCatalog::default();
        let (entered, entry) = mpsc::channel();
        let (release, wait) = mpsc::channel();
        catalog.request_with(|| {
            version_manifest::fetch_with_test_transport(paths.0.clone(), move || {
                entered.send(()).unwrap();
                wait.recv_timeout(Duration::from_secs(5)).unwrap();
                Ok(FIXTURE.to_vec())
            })
        });
        entry.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(catalog.is_loading());
        assert!(catalog.error().is_none());
        assert!(!catalog.has_releases());
        catalog.poll();
        assert!(catalog.is_loading());
        catalog.request_with(|| panic!("duplicate network request"));
        let context = eframe::egui::Context::default();
        let mut draft = CreationDraft::default();
        let mut retry = false;
        let mut output = context.run_ui(Default::default(), |ctx| {
            eframe::egui::CentralPanel::default().show(ctx, |ui| {
                crate::ui::instance_creation::show(ui, &mut draft, &catalog, &mut retry);
            });
        });
        output.textures_delta.clear();
        assert!(catalog.is_loading());
        assert!(!draft.is_valid());
        release.send(()).unwrap();
        settle(&mut catalog);
        assert!(catalog.has_releases());
        assert!(catalog.error().is_none());
    }

    #[test]
    fn errors_are_retryable_and_old_completions_cannot_overwrite_retry_results() {
        let paths = TestPaths::new();
        let mut catalog = VersionCatalog::default();
        request(&mut catalog, &paths.0, Err("mock network failure".into()));
        settle(&mut catalog);
        assert!(catalog.error().unwrap().contains("mock network failure"));
        assert!(!catalog.has_releases());
        assert!(!catalog.is_loading());
        request(&mut catalog, &paths.0, Ok(FIXTURE.to_vec()));
        assert!(catalog.is_loading());
        assert!(catalog.error().is_none());
        settle(&mut catalog);
        assert_eq!(catalog.latest_release(), Some("1.21.8"));
        assert!(catalog.error().is_none());
        // Further polling cannot reapply the previous failed request.
        catalog.poll();
        assert!(catalog.error().is_none());
        assert_eq!(catalog.latest_release(), Some("1.21.8"));
    }

    #[test]
    fn spawn_errors_and_invalid_or_empty_manifests_do_not_provide_fake_choices() {
        let paths = TestPaths::new();
        let mut catalog = VersionCatalog::default();
        catalog.request_with(|| Err("worker could not start".into()));
        assert_eq!(catalog.error(), Some("worker could not start"));
        let mut invalid = serde_json::from_slice::<serde_json::Value>(FIXTURE).unwrap();
        invalid["versions"][0]["id"] = serde_json::json!("");
        let mut empty = invalid.clone();
        empty["versions"] = serde_json::json!([]);
        for bytes in [
            b"invalid JSON".to_vec(),
            serde_json::to_vec(&invalid).unwrap(),
            serde_json::to_vec(&empty).unwrap(),
        ] {
            request(&mut catalog, &paths.0, Ok(bytes));
            settle(&mut catalog);
            assert!(catalog.error().is_some());
            assert!(catalog.releases().next().is_none());
            let mut draft = CreationDraft::default();
            draft.refresh_versions(&catalog);
            assert!(draft.installation.minecraft_version.is_empty());
            assert!(!draft.is_valid());
        }
    }

    #[test]
    fn refresh_preserves_selected_release_and_never_changes_existing_instance_version() {
        let paths = TestPaths::new();
        let mut catalog = VersionCatalog::default();
        request(&mut catalog, &paths.0, Ok(FIXTURE.to_vec()));
        settle(&mut catalog);
        let mut draft = CreationDraft::default();
        draft.refresh_versions(&catalog);
        let mut instance = crate::instance_creation::test_draft()
            .into_instance()
            .unwrap()
            .0;
        instance.minecraft = "1.20.1-unlisted".into();
        let settings = InstallationSettings::from_instance(&instance);
        let mut refreshed = serde_json::from_slice::<serde_json::Value>(FIXTURE).unwrap();
        let mut new_release = refreshed["versions"][0].clone();
        new_release["id"] = serde_json::json!("new-latest-release");
        refreshed["latest"]["release"] = serde_json::json!("new-latest-release");
        refreshed["versions"]
            .as_array_mut()
            .unwrap()
            .push(new_release);
        request(
            &mut catalog,
            &paths.0,
            Ok(serde_json::to_vec(&refreshed).unwrap()),
        );
        settle(&mut catalog);
        draft.refresh_versions(&catalog);
        assert_eq!(draft.installation.minecraft_version, "1.21.8");
        assert_eq!(settings.minecraft_version, "1.20.1-unlisted");
        assert_eq!(instance.minecraft, "1.20.1-unlisted");
        // A newly opened workspace uses the newer default.
        let mut fresh = CreationDraft::default();
        fresh.refresh_versions(&catalog);
        assert_eq!(fresh.installation.minecraft_version, "new-latest-release");
        // If a selected creation version disappears, use the real latest release.
        refreshed["versions"]
            .as_array_mut()
            .unwrap()
            .retain(|v| v["id"] != "1.21.8");
        request(
            &mut catalog,
            &paths.0,
            Ok(serde_json::to_vec(&refreshed).unwrap()),
        );
        settle(&mut catalog);
        draft.refresh_versions(&catalog);
        assert_eq!(draft.installation.minecraft_version, "new-latest-release");
        assert_eq!(settings.minecraft_version, "1.20.1-unlisted");
    }
}
