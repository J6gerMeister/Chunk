//! Contained archive extraction for managed distributions. Links are materialized
//! as independent copies only after regular entries are complete; archive links
//! are never installed on disk or followed while creating files.
use super::download;
use crate::storage::paths::{ensure_directory, require_directory, validate_asset_name};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
const MAX_BYTES: u64 = 3 * 1024 * 1024 * 1024;
const MAX_ENTRIES: usize = 100_000;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Format {
    Zip,
    TarGz,
}
impl Format {
    pub(super) fn extension(self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::TarGz => "tar.gz",
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct StoredFile {
    pub sha256: String,
    pub size: u64,
}
pub(super) type Manifest = BTreeMap<String, StoredFile>;
pub(super) fn check_cancel(cancelled: &AtomicBool) -> Result<(), String> {
    if cancelled.load(Ordering::Relaxed) {
        Err("Java installation cancelled".into())
    } else {
        Ok(())
    }
}
pub(super) fn relative(name: &str) -> Result<PathBuf, String> {
    let mut name = name;
    while let Some(rest) = name.strip_prefix("./") {
        name = rest;
    }
    validate_asset_name(name.strip_suffix('/').unwrap_or(name))
        .map_err(|_| format!("Unsafe archive path: {name:?}"))
}
pub(super) fn prepare_parents(root: &Path, relative: &Path) -> Result<(), String> {
    require_directory(root).map_err(|e| e.to_string())?;
    let mut directory = root.to_path_buf();
    for component in relative.parent().into_iter().flat_map(Path::components) {
        directory.push(component.as_os_str());
        ensure_directory(&directory).map_err(|e| e.to_string())?;
    }
    Ok(())
}
fn name_key(path: &Path) -> String {
    let name = path.to_string_lossy().replace('\\', "/");
    if cfg!(windows) {
        name.to_lowercase()
    } else {
        name
    }
}
struct Link {
    path: PathBuf,
    target: PathBuf,
}
struct Extractor<'a, F: FnMut(usize, u64)> {
    root: &'a Path,
    cancelled: &'a AtomicBool,
    progress: F,
    names: HashSet<String>,
    links: Vec<Link>,
    entries: usize,
    files: usize,
    bytes: u64,
}
impl<F: FnMut(usize, u64)> Extractor<'_, F> {
    fn entry(&mut self, path: &Path) -> Result<(), String> {
        check_cancel(self.cancelled)?;
        self.entries += 1;
        if self.entries > MAX_ENTRIES {
            return Err("Too many runtime archive entries".into());
        }
        if path == Path::new("runtime.json") {
            return Err("Archive uses the reserved runtime metadata filename".into());
        }
        if !self.names.insert(name_key(path)) {
            return Err(format!("Duplicate archive entry: {}", path.display()));
        }
        Ok(())
    }
    fn directory(&mut self, path: &Path) -> Result<(), String> {
        prepare_parents(self.root, path)?;
        ensure_directory(&self.root.join(path)).map_err(|e| e.to_string())
    }
    fn file(
        &mut self,
        path: &Path,
        size: u64,
        mode: u32,
        reader: &mut impl Read,
    ) -> Result<(), String> {
        if size > MAX_BYTES.saturating_sub(self.bytes) {
            return Err("Runtime extraction exceeds 3 GiB".into());
        }
        prepare_parents(self.root, path)?;
        let target = self.root.join(path);
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(|e| format!("Could not extract {}: {e}", path.display()))?;
        let mut copied = 0_u64;
        let mut buffer = [0; 64 * 1024];
        loop {
            check_cancel(self.cancelled)?;
            let n = reader
                .read(&mut buffer)
                .map_err(|e| format!("Invalid archive data: {e}"))?;
            if n == 0 {
                break;
            }
            copied += n as u64;
            self.bytes += n as u64;
            if copied > size || self.bytes > MAX_BYTES {
                return Err("Archive entry exceeds declared size".into());
            }
            output.write_all(&buffer[..n]).map_err(|e| e.to_string())?;
            (self.progress)(self.files, self.bytes);
        }
        if copied != size {
            return Err("Truncated archive entry".into());
        }
        output.sync_all().map_err(|e| e.to_string())?;
        drop(output);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&target, fs::Permissions::from_mode(0o644 | (mode & 0o111)))
                .map_err(|e| e.to_string())?;
        }
        #[cfg(not(unix))]
        let _ = mode;
        self.files += 1;
        (self.progress)(self.files, self.bytes);
        Ok(())
    }
    fn link(&mut self, path: PathBuf, raw: &str, hard: bool) -> Result<(), String> {
        if raw.is_empty() || raw.contains('\\') || raw.starts_with('/') || raw.contains(':') {
            return Err("Unsafe archive link target".into());
        }
        let mut target = if hard {
            PathBuf::new()
        } else {
            path.parent().unwrap_or(Path::new("")).to_path_buf()
        };
        for component in raw.split('/') {
            match component {
                "" | "." => {}
                ".." => {
                    if !target.pop() {
                        return Err("Archive link escapes extraction directory".into());
                    }
                }
                name => target.push(relative(name)?),
            }
        }
        if target.as_os_str().is_empty() || target == path {
            return Err("Invalid or cyclic runtime archive link".into());
        }
        self.links.push(Link { path, target });
        Ok(())
    }
    fn materialize(&mut self) -> Result<(), String> {
        let mut pending = std::mem::take(&mut self.links);
        while !pending.is_empty() {
            check_cancel(self.cancelled)?;
            let mut remaining = Vec::new();
            let mut completed = 0;
            for link in &pending {
                let source = self.root.join(&link.target);
                // A directory alias must wait until links inside its target tree
                // are resolved, otherwise the copy could omit required files.
                if pending
                    .iter()
                    .any(|other| other.path.starts_with(&link.target))
                {
                    remaining.push(Link {
                        path: link.path.clone(),
                        target: link.target.clone(),
                    });
                    continue;
                }
                match fs::symlink_metadata(&source) {
                    Ok(m) if m.is_file() && !m.file_type().is_symlink() => {
                        let mut file = File::open(&source).map_err(|e| e.to_string())?;
                        #[cfg(unix)]
                        let mode = {
                            use std::os::unix::fs::PermissionsExt;
                            m.permissions().mode()
                        };
                        #[cfg(not(unix))]
                        let mode = 0;
                        self.file(&link.path, m.len(), mode, &mut file)?;
                        completed += 1;
                    }
                    Ok(m) if m.is_dir() && !m.file_type().is_symlink() => {
                        if link.path.starts_with(&link.target)
                            || link.target.starts_with(&link.path)
                        {
                            return Err("Cyclic directory alias in archive".into());
                        }
                        self.copy_directory(&link.target, &link.path)?;
                        completed += 1;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => remaining.push(Link {
                        path: link.path.clone(),
                        target: link.target.clone(),
                    }),
                    _ => return Err("Unsafe archive link source".into()),
                }
            }
            if completed == 0 {
                return Err("Unresolved or cyclic runtime archive links".into());
            }
            pending = remaining;
        }
        Ok(())
    }
    fn copy_directory(&mut self, source: &Path, target: &Path) -> Result<(), String> {
        check_cancel(self.cancelled)?;
        self.directory(target)?;
        for entry in fs::read_dir(self.root.join(source)).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let original = source.join(entry.file_name());
            let copy = target.join(entry.file_name());
            self.entry(&copy)?;
            let m = fs::symlink_metadata(entry.path()).map_err(|e| e.to_string())?;
            if m.is_dir() && !m.file_type().is_symlink() {
                self.copy_directory(&original, &copy)?;
            } else if m.is_file() && !m.file_type().is_symlink() {
                #[cfg(unix)]
                let mode = {
                    use std::os::unix::fs::PermissionsExt;
                    m.permissions().mode()
                };
                #[cfg(not(unix))]
                let mode = 0;
                let mut file = File::open(entry.path()).map_err(|e| e.to_string())?;
                self.file(&copy, m.len(), mode, &mut file)?;
            } else {
                return Err("Unsafe link source in runtime archive".into());
            }
        }
        Ok(())
    }
}
pub(super) fn extract(
    archive: &Path,
    format: Format,
    root: &Path,
    cancelled: &AtomicBool,
    progress: impl FnMut(usize, u64),
) -> Result<(), String> {
    require_directory(root).map_err(|e| e.to_string())?;
    if fs::read_dir(root)
        .map_err(|e| e.to_string())?
        .next()
        .is_some()
    {
        return Err("Runtime extraction requires an empty staging directory".into());
    }
    let mut extractor = Extractor {
        root,
        cancelled,
        progress,
        names: HashSet::new(),
        links: Vec::new(),
        entries: 0,
        files: 0,
        bytes: 0,
    };
    match format {
        Format::Zip => {
            let mut zip = zip::ZipArchive::new(File::open(archive).map_err(|e| e.to_string())?)
                .map_err(|e| format!("Invalid Java ZIP archive: {e}"))?;
            if zip.has_duplicate_names() || zip.len() > MAX_ENTRIES {
                return Err("Duplicate or excessive runtime ZIP entries".into());
            }
            for index in 0..zip.len() {
                check_cancel(cancelled)?;
                let mut entry = zip.by_index(index).map_err(|e| e.to_string())?;
                let name = entry.name().map_err(|e| e.to_string())?.into_owned();
                let path = relative(&name)?;
                extractor.entry(&path)?;
                if entry.encrypted()
                    || entry.unix_mode().is_some_and(|mode| {
                        !matches!(mode & 0o170000, 0 | 0o040000 | 0o100000 | 0o120000)
                    })
                {
                    return Err("Unsupported runtime ZIP entry type".into());
                }
                if entry.is_symlink() {
                    let mut target = String::new();
                    entry
                        .by_ref()
                        .take(4097)
                        .read_to_string(&mut target)
                        .map_err(|e| e.to_string())?;
                    if target.len() > 4096 {
                        return Err("Archive link target too long".into());
                    }
                    extractor.link(path, &target, false)?;
                } else if entry.is_dir() {
                    extractor.directory(&path)?;
                } else {
                    extractor.file(
                        &path,
                        entry.size(),
                        entry.unix_mode().unwrap_or(0),
                        &mut entry,
                    )?;
                }
            }
        }
        Format::TarGz => {
            let decoder =
                flate2::read::GzDecoder::new(File::open(archive).map_err(|e| e.to_string())?);
            let mut tar = tar::Archive::new(decoder);
            for entry in tar
                .entries()
                .map_err(|e| format!("Invalid Java tar archive: {e}"))?
            {
                check_cancel(cancelled)?;
                let mut entry = entry.map_err(|e| format!("Invalid Java tar entry: {e}"))?;
                let kind = entry.header().entry_type();
                if kind.is_pax_global_extensions() {
                    continue;
                }
                let bytes = entry.path_bytes();
                let name =
                    std::str::from_utf8(&bytes).map_err(|_| "Non-Unicode runtime archive path")?;
                if kind.is_dir() && matches!(name, "." | "./") {
                    continue;
                }
                let path = relative(name)?;
                extractor.entry(&path)?;
                if kind.is_dir() {
                    extractor.directory(&path)?;
                } else if kind.is_file() {
                    let mode = entry.header().mode().map_err(|e| e.to_string())?;
                    let size = entry.size();
                    extractor.file(&path, size, mode, &mut entry)?;
                } else if kind.is_symlink() || kind.is_hard_link() {
                    let target = entry
                        .link_name()
                        .map_err(|e| e.to_string())?
                        .ok_or("Missing archive link target")?
                        .to_str()
                        .ok_or("Non-Unicode archive link")?
                        .to_owned();
                    extractor.link(path, &target, kind.is_hard_link())?;
                } else {
                    return Err("Unsupported runtime tar entry type".into());
                }
            }
            // Force gzip's trailer/CRC validation after tar's end marker.
            let mut decoder = tar.into_inner();
            let mut trailing = 0;
            let mut buffer = [0; 64 * 1024];
            loop {
                check_cancel(cancelled)?;
                let n = decoder
                    .read(&mut buffer)
                    .map_err(|e| format!("Invalid gzip archive: {e}"))?;
                if n == 0 {
                    break;
                }
                trailing += n;
                if trailing > 16 * 1024 * 1024 {
                    return Err("Excessive trailing runtime archive data".into());
                }
            }
        }
    }
    extractor.materialize()?;
    check_cancel(cancelled)
}
pub(super) fn manifest(root: &Path, cancelled: &AtomicBool) -> Result<Manifest, String> {
    let mut result = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(directory) = stack.pop() {
        check_cancel(cancelled)?;
        require_directory(&directory).map_err(|e| e.to_string())?;
        for entry in fs::read_dir(directory).map_err(|e| e.to_string())? {
            let path = entry.map_err(|e| e.to_string())?.path();
            let metadata = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
            if metadata.file_type().is_symlink() {
                return Err("Managed runtime contains an unexpected link".into());
            }
            if metadata.is_dir() {
                stack.push(path);
            } else if metadata.is_file() {
                let relative = path
                    .strip_prefix(root)
                    .map_err(|e| e.to_string())?
                    .to_str()
                    .ok_or("Non-Unicode runtime path")?
                    .replace('\\', "/");
                if relative == "runtime.json" {
                    continue;
                }
                let (hash, size) = download::sha256_file(&path, cancelled)?;
                result.insert(relative, StoredFile { sha256: hash, size });
            } else {
                return Err("Managed runtime contains a special file".into());
            }
        }
    }
    Ok(result)
}
/// Remove only a verified immediate child; std::fs::remove_dir_all never follows
/// symlinks inside the tree. The root itself and parent must be real directories.
pub(super) fn remove_owned_tree(parent: &Path, child: &Path, prefix: &str) -> Result<(), String> {
    require_directory(parent).map_err(|e| e.to_string())?;
    require_directory(child).map_err(|e| e.to_string())?;
    let parent = fs::canonicalize(parent).map_err(|e| e.to_string())?;
    let child = fs::canonicalize(child).map_err(|e| e.to_string())?;
    if child.parent() != Some(parent.as_path())
        || !child
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with(prefix))
    {
        return Err("Refusing to remove a directory outside owned Java storage".into());
    }
    fs::remove_dir_all(child).map_err(|e| e.to_string())
}
