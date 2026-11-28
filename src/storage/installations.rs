//! Installation receipts are separate from editable instance metadata.
use super::{
    instances::atomic_json,
    paths::{LauncherPaths, require_directory},
};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs,
    fs::File,
    io::{self, Read},
};

pub(crate) fn write(
    paths: &LauncherPaths,
    instance: &str,
    version: &str,
    record: &impl Serialize,
) -> Result<(), String> {
    paths.prepare_version_directory(instance, version)?;
    atomic_json(&paths.installation_state(instance, version)?, record)
        .map_err(|e| format!("Could not persist installation status: {e}"))
}

pub(crate) fn read<T: DeserializeOwned>(
    paths: &LauncherPaths,
    instance: &str,
    version: &str,
) -> Result<Option<T>, String> {
    let client = paths.client_jar(instance, version)?;
    // Missing storage means not installed; existing ancestors must never be links.
    for directory in [
        paths.application_data().to_path_buf(),
        paths.instances(),
        client.instance.root,
        client.instance.minecraft,
        client.versions,
        client.version,
    ] {
        match fs::symlink_metadata(&directory) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            _ => require_directory(&directory).map_err(|e| e.to_string())?,
        }
    }
    let path = paths.installation_state(instance, version)?;
    let metadata = match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        other => other.map_err(|e| e.to_string())?,
    };
    if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() > 1024 * 1024 {
        return Err("Installation status must be a bounded regular JSON file".into());
    }
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|e| e.to_string())?
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > 1024 * 1024 {
        return Err("Installation status exceeds 1 MiB".into());
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|e| format!("Invalid installation status: {e}"))
}
