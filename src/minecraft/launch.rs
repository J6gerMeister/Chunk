//! Offline launch preparation. Disk validation and Java probing run on a worker;
//! this module never downloads components or executes Minecraft.
use super::{
    assets, download,
    installer::{self, InstallationState},
    java,
    libraries::{self, Platform},
    natives,
    version_metadata::{self, Argument, ArgumentValue, Download, MinecraftVersionMetadata},
};
use crate::{
    instances::Instance,
    java_memory::{MAX_MEMORY_MB, MIN_MEMORY_MB},
    storage::{
        instances::load_instance,
        paths::{LauncherPaths, require_directory},
    },
};
use std::{
    collections::{BTreeMap, HashSet},
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::AtomicBool,
        mpsc::{self, Receiver, TryRecvError},
    },
};

/// Authentication fields deliberately contain offline placeholders. This is not
/// an authenticated session. UI launches always supply a verified account session.
#[derive(Clone)]
pub struct LaunchOptions {
    pub player_name: String,
    pub uuid: String,
    pub access_token: String,
    pub client_id: String,
    pub xuid: String,
    pub user_properties: String,
    pub user_type: String,
    pub resolution: Option<(u32, u32)>,
    /// Existing instance allocation supplies Xmx; no settings/UI migration needed.
    pub minimum_memory_mb: u32,
}
impl Default for LaunchOptions {
    fn default() -> Self {
        Self {
            player_name: "Player".into(),
            uuid: "00000000000000000000000000000000".into(),
            access_token: "0".into(),
            client_id: "0".into(),
            xuid: "0".into(),
            user_properties: "{}".into(),
            user_type: "legacy".into(),
            resolution: None,
            minimum_memory_mb: MIN_MEMORY_MB,
        }
    }
}

#[derive(Clone)]
pub struct LaunchConfiguration {
    pub instance_id: String,
    pub version_id: String,
    pub java_executable: PathBuf,
    pub working_directory: PathBuf,
    pub native_directory: PathBuf,
    pub jvm_arguments: Vec<OsString>,
    /// Metadata order, followed by the client JAR. Native-only archives excluded.
    pub classpath_entries: Vec<PathBuf>,
    pub classpath: OsString,
    pub main_class: String,
    pub game_arguments: Vec<OsString>,
    /// Pass directly to Command::args, never through a shell or another tokenizer.
    pub arguments: Vec<OsString>,
    pub warnings: Vec<String>,
}

// Launch argument vectors can contain bearer tokens, including legacy sessions.
// Debug formatting must never expose them, even before a process is started.
impl std::fmt::Debug for LaunchOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LaunchOptions")
            .field("player_name", &self.player_name)
            .field("uuid", &self.uuid)
            .field("authentication", &"[REDACTED]")
            .finish()
    }
}
impl std::fmt::Debug for LaunchConfiguration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LaunchConfiguration")
            .field("instance_id", &self.instance_id)
            .field("version_id", &self.version_id)
            .field("arguments", &"[REDACTED]")
            .finish()
    }
}

impl LaunchConfiguration {
    /// Structural check for the process boundary. Installation and Java compatibility
    /// validation remain in preparation; callers must pass its completed result.
    pub(super) fn validate_command(&self) -> Result<(), String> {
        if self.instance_id.trim().is_empty()
            || self.version_id.trim().is_empty()
            || self.instance_id.contains('\0')
            || self.version_id.contains('\0')
        {
            return Err("Launch configuration has no valid instance/version identity".into());
        }
        if !self.java_executable.is_absolute() || !self.working_directory.is_absolute() {
            return Err("Launch executable and working directory must be absolute paths".into());
        }
        #[cfg(windows)]
        if !self
            .java_executable
            .extension()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("exe"))
        {
            // Rust can implicitly use cmd.exe for .bat/.cmd files. Java must be
            // an executable, never a batch script, at this process boundary.
            return Err("Java executable must be an .exe file, not a shell script".into());
        }
        if self.main_class.is_empty()
            || self.main_class.starts_with(['-', '@'])
            || self.main_class.chars().any(char::is_whitespace)
        {
            return Err("Launch configuration has an invalid main class".into());
        }
        let main = OsString::from(&self.main_class);
        if !self.arguments.iter().eq(self
            .jvm_arguments
            .iter()
            .chain(std::iter::once(&main))
            .chain(self.game_arguments.iter()))
        {
            return Err(
                "Launch arguments do not match the prepared JVM/main/game arguments".into(),
            );
        }
        if self
            .arguments
            .iter()
            .any(|a| a.as_encoded_bytes().contains(&0))
        {
            return Err("Launch arguments contain a NUL character".into());
        }
        Ok(())
    }
}

