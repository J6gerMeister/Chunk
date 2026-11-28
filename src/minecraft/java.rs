//! Read-only Java discovery and validation. No UI, downloads or game launching.
//! JVM probes run on workers with bounded time and output. Compatibility is pure
//! and deliberately requires the exact major declared by Mojang metadata.
use super::{libraries::normalize_arch, version_metadata::MinecraftVersionMetadata};
use crate::{java_memory::JavaMemorySettings, storage::paths::LauncherPaths};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    env,
    ffi::OsString,
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    time::{Duration, Instant},
};

const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const PIPE_LIMIT: usize = 64 * 1024;
const MAX_DIRECTORIES: usize = 1024;
const MAX_CANDIDATES: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JavaVersion {
    pub raw: String,
    pub major: u32,
    /// Numeric comparison components, normalized for Java 8's 1.8.0_update format.
    pub components: Vec<u32>,
    pub pre_release: bool,
}
pub fn parse_java_version(raw: &str) -> Result<JavaVersion, String> {
    let raw = raw.trim().trim_matches('"');
    if raw.is_empty()
        || raw.len() > 160
        || raw
            .chars()
            .any(|c| !c.is_ascii_alphanumeric() && !"._-+".contains(c))
    {
        return Err("Invalid Java version string".into());
    }
    if raw.matches('+').count() > 1 {
        return Err("Invalid Java build suffix".into());
    }
    if let Some((_, build)) = raw.split_once('+') {
        let number = build.split('-').next().unwrap_or("");
        if number.is_empty() || !number.bytes().all(|c| c.is_ascii_digit()) || build.ends_with('-')
        {
            return Err("Invalid Java build suffix".into());
        }
    }
    let core = raw.split(['-', '+']).next().unwrap_or("");
    let (number, update) = core
        .split_once('_')
        .map_or((core, None), |(v, u)| (v, Some(u)));
    let mut components = number
        .split('.')
        .map(|part| {
            if part.is_empty() || !part.bytes().all(|c| c.is_ascii_digit()) {
                return Err("Invalid Java version number".to_string());
            }
            part.parse::<u32>()
                .map_err(|_| "Java version component is too large".into())
        })
        .collect::<Result<Vec<_>, String>>()?;
    if components.len() > 8 {
        return Err("Unsupported Java version format".into());
    }
    let legacy = components.first() == Some(&1);
    if legacy {
        if components.len() < 2 || components[1] == 0 || components[1] > 8 {
            return Err("Invalid legacy Java version".into());
        }
        components.remove(0);
        if let Some(update) = update {
            if update.is_empty() || !update.bytes().all(|c| c.is_ascii_digit()) {
                return Err("Invalid legacy Java update".into());
            }
            components.push(update.parse().map_err(|_| "Java update is too large")?);
        }
    } else if update.is_some() {
        return Err("Unexpected Java update suffix".into());
    }
    let major = *components
        .first()
        .filter(|n| **n > 0)
        .ok_or("Java major version must be positive")?;
    let before_build = raw.split('+').next().unwrap_or(raw);
    let suffix = before_build.split_once('-').map(|(_, s)| s);
    if suffix == Some("") {
        return Err("Empty Java prerelease suffix".into());
    }
    if raw.ends_with('+') {
        return Err("Empty Java build suffix".into());
    }
    let pre_release = suffix.is_some_and(|s| {
        !s.eq_ignore_ascii_case("lts")
            && !(legacy
                && s.strip_prefix('b')
                    .is_some_and(|b| !b.is_empty() && b.bytes().all(|c| c.is_ascii_digit())))
    });
    Ok(JavaVersion {
        raw: raw.into(),
        major,
        components,
        pre_release,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JavaArchitecture {
    X86,
    X86_64,
    Aarch64,
    Arm32,
    Other(String),
    Unknown,
}
impl JavaArchitecture {
    pub fn parse(value: &str) -> Self {
        match normalize_arch(&value.trim().to_ascii_lowercase()) {
            "x86" => Self::X86,
            "x86_64" => Self::X86_64,
            "aarch64" => Self::Aarch64,
            "arm" => Self::Arm32,
            "" => Self::Unknown,
            other => Self::Other(other.into()),
        }
    }
    fn bits(&self) -> Option<u8> {
        match self {
            Self::X86 | Self::Arm32 => Some(32),
            Self::X86_64 | Self::Aarch64 => Some(64),
            _ => None,
        }
    }
    fn host() -> Self {
        Self::parse(env::consts::ARCH)
    }
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum DetectionSource {
    Configured,
    Environment(String),
    SearchPath,
    System,
    ChunkManaged,
    Explicit,
}
#[derive(Clone, Debug)]
pub struct RuntimeInfo {
    pub executable: PathBuf,
    /// javaw.exe is inspected through its sibling java.exe when available.
    pub probe_executable: PathBuf,
    pub aliases: Vec<PathBuf>,
    pub version: Option<JavaVersion>,
    pub vendor: Option<String>,
    pub architecture: JavaArchitecture,
    pub usable: bool,
    pub sources: Vec<DetectionSource>,
    pub error: Option<String>,
}
#[derive(Debug, PartialEq, Eq)]
pub struct RuntimeProperties {
    pub version: JavaVersion,
    pub vendor: Option<String>,
    pub architecture: JavaArchitecture,
}

pub fn parse_version_output(stdout: &str, stderr: &str) -> Result<RuntimeProperties, String> {
    if stdout.len() > PIPE_LIMIT || stderr.len() > PIPE_LIMIT {
        return Err("Java version output exceeds 64 KiB per stream".into());
    }
    let output = format!("{stderr}\n{stdout}");
    let mut properties = BTreeMap::new();
    for line in output.lines() {
        if let Some((key, value)) = line.trim().split_once('=') {
            let (key, value) = (key.trim(), value.trim());
            if matches!(
                key,
                "java.version"
                    | "java.runtime.version"
                    | "java.specification.version"
                    | "java.vendor"
                    | "os.arch"
                    | "sun.arch.data.model"
            ) {
                if let Some(previous) = properties.insert(key, value) {
                    if previous != value {
                        return Err(format!("Conflicting Java property {key}"));
                    }
                }
            }
        }
    }
    let headline = output.lines().find_map(|line| {
        let line = line.trim();
        let rest = line
            .strip_prefix("openjdk ")
            .or_else(|| line.strip_prefix("java "))?;
        let rest = rest.strip_prefix("version ").unwrap_or(rest);
        rest.split_whitespace().next().map(|s| s.trim_matches('"'))
    });
    let version = parse_java_version(
        properties
            .get("java.version")
            .or_else(|| properties.get("java.runtime.version"))
            .copied()
            .or(headline)
            .ok_or("Output contains no Java version")?,
    )?;
    if let Some(headline) = headline {
        if parse_java_version(headline)?.major != version.major {
            return Err("Java headline and properties disagree on version".into());
        }
    }
    if let Some(spec) = properties.get("java.specification.version") {
        if parse_java_version(spec)?.major != version.major {
            return Err("Java specification and runtime versions disagree".into());
        }
    }
    let architecture = properties
        .get("os.arch")
        .map_or(JavaArchitecture::Unknown, |v| JavaArchitecture::parse(v));
    // A generic '64-Bit Server VM' line does not identify the instruction set.
    if architecture == JavaArchitecture::Unknown {
        return Err("Java output does not identify os.arch".into());
    }
    if let Some(model) = properties.get("sun.arch.data.model") {
        let bits = model.parse::<u8>().map_err(|_| "Invalid Java data model")?;
        if !matches!(bits, 32 | 64) || architecture.bits().is_some_and(|known| known != bits) {
            return Err("Java architecture and data model disagree".into());
        }
    }
    let vendor = properties
        .get("java.vendor")
        .filter(|v| !v.is_empty())
        .map(|v| v.to_string());
    Ok(RuntimeProperties {
        version,
        vendor,
        architecture,
    })
}

#[derive(Clone, Debug)]
pub struct DiscoveryOptions {
    /// Explicit executable paths; missing configured executables remain visible as unusable.
    pub configured_paths: Vec<PathBuf>,
    pub include_system: bool,
}
impl Default for DiscoveryOptions {
    fn default() -> Self {
        Self {
            configured_paths: Vec::new(),
            include_system: true,
        }
    }
}
impl DiscoveryOptions {
    /// Adapt the existing index-based settings without changing that model or UI.
    pub fn from_settings(settings: &[JavaMemorySettings]) -> Result<Self, String> {
        let mut options = Self::default();
        for setting in settings {
            if let Some(path) = setting.selected_executable() {
                options.configured_paths.push(path);
            } else if setting.runtime_index.is_some() {
                return Err("Unknown legacy Java runtime index".into());
            }
        }
        Ok(options)
    }
}
#[derive(Debug)]
pub struct DiscoveryResult {
    pub runtimes: Vec<RuntimeInfo>,
    pub warnings: Vec<String>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiscoveryPhase {
    Enumerating,
    Probing,
    Completed,
    Failed,
    Cancelled,
}
#[derive(Clone, Debug)]
pub struct DiscoveryProgress {
    pub phase: DiscoveryPhase,
    pub candidates_total: usize,
    pub checked: usize,
    pub current: Option<PathBuf>,
}
pub struct JavaTask<T> {
    completed: Option<Receiver<Result<T, String>>>,
    progress: Arc<Mutex<DiscoveryProgress>>,
    cancelled: Arc<AtomicBool>,
}
impl<T> JavaTask<T> {
    pub fn try_complete(&mut self) -> Option<Result<T, String>> {
        let result = match self.completed.as_ref()?.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => {
                Err("Java detection worker stopped unexpectedly".into())
            }
        };
        self.completed = None;
        Some(result)
    }
    pub fn progress(&self) -> DiscoveryProgress {
        self.progress
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}
impl<T> Drop for JavaTask<T> {
    fn drop(&mut self) {
        self.cancel();
    }
}
pub type DiscoveryTask = JavaTask<DiscoveryResult>;
pub type RuntimeTask = JavaTask<RuntimeInfo>;
fn start<T: Send + 'static>(
    work: impl FnOnce(&AtomicBool, &Mutex<DiscoveryProgress>) -> Result<T, String> + Send + 'static,
) -> Result<JavaTask<T>, String> {
    let progress = Arc::new(Mutex::new(DiscoveryProgress {
        phase: DiscoveryPhase::Enumerating,
        candidates_total: 0,
        checked: 0,
        current: None,
    }));
    let cancelled = Arc::new(AtomicBool::new(false));
    let (p, c) = (progress.clone(), cancelled.clone());
    let (sender, completed) = mpsc::channel();
    std::thread::Builder::new()
        .name("chunk-java-detection".into())
        .spawn(move || {
            let result = check_cancel(&c).and_then(|_| work(&c, &p));
            {
                let mut p = p.lock().unwrap_or_else(|e| e.into_inner());
                p.phase = if result.is_ok() {
                    DiscoveryPhase::Completed
                } else if c.load(Ordering::Relaxed) {
                    DiscoveryPhase::Cancelled
                } else {
                    DiscoveryPhase::Failed
                };
                p.current = None;
            }
            if let Err(error) = &result {
                eprintln!("Java detection failed: {error}");
            }
            let _ = sender.send(result);
        })
        .map_err(|e| format!("Could not start Java detection: {e}"))?;
    Ok(JavaTask {
        completed: Some(completed),
        progress,
        cancelled,
    })
}

pub fn discover_runtimes(
    paths: LauncherPaths,
    options: DiscoveryOptions,
) -> Result<DiscoveryTask, String> {
    start(move |cancelled, progress| {
        let mut plan = Plan::new(&paths, options);
        if plan.include_system {
            plan.extend_system(env::consts::OS, &environment());
        }
        discover_with(plan, cancelled, progress, run_java)
    })
}
/// Fresh, asynchronous inspection of one explicit executable (including invalid
/// or missing paths). An unusable RuntimeInfo carries a specific diagnostic.
pub fn runtime_by_path(executable: PathBuf) -> Result<RuntimeTask, String> {
    if executable.as_os_str().is_empty() {
        return Err("Java executable path is empty".into());
    }
    let path = std::path::absolute(executable).map_err(|e| e.to_string())?;
    start(move |cancelled, progress| {
        {
            let mut p = progress.lock().unwrap_or_else(|e| e.into_inner());
            p.phase = DiscoveryPhase::Probing;
            p.candidates_total = 1;
            p.current = Some(path.clone());
        }
        let runtime = inspect(
            Candidate {
                path,
                source: DetectionSource::Explicit,
            },
            cancelled,
            &run_java,
        );
        check_cancel(cancelled)?;
        progress.lock().unwrap_or_else(|e| e.into_inner()).checked = 1;
        Ok(runtime)
    })
}

#[cfg(test)]
pub(super) fn discover_managed_with_output(
    paths: LauncherPaths,
    output: String,
) -> Result<DiscoveryTask, String> {
    start(move |cancelled, progress| {
        discover_with(
            Plan::new(
                &paths,
                DiscoveryOptions {
                    configured_paths: Vec::new(),
                    include_system: false,
                },
            ),
            cancelled,
            progress,
            |_, _| {
                Ok(ProbeOutput {
                    success: true,
                    stdout: Vec::new(),
                    stderr: output.as_bytes().to_vec(),
                })
            },
        )
    })
}

/// Composition hook for managed installation workers, never UI rendering.
pub(super) fn inspect_selected_executable(path: PathBuf, cancelled: &AtomicBool) -> RuntimeInfo {
    inspect(
        Candidate {
            path,
            source: DetectionSource::Explicit,
        },
        cancelled,
        &run_java,
    )
}
pub(super) fn inspect_managed_executable(path: PathBuf, cancelled: &AtomicBool) -> RuntimeInfo {
    inspect(
        Candidate {
            path,
            source: DetectionSource::ChunkManaged,
        },
        cancelled,
        &run_java,
    )
}

#[derive(Clone)]
struct Candidate {
    path: PathBuf,
    source: DetectionSource,
}
struct Root {
    path: PathBuf,
    source: DetectionSource,
    depth: usize,
    child_prefix: Option<&'static str>,
}
struct Plan {
    direct: Vec<Candidate>,
    roots: Vec<Root>,
    include_system: bool,
    windows: bool,
    warnings: Vec<String>,
}
impl Plan {
    fn new(paths: &LauncherPaths, options: DiscoveryOptions) -> Self {
        Self {
            direct: options
                .configured_paths
                .into_iter()
                .map(|path| Candidate {
                    path,
                    source: DetectionSource::Configured,
                })
                .collect(),
            roots: vec![Root {
                path: paths.java(),
                source: DetectionSource::ChunkManaged,
                depth: 4,
                child_prefix: None,
            }],
            include_system: options.include_system,
            windows: cfg!(windows),
            warnings: Vec::new(),
        }
    }
    fn root(&mut self, path: PathBuf, source: DetectionSource, depth: usize) {
        if path.is_absolute() {
            self.roots.push(Root {
                path,
                source,
                depth,
                child_prefix: None,
            });
        }
    }
    fn extend_system(&mut self, os: &str, vars: &BTreeMap<OsString, OsString>) {
        self.windows = os == "windows";
        for name in ["JAVA_HOME", "JDK_HOME", "JRE_HOME"] {
            if let Some(home) = vars.get(std::ffi::OsStr::new(name)) {
                self.root(
                    PathBuf::from(home),
                    DetectionSource::Environment(name.into()),
                    0,
                );
            }
        }
        if let Some(path) = vars.get(std::ffi::OsStr::new("PATH")) {
            for directory in env::split_paths(path).filter(|p| p.is_absolute()) {
                self.direct.push(Candidate {
                    path: directory.join(if self.windows { "java.exe" } else { "java" }),
                    source: DetectionSource::SearchPath,
                });
            }
        }
        match os {
            "windows" => {
                for variable in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
                    if let Some(base) = vars.get(std::ffi::OsStr::new(variable)) {
                        for vendor in [
                            "Java",
                            "Eclipse Adoptium",
                            "Eclipse Foundation",
                            "AdoptOpenJDK",
                            "Microsoft",
                            "Amazon Corretto",
                            "Zulu",
                            "BellSoft",
                            "Semeru",
                            "RedHat",
                            "IBM",
                        ] {
                            self.root(PathBuf::from(base).join(vendor), DetectionSource::System, 2);
                        }
                    }
                }
                if let Some(local) = vars.get(std::ffi::OsStr::new("LOCALAPPDATA")) {
                    for vendor in ["Eclipse Adoptium", "AdoptOpenJDK", "Java", "Microsoft"] {
                        self.root(
                            PathBuf::from(local).join("Programs").join(vendor),
                            DetectionSource::System,
                            2,
                        );
                    }
                }
            }
            "macos" => {
                for root in [
                    "/Library/Java/JavaVirtualMachines",
                    "/System/Library/Java/JavaVirtualMachines",
                ] {
                    self.root(root.into(), DetectionSource::System, 3);
                }
                // Homebrew opt entries are symlinks. Restrict these broad containers
                // to Java formulae, rather than walking every installed package.
                for path in ["/opt/homebrew/opt", "/usr/local/opt"] {
                    let path = PathBuf::from(path);
                    if path.is_absolute() {
                        self.roots.push(Root {
                            path,
                            source: DetectionSource::System,
                            depth: 2,
                            child_prefix: Some("openjdk"),
                        });
                    }
                }
            }
            "linux" => {
                for root in [
                    "/usr/lib/jvm",
                    "/usr/lib64/jvm",
                    "/usr/java",
                    "/opt/java",
                    "/opt/jdk",
                    "/opt/jdks",
                ] {
                    self.root(root.into(), DetectionSource::System, 3);
                }
            }
            _ => {}
        }
        if matches!(os, "linux" | "macos") {
            for path in ["/usr/bin/java", "/bin/java", "/usr/local/bin/java"] {
                self.direct.push(Candidate {
                    path: path.into(),
                    source: DetectionSource::System,
                });
            }
        }
        let home = vars.get(std::ffi::OsStr::new(if self.windows {
            "USERPROFILE"
        } else {
            "HOME"
        }));
        if let Some(home) = home {
            for relative in [
                ".jdks",
                ".sdkman/candidates/java",
                ".asdf/installs/java",
                ".jabba/jdk",
            ] {
                self.root(
                    PathBuf::from(home).join(relative),
                    DetectionSource::System,
                    2,
                );
            }
            if os == "macos" {
                self.root(
                    PathBuf::from(home).join("Library/Java/JavaVirtualMachines"),
                    DetectionSource::System,
                    3,
                );
            }
        }
    }
}
fn environment() -> BTreeMap<OsString, OsString> {
    [
        "JAVA_HOME",
        "JDK_HOME",
        "JRE_HOME",
        "PATH",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
        "LOCALAPPDATA",
        "USERPROFILE",
        "HOME",
    ]
    .into_iter()
    .filter_map(|key| env::var_os(key).map(|value| (key.into(), value)))
    .collect()
}
fn existing(path: &Path, warnings: &mut Vec<String>) -> bool {
    match fs::metadata(path) {
        Ok(m) => m.is_file(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => {
            warnings.push(format!("Could not inspect {}: {e}", path.display()));
            false
        }
    }
}
fn scan_root(
    root: Root,
    windows: bool,
    cancelled: &AtomicBool,
    candidates: &mut Vec<Candidate>,
    warnings: &mut Vec<String>,
    budget: &mut usize,
) -> Result<(), String> {
    let root_path = root.path;
    let mut stack = vec![(root_path.clone(), root.depth)];
    let mut seen = HashSet::new();
    while let Some((directory, depth)) = stack.pop() {
        check_cancel(cancelled)?;
        if *budget == 0 {
            warnings.push("Java directory scan limit reached".into());
            break;
        }
        *budget -= 1;
        let metadata = match fs::metadata(&directory) {
            Ok(m) if m.is_dir() => m,
            Ok(_) => continue,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                warnings.push(format!("Could not inspect {}: {e}", directory.display()));
                continue;
            }
        };
        let _ = metadata;
        let canonical = match fs::canonicalize(&directory) {
            Ok(path) => path,
            Err(e) => {
                warnings.push(format!("Could not resolve {}: {e}", directory.display()));
                continue;
            }
        };
        if !seen.insert(canonical) {
            continue;
        }
        let mut found = false;
        for home in [
            directory.clone(),
            directory.join("Contents/Home"),
            directory.join("jre"),
        ] {
            let executable = home
                .join("bin")
                .join(if windows { "java.exe" } else { "java" });
            if existing(&executable, warnings) {
                candidates.push(Candidate {
                    path: executable,
                    source: root.source.clone(),
                });
                found = true;
            }
        }
        if found || depth == 0 {
            continue;
        }
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(e) => {
                warnings.push(format!("Could not scan {}: {e}", directory.display()));
                continue;
            }
        };
        let mut children = Vec::new();
        for entry in entries {
            check_cancel(cancelled)?;
            match entry {
                Ok(entry) => {
                    // Retired/pending launcher-owned directories are not installed
                    // runtimes and must not be probed while being removed.
                    if root.source == DetectionSource::ChunkManaged
                        && [".remove-", ".install-"]
                            .iter()
                            .any(|prefix| entry.file_name().to_string_lossy().starts_with(prefix))
                    {
                        continue;
                    }
                    if directory == root_path
                        && root.child_prefix.is_some_and(|prefix| {
                            !entry.file_name().to_string_lossy().starts_with(prefix)
                        })
                    {
                        continue;
                    }
                    match entry.file_type() {
                        Ok(kind)
                            if kind.is_dir() || (kind.is_symlink() && entry.path().is_dir()) =>
                        {
                            children.push(entry.path())
                        }
                        Ok(_) => {}
                        Err(e) => warnings.push(format!(
                            "Could not inspect Java directory entry {}: {e}",
                            entry.path().display()
                        )),
                    }
                }
                Err(e) => warnings.push(format!("Could not read a Java directory entry: {e}")),
            }
            if children.len() >= MAX_DIRECTORIES {
                warnings.push(format!(
                    "Java directory entry limit reached at {}",
                    directory.display()
                ));
                break;
            }
        }
        children.sort();
        for child in children.into_iter().rev() {
            stack.push((child, depth - 1));
        }
        if candidates.len() >= MAX_CANDIDATES {
            warnings.push("Java candidate limit reached".into());
            break;
        }
    }
    Ok(())
}
fn discover_with(
    mut plan: Plan,
    cancelled: &AtomicBool,
    progress: &Mutex<DiscoveryProgress>,
    probe: impl Fn(&Path, &AtomicBool) -> Result<ProbeOutput, String>,
) -> Result<DiscoveryResult, String> {
    // Explicit settings are retained even when absent; speculative system paths are not.
    let mut candidates = Vec::new();
    for candidate in plan.direct {
        if candidate.source == DetectionSource::Configured
            || existing(&candidate.path, &mut plan.warnings)
        {
            candidates.push(candidate);
        }
    }
    let mut budget = MAX_DIRECTORIES;
    let mut seen_roots = BTreeSet::new();
    for root in plan.roots {
        if !seen_roots.insert((path_key(&root.path), root.source.clone(), root.child_prefix)) {
            continue;
        }
        scan_root(
            root,
            plan.windows,
            cancelled,
            &mut candidates,
            &mut plan.warnings,
            &mut budget,
        )?;
    }
    if candidates.len() > MAX_CANDIDATES {
        candidates.truncate(MAX_CANDIDATES);
        plan.warnings.push("Java candidate limit reached".into());
    }
    {
        let mut p = progress.lock().unwrap_or_else(|e| e.into_inner());
        p.phase = DiscoveryPhase::Probing;
        p.candidates_total = candidates.len();
    }
    let mut runtimes: Vec<RuntimeInfo> = Vec::new();
    let mut resolved = BTreeMap::new();
    for candidate in candidates {
        check_cancel(cancelled)?;
        let (executable, probe_executable) = resolve_executable(&candidate.path);
        let key = path_key(&probe_executable);
        if let Some(&index) = resolved.get(&key) {
            let runtime: &mut RuntimeInfo = &mut runtimes[index];
            if !runtime.sources.contains(&candidate.source) {
                runtime.sources.push(candidate.source);
            }
            if !runtime.aliases.contains(&candidate.path) {
                runtime.aliases.push(candidate.path);
            }
        } else {
            progress.lock().unwrap_or_else(|e| e.into_inner()).current = Some(executable);
            let runtime = inspect(candidate, cancelled, &probe);
            resolved.insert(key, runtimes.len());
            runtimes.push(runtime);
        }
        progress.lock().unwrap_or_else(|e| e.into_inner()).checked += 1;
    }
    check_cancel(cancelled)?;
    for runtime in &mut runtimes {
        runtime.sources.sort();
        runtime.sources.dedup();
    }
    Ok(DiscoveryResult {
        runtimes,
        warnings: plan.warnings,
    })
}
fn path_key(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(path.as_os_str().to_string_lossy().to_lowercase())
    }
    #[cfg(not(windows))]
    {
        path.to_path_buf()
    }
}
fn resolve_executable(path: &Path) -> (PathBuf, PathBuf) {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let executable = fs::canonicalize(&absolute).unwrap_or(absolute);
    let probe = if executable
        .file_name()
        .is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case("javaw.exe"))
    {
        let sibling = executable.with_file_name("java.exe");
        if sibling.is_file() {
            fs::canonicalize(&sibling).unwrap_or(sibling)
        } else {
            executable.clone()
        }
    } else {
        executable.clone()
    };
    (executable, probe)
}
fn inspect(
    candidate: Candidate,
    cancelled: &AtomicBool,
    probe: &impl Fn(&Path, &AtomicBool) -> Result<ProbeOutput, String>,
) -> RuntimeInfo {
    let (executable, probe_executable) = resolve_executable(&candidate.path);
    let mut runtime = RuntimeInfo {
        executable,
        probe_executable,
        aliases: vec![candidate.path],
        version: None,
        vendor: None,
        architecture: JavaArchitecture::Unknown,
        usable: false,
        sources: vec![candidate.source],
        error: None,
    };
    let result = (|| {
        check_cancel(cancelled)?;
        for path in [&runtime.executable, &runtime.probe_executable] {
            let metadata = fs::metadata(path).map_err(|e| {
                format!(
                    "Java executable is missing or inaccessible ({}): {e}",
                    path.display()
                )
            })?;
            if !metadata.is_file() {
                return Err("Java executable path is not a regular file".into());
            }
        }
        let output = probe(&runtime.probe_executable, cancelled)?;
        if !output.success {
            return Err("Java version probe exited unsuccessfully".into());
        }
        let properties = parse_version_output(
            &String::from_utf8_lossy(&output.stdout),
            &String::from_utf8_lossy(&output.stderr),
        )?;
        runtime.version = Some(properties.version);
        runtime.vendor = properties.vendor;
        runtime.architecture = properties.architecture;
        runtime.usable = true;
        Ok::<_, String>(())
    })();
    if let Err(error) = result {
        eprintln!(
            "Java validation failed for {}: {error}",
            runtime.executable.display()
        );
        runtime.error = Some(error);
    }
    runtime
}

