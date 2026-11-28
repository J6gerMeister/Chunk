use crate::instances::Instance;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Platform {
    Vanilla,
    Fabric,
    Forge,
    Quilt,
}

impl Platform {
    pub const ALL: [Self; 4] = [Self::Vanilla, Self::Fabric, Self::Forge, Self::Quilt];

    pub fn label(self) -> &'static str {
        match self {
            Self::Vanilla => "Vanilla",
            Self::Fabric => "Fabric",
            Self::Forge => "Forge",
            Self::Quilt => "Quilt",
        }
    }

    pub fn loader_versions(self) -> &'static [&'static str] {
        match self {
            Self::Vanilla => &[],
            Self::Fabric => &["0.17.2", "0.16.14"],
            Self::Forge => &["58.0.0", "57.0.2"],
            Self::Quilt => &["0.29.2", "0.28.1"],
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct InstallationSettings {
    pub platform: Platform,
    pub minecraft_version: String,
    pub loader_version: Option<&'static str>,
}

impl InstallationSettings {
    pub fn from_instance(instance: &Instance) -> Self {
        let platform = Platform::ALL
            .into_iter()
            .find(|platform| platform.label() == instance.loader)
            .unwrap_or(Platform::Vanilla);
        Self {
            platform,
            minecraft_version: instance.minecraft.to_string(),
            loader_version: instance
                .loader_version
                .as_deref()
                .and_then(|saved| {
                    platform
                        .loader_versions()
                        .iter()
                        .copied()
                        .find(|v| *v == saved)
                })
                .or_else(|| platform.loader_versions().first().copied()),
        }
    }

    /// Apply explicit edits only; loading or refreshing choices never rewrites metadata.
    pub fn apply_changes(&self, before: &Self, instance: &mut Instance) {
        if self.minecraft_version != before.minecraft_version {
            instance.minecraft = self.minecraft_version.clone().into();
        }
        if self.platform != before.platform {
            instance.loader = self.platform.label().into();
        }
        if self.platform != before.platform || self.loader_version != before.loader_version {
            instance.loader_version = self.loader_version.map(Into::into);
        }
    }

    pub fn set_platform(&mut self, platform: Platform) {
        if self.platform != platform {
            self.platform = platform;
            self.loader_version = platform.loader_versions().first().copied();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_changes_reset_to_valid_loader_version() {
        let (instance, _) = crate::instance_creation::test_draft()
            .into_instance()
            .unwrap();
        let mut settings = InstallationSettings::from_instance(&instance);
        settings.set_platform(Platform::Fabric);
        assert_eq!(settings.platform, Platform::Fabric);
        settings.loader_version = Some("0.16.14");
        settings.set_platform(Platform::Fabric);
        assert_eq!(settings.loader_version, Some("0.16.14"));
        settings.set_platform(Platform::Forge);
        assert_eq!(settings.loader_version, Some("58.0.0"));
        settings.set_platform(Platform::Vanilla);
        assert_eq!(settings.loader_version, None);
        settings.set_platform(Platform::Quilt);
        assert_eq!(settings.loader_version, Some("0.29.2"));
    }
}