pub struct LaunchTask {
    completed: Receiver<Result<LaunchConfiguration, String>>,
    consumed: bool,
}
impl LaunchTask {
    pub fn try_complete(&mut self) -> Option<Result<LaunchConfiguration, String>> {
        if self.consumed {
            return None;
        }
        let result = match self.completed.try_recv() {
            Ok(value) => value,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err("Launch preparation worker stopped".into()),
        };
        self.consumed = true;
        Some(result)
    }
}

/// Returns immediately. Uses installed/cached metadata only, and freshly probes
/// the explicitly selected Java executable through the existing Java service.
pub fn prepare_launch(
    paths: LauncherPaths,
    instance_id: String,
    options: LaunchOptions,
) -> Result<LaunchTask, String> {
    start_with(move || {
        let instance = load_instance(&paths, &instance_id)?;
        if !instance.loader.eq_ignore_ascii_case("vanilla") {
            return Err("Launch preparation currently supports Vanilla instances only".into());
        }
        let metadata = version_metadata::load_cached_metadata(&paths, &instance.minecraft)?;
        let executable = instance
            .java_settings
            .selected_executable()
            .ok_or("No Java executable is selected for this instance")?;
        let runtime = java::inspect_selected_executable(executable, &AtomicBool::new(false));
        build(
            &paths,
            &instance,
            &metadata,
            &runtime,
            Platform::host()?,
            &options,
        )
    })
}
fn start_with(
    work: impl FnOnce() -> Result<LaunchConfiguration, String> + Send + 'static,
) -> Result<LaunchTask, String> {
    let (sender, completed) = mpsc::channel();
    std::thread::Builder::new()
        .name("chunk-launch-prepare".into())
        .spawn(move || {
            let _ = sender.send(work());
        })
        .map_err(|e| format!("Could not start launch preparation: {e}"))?;
    Ok(LaunchTask {
        completed,
        consumed: false,
    })
}

