pub(crate) mod http;
pub mod version_manifest;
pub mod versions;
// Metadata retrieval is intentionally not connected to UI or installation yet.
#[allow(dead_code)]
pub mod version_metadata;
// Client download operations are intentionally not connected to UI yet.
#[allow(dead_code)]
pub mod download;
// Shared library operations are intentionally not connected to UI yet.
#[allow(dead_code)]
pub mod libraries;
// Asset operations are intentionally not connected to UI or launching.
#[allow(dead_code)]
pub mod assets;
// Native preparation is intentionally not connected to UI or launching.
#[allow(dead_code)]
pub mod natives;
// Vanilla orchestration is intentionally not connected to UI or launching.
#[allow(dead_code)]
pub mod installer;
// Runtime discovery is intentionally not connected to UI or launching.
mod archive;
#[allow(dead_code)]
pub mod java;
#[allow(dead_code)] // Managed Java is intentionally not connected to UI or launching.
pub mod java_install;
#[allow(dead_code)] // Command preparation only; no Minecraft process execution or UI.
pub mod launch;
#[allow(dead_code)] // Process backend only; no UI or authentication integration.
pub mod process;
mod redaction;

#[cfg(test)]
#[path = "tests/live_installation_smoke.rs"]
mod live_installation_smoke;
