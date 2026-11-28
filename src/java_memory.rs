use std::path::{Path, PathBuf};
pub const MIN_MEMORY_MB: u32 = 512;
pub const MAX_MEMORY_MB: u32 = 16_384;
pub const DEFAULT_MEMORY_MB: u32 = 4_096;
pub const MEMORY_STEP_MB: u32 = 256;

// Read-only migration for previously saved index-based settings. These are not
// discovered runtimes and are never displayed as installed Java installations.
pub(crate) const LEGACY_RUNTIME_PATHS: &[&str] = &[
    r"C:\\Java\\temurin-21\\bin\\javaw.exe",
    r"C:\\Java\\temurin-17\\bin\\javaw.exe",
    r"C:\\Java\\zulu-21\\bin\\javaw.exe",
];
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct JavaMemorySettings {
    pub memory_mb: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_index: Option<usize>,
}
impl JavaMemorySettings {
    pub fn selected_executable(&self) -> Option<PathBuf> {
        self.executable_path.clone().or_else(|| {
            self.runtime_index
                .and_then(|i| LEGACY_RUNTIME_PATHS.get(i))
                .map(PathBuf::from)
        })
    }
    pub fn select_executable(&mut self, path: &Path) {
        self.executable_path = Some(path.to_path_buf());
        self.runtime_index = None;
    }
}
impl Default for JavaMemorySettings {
    fn default() -> Self {
        Self {
            memory_mb: DEFAULT_MEMORY_MB,
            executable_path: None,
            runtime_index: None,
        }
    }
}