// Worker-only builder, with an inspected runtime/platform supplied for offline tests.
fn build(
    paths: &LauncherPaths,
    instance: &Instance,
    metadata: &MinecraftVersionMetadata,
    runtime: &java::RuntimeInfo,
    mut platform: Platform,
    options: &LaunchOptions,
) -> Result<LaunchConfiguration, String> {
    let _active = download::ActiveDownload::acquire(&paths.instance(&instance.id)?.root)?;
    let saved = load_instance(paths, &instance.id)?;
    if &saved != instance {
        return Err("Instance settings changed during launch preparation; retry".into());
    }
    if !instance.loader.eq_ignore_ascii_case("vanilla") {
        return Err("Launch preparation currently supports Vanilla instances only".into());
    }
    metadata.validate(&instance.minecraft)?;
    if metadata.jar.as_ref().is_some_and(|id| id != &metadata.id) {
        return Err("Inherited client JAR metadata is not supported".into());
    }
    if !metadata.main_class.split('.').all(|part| {
        part.chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '$')
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
    }) {
        return Err("Invalid Minecraft main class".into());
    }
    let selected = instance
        .java_settings
        .selected_executable()
        .ok_or("No Java runtime selected")?;
    if fs::canonicalize(&selected)
        .map_err(|e| format!("Selected Java runtime is unavailable: {e}"))?
        != fs::canonicalize(&runtime.executable)
            .map_err(|e| format!("Java runtime is unavailable: {e}"))?
    {
        return Err("Inspected Java runtime does not match the instance selection".into());
    }
    if !fs::metadata(&selected)
        .map_err(|e| e.to_string())?
        .is_file()
    {
        return Err("Selected Java executable is not a file".into());
    }
    java::validate_runtime(runtime, metadata).map_err(|e| format!("Java compatibility: {e}"))?;
    if runtime.architecture != java::JavaArchitecture::parse(&platform.arch) {
        return Err("Java architecture does not match the target platform".into());
    }
    let max = instance.java_settings.memory_mb;
    let min = options.minimum_memory_mb;
    if min < MIN_MEMORY_MB || max > MAX_MEMORY_MB || min > max {
        return Err(format!(
            "Invalid memory allocation: minimum {min} MB, maximum {max} MB"
        ));
    }
    if options.resolution.is_some_and(|(w, h)| w == 0 || h == 0) {
        return Err("Resolution dimensions must be positive".into());
    }
    if !serde_json::from_str::<serde_json::Value>(&options.user_properties)
        .is_ok_and(|value| value.is_object())
    {
        return Err("User properties must be a JSON object".into());
    }
    // Features are explicit, rather than inheriting arbitrary library feature flags.
    platform.features.clear();
    platform
        .features
        .insert("has_custom_resolution".into(), options.resolution.is_some());
    let record = installer::load_installation_record(paths, &instance.id, &metadata.id)?
        .ok_or("Minecraft installation is incomplete: no completion record")?;
    if record.state != InstallationState::Completed {
        return Err(format!(
            "Minecraft installation is incomplete: {:?}",
            record.state
        ));
    }
    let game = paths.instance(&instance.id)?.minecraft;
    checked_directory(paths.application_data(), &game)?;
    let native = record
        .native_directory
        .ok_or("Native extraction is unavailable")?;
    let native_root = paths.native_directory(
        &instance.id,
        &metadata.id,
        &format!(
            "{}-{}",
            platform.os,
            libraries::normalize_arch(&platform.arch)
        ),
    )?;
    if native.parent() != Some(native_root.as_path())
        || !native
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.len() == 40 && n.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(
            "Native extraction does not belong to this instance, version and platform".into(),
        );
    }
    checked_directory(paths.application_data(), &native)?;
    for native in natives::required_natives(paths, metadata, &platform)? {
        verify_file(
            paths,
            &paths.library_file(&native.library.relative_path)?,
            Some(&native.library.download),
        )?;
    }
    natives::validate_installed_extraction(
        paths,
        metadata,
        &platform,
        &native,
        &AtomicBool::new(false),
    )
    .map_err(|e| format!("Native extraction is unavailable or invalid: {e}"))?;

    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    for library in libraries::required_artifacts(paths, metadata, &platform)? {
        let file = paths.library_file(&library.relative_path)?;
        verify_file(paths, &file, Some(&library.download))?;
        if seen.insert(file.clone()) {
            entries.push(file);
        }
    }
    let client = paths.client_jar(&instance.id, &metadata.id)?.jar;
    let client_download = metadata
        .downloads
        .as_ref()
        .and_then(|d| d.client.as_ref())
        .ok_or("Version metadata has no client download information")?;
    verify_file(paths, &client, Some(client_download))?;
    if seen.insert(client.clone()) {
        entries.push(client);
    }
    let separator = match platform.os.as_str() {
        "windows" => ";",
        "linux" | "osx" => ":",
        _ => return Err("Unsupported launch platform".into()),
    };
    let classpath = join_classpath(&entries, separator)?;

    let index_descriptor = metadata
        .asset_index
        .as_ref()
        .ok_or("Version metadata has no asset index descriptor")?;
    let index = assets::load_cached_index(paths, index_descriptor)?;
    let mut verified = HashSet::new();
    for (name, object) in &index.objects {
        let descriptor = Download {
            url: assets::object_url(&object.hash)?,
            sha1: Some(object.hash.clone()),
            size: object.size,
            path: None,
        };
        if verified.insert(object.hash.to_ascii_lowercase()) {
            verify_file(paths, &paths.asset_object(&object.hash)?, Some(&descriptor))?;
        }
        if index.virtual_assets {
            verify_file(
                paths,
                &paths.asset_virtual_file(&index_descriptor.id, name)?,
                Some(&descriptor),
            )?;
        }
        if index.map_to_resources {
            verify_file(
                paths,
                &paths.asset_resources_file(&instance.id, name)?,
                Some(&descriptor),
            )?;
        }
    }
    let game_assets = if index.virtual_assets {
        paths.asset_virtual(&index_descriptor.id)?
    } else {
        paths.assets()
    };
    checked_directory(paths.application_data(), &game_assets)?;
    let version_type = serde_json::to_value(metadata.version_type).map_err(|e| e.to_string())?;
    let mut values: BTreeMap<&str, OsString> = BTreeMap::from([
        ("auth_player_name", options.player_name.clone().into()),
        ("auth_uuid", options.uuid.clone().into()),
        ("auth_access_token", options.access_token.clone().into()),
        (
            "auth_session",
            format!("token:{}:{}", options.access_token, options.uuid).into(),
        ),
        ("clientid", options.client_id.clone().into()),
        ("client_id", options.client_id.clone().into()),
        ("auth_xuid", options.xuid.clone().into()),
        ("user_type", options.user_type.clone().into()),
        ("user_properties", options.user_properties.clone().into()),
        ("version_name", metadata.id.clone().into()),
        (
            "version_type",
            version_type.as_str().ok_or("Invalid version type")?.into(),
        ),
        ("game_directory", game.clone().into_os_string()),
        ("assets_root", paths.assets().into_os_string()),
        ("game_assets", game_assets.into_os_string()),
        ("assets_index_name", index_descriptor.id.clone().into()),
        ("natives_directory", native.clone().into_os_string()),
        ("classpath", classpath.clone()),
        ("classpath_separator", separator.into()),
        ("library_directory", paths.libraries().into_os_string()),
        ("launcher_name", "Chunk".into()),
        ("launcher_version", env!("CARGO_PKG_VERSION").into()),
    ]);
    if let Some((width, height)) = options.resolution {
        values.insert("resolution_width", width.to_string().into());
        values.insert("resolution_height", height.to_string().into());
    }
    let (jvm, game_templates) = if let Some(arguments) = &metadata.arguments {
        (
            applicable(&arguments.jvm, &platform)?,
            applicable(&arguments.game, &platform)?,
        )
    } else {
        (
            Vec::new(),
            tokenize(
                metadata
                    .minecraft_arguments
                    .as_deref()
                    .ok_or("Missing Minecraft game arguments")?,
            )?,
        )
    };
    validate_jvm_tokens(&jvm)?;
    if game_templates.is_empty() {
        return Err("Minecraft game arguments are empty".into());
    }
    let mut jvm_arguments = vec![
        OsString::from(format!("-Xms{min}M")),
        OsString::from(format!("-Xmx{max}M")),
    ];
    let mut has_classpath = false;
    let mut has_natives = false;
    let mut position = 0;
    while position < jvm.len() {
        let template = &jvm[position];
        if matches!(template.as_str(), "-cp" | "-classpath" | "--class-path") {
            if has_classpath || jvm.get(position + 1).map(String::as_str) != Some("${classpath}") {
                return Err("Metadata has an invalid or duplicate classpath argument".into());
            }
            jvm_arguments.extend([template.into(), classpath.clone()]);
            has_classpath = true;
            position += 2;
            continue;
        }
        if template.starts_with("-Djava.library.path=") {
            if has_natives || template != "-Djava.library.path=${natives_directory}" {
                return Err("Metadata has an invalid native library path argument".into());
            }
            has_natives = true;
        } else {
            validate_extra_jvm(template)?;
        }
        jvm_arguments.push(substitute(template, &values)?);
        position += 1;
    }
    if !has_natives {
        let mut arg = OsString::from("-Djava.library.path=");
        arg.push(&native);
        jvm_arguments.push(arg);
    }
    let configured = instance.jvm_arguments.trim();
    if !configured.is_empty() && configured != "<none>" {
        let configured = tokenize(configured)?;
        for arg in &configured {
            validate_extra_jvm(arg)?;
        }
        validate_jvm_tokens(&configured)?;
        for arg in configured {
            // User JVM arguments are literal; official placeholder expansion is metadata-only.
            jvm_arguments.push(arg.into());
        }
    }
    let mut warnings = Vec::new();
    if let Some(logging) = metadata.logging.as_ref().and_then(|l| l.client.as_ref()) {
        if let Some(file) = &logging.file {
            let path = paths.logging_config(&file.id)?;
            if fs::symlink_metadata(&path).is_ok() {
                verify_file(paths, &path, Some(&file.download))?;
                values.insert("path", path.into_os_string());
                validate_jvm_tokens(std::slice::from_ref(&logging.argument))?;
                validate_extra_jvm(&logging.argument)?;
                jvm_arguments.push(substitute(&logging.argument, &values)?);
                values.remove("path");
            } else {
                // The installer does not download optional logging configurations.
                warnings.push("Optional logging configuration is absent; Minecraft will use its default logging configuration".into());
            }
        }
    }
    if !has_classpath {
        jvm_arguments.extend([OsString::from("-cp"), classpath.clone()]);
    }
    let game_arguments = game_templates
        .iter()
        .map(|a| substitute(a, &values))
        .collect::<Result<Vec<_>, _>>()?;
    let mut arguments = jvm_arguments.clone();
    arguments.push(metadata.main_class.clone().into());
    arguments.extend(game_arguments.clone());
    if arguments.iter().any(|a| a.as_encoded_bytes().contains(&0)) {
        return Err("Launch arguments contain a NUL character".into());
    }
    // A concurrent settings edit must not produce a command for obsolete settings.
    if load_instance(paths, &instance.id)? != *instance {
        return Err("Instance settings changed during launch preparation; retry".into());
    }
    Ok(LaunchConfiguration {
        instance_id: instance.id.clone(),
        version_id: metadata.id.clone(),
        java_executable: runtime.executable.clone(),
        working_directory: game,
        native_directory: native,
        jvm_arguments,
        classpath_entries: entries,
        classpath,
        main_class: metadata.main_class.clone(),
        game_arguments,
        arguments,
        warnings,
    })
}

