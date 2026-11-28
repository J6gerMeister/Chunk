use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum InstanceIcon {
    Grass,
    Stone,
    Diamond,
}

/// Persistent instance metadata; no game files are managed here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Instance {
    pub id: String,
    pub java_settings: crate::java_memory::JavaMemorySettings,
    pub name: Cow<'static, str>,
    pub icon: InstanceIcon,
    pub game_directory: Cow<'static, str>,
    pub minecraft: Cow<'static, str>,
    pub loader: Cow<'static, str>,
    pub loader_version: Option<Cow<'static, str>>,
    pub last_played: Cow<'static, str>,
    pub playtime: Cow<'static, str>,
    pub java_runtime: Cow<'static, str>,
    pub memory: Cow<'static, str>,
    pub jvm_arguments: Cow<'static, str>,
}

/// Time, process ID and a process-local counter keep new identities distinct.
pub fn new_id() -> String {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!(
        "{time:x}-{:x}-{:x}",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    )
}
