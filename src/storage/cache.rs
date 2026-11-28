//! Shared bounded reads and atomic replacement for JSON cache files.
use super::paths::{LauncherPaths, ensure_directory, require_directory};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Component, Path},
};

type CacheResult<T> = Result<T, Box<dyn std::error::Error>>;

fn prepare_parent(paths: &LauncherPaths, path: &Path, create: bool) -> CacheResult<()> {
    let cache = paths.cache();
    let relative = path
        .strip_prefix(&cache)
        .map_err(|_| "JSON cache path is outside Chunk/cache")?;
    if relative
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
        || relative.file_name().is_none()
    {
        return Err("Invalid JSON cache path".into());
    }
    let check = |directory: &Path| {
        if create {
            ensure_directory(directory)
        } else {
            require_directory(directory)
        }
    };
    check(paths.application_data())?;
    check(&cache)?;
    let mut directory = cache;
    for component in relative.parent().into_iter().flat_map(Path::components) {
        directory.push(component.as_os_str());
        check(&directory)?;
    }
    Ok(())
}

pub(crate) fn read(paths: &LauncherPaths, path: &Path, limit: u64) -> CacheResult<Vec<u8>> {
    prepare_parent(paths, path, false)?;
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err("Cache must be a regular file".into());
    }
    let mut bytes = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(format!("JSON cache exceeds {limit} bytes").into());
    }
    Ok(bytes)
}

/// The caller must parse and validate bytes before publishing them here.
pub(crate) fn write(paths: &LauncherPaths, path: &Path, bytes: &[u8]) -> CacheResult<()> {
    prepare_parent(paths, path, true)?;
    match fs::symlink_metadata(path) {
        Ok(m) if !m.is_file() || m.file_type().is_symlink() => {
            return Err("Cache destination must be a regular file".into());
        }
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    let temporary = path
        .parent()
        .ok_or("Missing cache directory")?
        .join(format!(".json-cache-{}.tmp", crate::instances::new_id()));
    let result = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result?;
    Ok(())
}