fn join_classpath(entries: &[PathBuf], separator: &str) -> Result<OsString, String> {
    let mut result = OsString::new();
    for (index, entry) in entries.iter().enumerate() {
        if entry
            .as_os_str()
            .as_encoded_bytes()
            .contains(&separator.as_bytes()[0])
        {
            return Err("Classpath entry contains the platform classpath separator".into());
        }
        if index > 0 {
            result.push(separator);
        }
        result.push(entry);
    }
    Ok(result)
}

fn applicable(arguments: &[Argument], platform: &Platform) -> Result<Vec<String>, String> {
    let mut result = Vec::new();
    for arg in arguments {
        match arg {
            Argument::Plain(value) => result.push(value.clone()),
            Argument::Conditional { rules, value }
                if libraries::rules_allow(Some(rules), platform)? =>
            {
                match value {
                    ArgumentValue::Single(s) => result.push(s.clone()),
                    ArgumentValue::Multiple(v) => result.extend(v.clone()),
                }
            }
            _ => (),
        }
    }
    Ok(result)
}
fn substitute(template: &str, values: &BTreeMap<&str, OsString>) -> Result<OsString, String> {
    let mut remaining = template;
    let mut result = OsString::new();
    while let Some(start) = remaining.find("${") {
        result.push(&remaining[..start]);
        remaining = &remaining[start + 2..];
        let end = remaining
            .find('}')
            .ok_or("Unclosed metadata argument placeholder")?;
        let name = &remaining[..end];
        result.push(values.get(name).ok_or_else(|| {
            format!("Unsupported or unavailable Minecraft argument placeholder: {name}")
        })?);
        remaining = &remaining[end + 1..];
    }
    result.push(remaining);
    Ok(result)
}
fn validate_extra_jvm(arg: &str) -> Result<(), String> {
    if arg.starts_with("-Xms")
        || arg.starts_with("-Xmx")
        || arg.starts_with("-XX:InitialHeapSize")
        || arg.starts_with("-XX:MaxHeapSize")
        || arg.starts_with("-Djava.library.path")
        || arg.starts_with("-Djava.class.path")
        || arg.starts_with("--class-path")
        || arg.starts_with("--module=")
        || matches!(
            arg,
            "-cp"
                | "-classpath"
                | "-jar"
                | "-m"
                | "--module"
                | "--"
                | "-version"
                | "--version"
                | "--help"
                | "-help"
                | "-?"
                | "--list-modules"
                | "--describe-module"
                | "-d"
                | "--dry-run"
        )
        || arg.starts_with('@')
    {
        return Err(format!(
            "JVM argument conflicts with structured launch configuration: {arg}"
        ));
    }
    Ok(())
}

