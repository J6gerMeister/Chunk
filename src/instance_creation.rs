use crate::{
    installation::{InstallationSettings, Platform},
    instances::{Instance, InstanceIcon},
};

pub struct CreationDraft {
    pub name: String,
    pub icon: InstanceIcon,
    pub installation: InstallationSettings,
}

impl Default for CreationDraft {
    fn default() -> Self {
        Self {
            name: "Unnamed instance".to_owned(),
            icon: InstanceIcon::Grass,
            installation: InstallationSettings {
                platform: Platform::Vanilla,
                minecraft_version: String::new(),
                loader_version: None,
            },
        }
    }
}

impl CreationDraft {
    pub fn is_valid(&self) -> bool {
        !self.name.trim().is_empty() && !self.installation.minecraft_version.is_empty()
    }

    /// Only creation defaults follow manifest changes. Existing instance settings
    /// are never passed here, and an available user selection stays selected.
    pub fn refresh_versions(&mut self, versions: &crate::minecraft::versions::VersionCatalog) {
        if !versions.has_release(&self.installation.minecraft_version) {
            if let Some(latest) = versions.latest_release() {
                self.installation.minecraft_version = latest.to_owned();
            }
        }
    }

    pub fn into_instance(self) -> Option<(Instance, InstallationSettings)> {
        if !self.is_valid() {
            return None;
        }
        let name = self.name.trim().to_owned();
        let id = crate::instances::new_id();
        let instance = Instance {
            game_directory: crate::storage::paths::relative_game_directory(&id)
                .expect("generated instance ID is valid")
                .into(),
            id,
            java_settings: Default::default(),
            name: name.into(),
            icon: self.icon,
            minecraft: self.installation.minecraft_version.clone().into(),
            loader: self.installation.platform.label().into(),
            loader_version: self.installation.loader_version.map(Into::into),
            last_played: "Never".into(),
            playtime: "0h 0m".into(),
            java_runtime: "Not selected".into(),
            memory: "4096 MB".into(),
            jvm_arguments: "<none>".into(),
        };
        Some((instance, self.installation))
    }
}

#[cfg(test)]
pub(crate) fn test_draft() -> CreationDraft {
    let mut draft = CreationDraft::default();
    draft.refresh_versions(&crate::minecraft::versions::VersionCatalog::from_fixture());
    draft
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn creation_validates_and_keeps_configuration() {
        let mut draft = CreationDraft {
            name: "  ".into(),
            ..test_draft()
        };
        assert!(!draft.is_valid());
        draft.name = "  Sample  ".into();
        draft.installation.set_platform(Platform::Fabric);
        draft.installation.loader_version = Some("0.16.14");
        let (instance, installation) = draft.into_instance().unwrap();
        assert_eq!(instance.name, "Sample");
        assert_eq!(instance.loader, "Fabric");
        assert_eq!(instance.loader_version.as_deref(), Some("0.16.14"));
        assert_eq!(
            installation.loader_version,
            instance.loader_version.as_deref()
        );
    }
}