struct ProbeOutput {
    success: bool,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}
struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn read_pipe(mut pipe: impl Read) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    pipe.by_ref()
        .take((PIPE_LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("Could not read Java version output: {e}"))?;
    if bytes.len() > PIPE_LIMIT {
        Err("Java version output exceeds 64 KiB".into())
    } else {
        Ok(bytes)
    }
}
fn run_java(executable: &Path, cancelled: &AtomicBool) -> Result<ProbeOutput, String> {
    let mut command = Command::new(executable);
    command
        .args(["-XshowSettings:properties", "-version"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Version detection must not inherit user-injected agents or VM flags. This
    // changes only the child environment, never Chunk's settings or process env.
    for variable in ["JAVA_TOOL_OPTIONS", "_JAVA_OPTIONS", "JDK_JAVA_OPTIONS"] {
        command.env_remove(variable);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let mut child = ChildGuard(
        command
            .spawn()
            .map_err(|e| format!("Could not execute Java version command: {e}"))?,
    );
    let stdout = child.0.stdout.take().ok_or("Missing Java stdout pipe")?;
    let stderr = child.0.stderr.take().ok_or("Missing Java stderr pipe")?;
    let (sender, receiver) = mpsc::channel();
    for (index, pipe) in [
        (0, Box::new(stdout) as Box<dyn Read + Send>),
        (1, Box::new(stderr) as Box<dyn Read + Send>),
    ] {
        let sender = sender.clone();
        std::thread::Builder::new()
            .name("chunk-java-output".into())
            .spawn(move || {
                let _ = sender.send((index, read_pipe(pipe)));
            })
            .map_err(|e| format!("Could not capture Java output: {e}"))?;
    }
    drop(sender);
    let started = Instant::now();
    let mut status = None;
    let mut finished_at = None;
    let mut outputs = [None, None];
    loop {
        check_cancel(cancelled)?;
        while let Ok((index, result)) = receiver.try_recv() {
            outputs[index] = Some(result?);
        }
        if status.is_none() {
            status = child
                .0
                .try_wait()
                .map_err(|e| format!("Could not inspect Java process: {e}"))?;
            if status.is_some() {
                finished_at = Some(Instant::now());
            }
        }
        if let Some(status) = status {
            if outputs.iter().all(Option::is_some) {
                return Ok(ProbeOutput {
                    success: status.success(),
                    stdout: outputs[0].take().unwrap(),
                    stderr: outputs[1].take().unwrap(),
                });
            }
        }
        if started.elapsed() >= PROBE_TIMEOUT {
            return Err("Java version probe timed out after 10 seconds".into());
        }
        if finished_at.is_some_and(|time| time.elapsed() > Duration::from_secs(1)) {
            return Err("Java exited without closing its version output streams".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
fn check_cancel(cancelled: &AtomicBool) -> Result<(), String> {
    if cancelled.load(Ordering::Relaxed) {
        Err("Java detection cancelled".into())
    } else {
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompatibilityError {
    MissingRequirement,
    InvalidRequirement,
    UnusableRuntime(String),
    EarlyAccessRuntime,
    WrongMajor { required: u32, actual: u32 },
    NoSuitableRuntime { required: u32 },
}
impl std::fmt::Display for CompatibilityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingRequirement => write!(
                f,
                "Minecraft metadata does not declare a Java requirement; compatibility cannot be confirmed"
            ),
            Self::InvalidRequirement => {
                write!(f, "Minecraft metadata declares an invalid Java requirement")
            }
            Self::UnusableRuntime(reason) => write!(f, "Java runtime is unusable: {reason}"),
            Self::EarlyAccessRuntime => write!(
                f,
                "Early-access Java runtimes are not automatically considered compatible"
            ),
            Self::WrongMajor { required, actual } => write!(
                f,
                "Minecraft requires Java {required}; Java {actual} is not accepted by the exact-major compatibility policy"
            ),
            Self::NoSuitableRuntime { required } => write!(
                f,
                "No usable stable Java {required} runtime matches the host architecture"
            ),
        }
    }
}
impl std::error::Error for CompatibilityError {}
pub fn required_java_major(metadata: &MinecraftVersionMetadata) -> Result<u32, CompatibilityError> {
    let requirement = metadata
        .java_version
        .as_ref()
        .ok_or(CompatibilityError::MissingRequirement)?;
    if requirement.major_version == 0 {
        return Err(CompatibilityError::InvalidRequirement);
    }
    Ok(requirement.major_version)
}
/// Compatibility does not alter settings or try to execute a runtime. Successful
/// probing establishes usability; an exact metadata major establishes version fit.
pub fn validate_runtime(
    runtime: &RuntimeInfo,
    metadata: &MinecraftVersionMetadata,
) -> Result<(), CompatibilityError> {
    let required = required_java_major(metadata)?;
    if !runtime.usable {
        return Err(CompatibilityError::UnusableRuntime(
            runtime
                .error
                .clone()
                .unwrap_or_else(|| "version probe failed".into()),
        ));
    }
    let version = runtime
        .version
        .as_ref()
        .ok_or_else(|| CompatibilityError::UnusableRuntime("Java version is unknown".into()))?;
    if runtime.architecture == JavaArchitecture::Unknown {
        return Err(CompatibilityError::UnusableRuntime(
            "Java architecture is unknown".into(),
        ));
    }
    if version.major != required {
        return Err(CompatibilityError::WrongMajor {
            required,
            actual: version.major,
        });
    }
    if version.pre_release {
        return Err(CompatibilityError::EarlyAccessRuntime);
    }
    Ok(())
}
/// Prefer explicitly configured runtimes, then Chunk-managed ones, then system
/// discoveries. Within one priority choose the newest patch of the exact major.
/// Native architecture must match the host; no settings are modified.
pub fn suitable_runtime<'a>(
    runtimes: &'a [RuntimeInfo],
    metadata: &MinecraftVersionMetadata,
) -> Result<&'a RuntimeInfo, CompatibilityError> {
    let required = required_java_major(metadata)?;
    select_for_arch(runtimes, metadata, &JavaArchitecture::host())
        .ok_or(CompatibilityError::NoSuitableRuntime { required })
}
fn select_for_arch<'a>(
    runtimes: &'a [RuntimeInfo],
    metadata: &MinecraftVersionMetadata,
    architecture: &JavaArchitecture,
) -> Option<&'a RuntimeInfo> {
    let priority = |r: &RuntimeInfo| {
        if r.sources.contains(&DetectionSource::Configured) {
            2
        } else if r.sources.contains(&DetectionSource::ChunkManaged) {
            1
        } else {
            0
        }
    };
    runtimes
        .iter()
        .filter(|r| &r.architecture == architecture && validate_runtime(r, metadata).is_ok())
        .max_by(|a, b| {
            priority(a)
                .cmp(&priority(b))
                .then_with(|| {
                    a.version
                        .as_ref()
                        .unwrap()
                        .components
                        .cmp(&b.version.as_ref().unwrap().components)
                })
                .then_with(|| b.executable.cmp(&a.executable))
        })
}

#[cfg(test)]
#[path = "tests/java.rs"]
mod tests;