// JVM options with a separate operand must retain that operand as one argument.
// A stray non-option would become Java's main class before Minecraft's main class.
fn validate_jvm_tokens(arguments: &[String]) -> Result<(), String> {
    let mut operand = false;
    for arg in arguments {
        if operand {
            if arg.is_empty() || arg.starts_with('-') || arg.starts_with('@') {
                return Err("JVM option is missing its operand".into());
            }
            operand = false;
            continue;
        }
        if !arg.starts_with('-') && !arg.starts_with('@') {
            return Err(format!("Unexpected non-option JVM argument: {arg}"));
        }
        operand = matches!(
            arg.as_str(),
            "-cp"
                | "-classpath"
                | "--class-path"
                | "-p"
                | "--module-path"
                | "--upgrade-module-path"
                | "--add-modules"
                | "--limit-modules"
                | "--add-reads"
                | "--add-exports"
                | "--add-opens"
                | "--patch-module"
                | "--enable-native-access"
        );
    }
    if operand {
        return Err("JVM option is missing its operand".into());
    }
    Ok(())
}

/// Quote grouping only: no shell, environment expansion, globbing or command substitution.
fn tokenize(input: &str) -> Result<Vec<String>, String> {
    let mut result = Vec::new();
    let mut value = String::new();
    let mut quote = None;
    let mut started = false;
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' | '"' if quote.is_none() => {
                quote = Some(c);
                started = true;
            }
            '\'' | '"' if quote == Some(c) => quote = None,
            '\\' if quote != Some('\'')
                && chars.peek().is_some_and(|next| {
                    *next == '\\'
                        || *next == '"'
                        || *next == '\''
                        || (quote.is_none() && next.is_whitespace())
                }) =>
            {
                value.push(chars.next().unwrap());
                started = true;
            }
            c if c.is_whitespace() && quote.is_none() => {
                if started {
                    result.push(std::mem::take(&mut value));
                    started = false;
                }
            }
            _ => {
                value.push(c);
                started = true;
            }
        }
    }
    if quote.is_some() {
        return Err("Unclosed quote in configured or legacy arguments".into());
    }
    if started {
        result.push(value);
    }
    Ok(result)
}

fn checked_directory(root: &Path, path: &Path) -> Result<(), String> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| "Installation path escapes Chunk storage")?;
    require_directory(root).map_err(|e| e.to_string())?;
    let mut current = root.to_path_buf();
    for part in relative.components() {
        if !matches!(part, std::path::Component::Normal(_)) {
            return Err("Unsafe installation path".into());
        }
        current.push(part);
        require_directory(&current).map_err(|e| {
            format!(
                "Required directory {} is unavailable: {e}",
                current.display()
            )
        })?;
    }
    Ok(())
}
fn verify_file(
    paths: &LauncherPaths,
    file: &Path,
    descriptor: Option<&Download>,
) -> Result<(), String> {
    checked_directory(
        paths.application_data(),
        file.parent().ok_or("Required file has no parent")?,
    )?;
    let attributes = fs::symlink_metadata(file)
        .map_err(|e| format!("Required file {} is unavailable: {e}", file.display()))?;
    if !attributes.is_file() || attributes.file_type().is_symlink() {
        return Err(format!(
            "Required file is not a regular file: {}",
            file.display()
        ));
    }
    if let Some(descriptor) = descriptor {
        if descriptor.size.is_some_and(|size| size != attributes.len()) {
            return Err(format!(
                "Required file has incorrect size: {}",
                file.display()
            ));
        }
        if let Some(hash) = &descriptor.sha1 {
            let (actual, _) = download::hash_file(file, &AtomicBool::new(false))?;
            if actual != download::expected_hash(hash)? {
                return Err(format!(
                    "Required file failed SHA-1 verification: {}",
                    file.display()
                ));
            }
        } else if attributes.len() == 0 {
            return Err(format!("Required file is empty: {}", file.display()));
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "tests/launch.rs"]
mod tests;
