use super::super::version_metadata;
use super::*;
use std::{io::Cursor, sync::atomic::AtomicUsize};

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let root = env::temp_dir().join(format!("chunk-java-test-{}", crate::instances::new_id()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
    fn paths(&self) -> LauncherPaths {
        LauncherPaths::at(self.0.join("Chunk"))
    }
    fn file(&self, relative: impl AsRef<Path>) -> PathBuf {
        let path = self.0.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"mock executable; never run as Java").unwrap();
        path
    }
    fn home(&self, relative: impl AsRef<Path>) -> PathBuf {
        self.file(relative.as_ref().join("bin").join(exe_name()))
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let root = fs::canonicalize(&self.0).unwrap();
        let temporary = fs::canonicalize(env::temp_dir()).unwrap();
        assert_eq!(root.parent(), Some(temporary.as_path()));
        assert!(
            root.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("chunk-java-test-")
        );
        fs::remove_dir_all(root).unwrap();
    }
}
fn exe_name() -> &'static str {
    if cfg!(windows) { "java.exe" } else { "java" }
}
fn properties(version: &str, vendor: Option<&str>, arch: &str) -> String {
    format!(
        "Property settings:\n    java.version = {version}\n{}    os.arch = {arch}\n    user.dir = a path with spaces\nopenjdk version \"{version}\" 2024-10-15\nOpenJDK Runtime Environment (build {version}+11)\nOpenJDK 64-Bit Server VM\n",
        vendor.map_or(String::new(), |v| format!("    java.vendor = {v}\n"))
    )
}
fn output(version: &str, arch: &str) -> ProbeOutput {
    ProbeOutput {
        success: true,
        stdout: Vec::new(),
        stderr: properties(version, Some("Eclipse Adoptium"), arch).into_bytes(),
    }
}
fn candidate(path: PathBuf) -> Candidate {
    Candidate {
        path,
        source: DetectionSource::Configured,
    }
}
fn cancelled() -> AtomicBool {
    AtomicBool::new(false)
}
fn progress() -> Mutex<DiscoveryProgress> {
    Mutex::new(DiscoveryProgress {
        phase: DiscoveryPhase::Enumerating,
        candidates_total: 0,
        checked: 0,
        current: None,
    })
}
fn plan(temp: &Temp, paths: Vec<PathBuf>) -> Plan {
    Plan::new(
        &temp.paths(),
        DiscoveryOptions {
            configured_paths: paths,
            include_system: false,
        },
    )
}
fn collect(
    temp: &Temp,
    paths: Vec<PathBuf>,
    probe: impl Fn(&Path, &AtomicBool) -> Result<ProbeOutput, String>,
) -> DiscoveryResult {
    discover_with(plan(temp, paths), &cancelled(), &progress(), probe).unwrap()
}
fn metadata(major: Option<u32>) -> MinecraftVersionMetadata {
    let mut metadata = version_metadata::parse_metadata(
        include_bytes!("../fixtures/version_metadata_modern.json"),
        "1.21.8",
    )
    .unwrap();
    metadata.java_version = major.map(|major_version| version_metadata::JavaVersion {
        component: Some("official-runtime-component".into()),
        major_version,
    });
    metadata
}
fn runtime(temp: &Temp, version: &str, arch: &str) -> RuntimeInfo {
    let path = temp.file(format!("runtime-{version}-{arch}/{}", exe_name()));
    inspect(candidate(path), &cancelled(), &|_, _| {
        Ok(output(version, arch))
    })
}
fn finish<T: Send + 'static>(mut task: JavaTask<T>) -> Result<T, String> {
    let receiver = task.completed.take().unwrap();
    receiver.recv_timeout(Duration::from_secs(5)).unwrap()
}

#[test]
fn parses_legacy_modern_build_and_prerelease_versions() {
    for (raw, major, components, early) in [
        ("1.8.0_412", 8, vec![8, 0, 412], false),
        ("1.8.0_402-b06", 8, vec![8, 0, 402], false),
        ("1.7.0_80", 7, vec![7, 0, 80], false),
        ("17.0.13", 17, vec![17, 0, 13], false),
        ("21.0.5+11-LTS", 21, vec![21, 0, 5], false),
        ("21", 21, vec![21], false),
        ("25-ea+12", 25, vec![25], true),
        ("21.0.5-internal", 21, vec![21, 0, 5], true),
        ("17.0.13-LTS", 17, vec![17, 0, 13], false),
    ] {
        let version = parse_java_version(raw).unwrap();
        assert_eq!(version.major, major);
        assert_eq!(version.components, components);
        assert_eq!(version.pre_release, early);
        assert_eq!(version.raw, raw);
    }
}
#[test]
fn rejects_invalid_versions_without_panicking() {
    for raw in [
        "",
        "unknown",
        "Java 21",
        "v21",
        "0",
        "1.0",
        "1.17.0",
        "21..1",
        "21.a",
        "21_4",
        "1.8.0_bad",
        "21-",
        "21+",
        "999999999999999999999999",
        "21/../java",
    ] {
        assert!(parse_java_version(raw).is_err(), "{raw}");
    }
}
#[test]
fn parses_versions_vendor_and_architecture_from_either_output_stream() {
    for (version, arch, expected) in [
        ("1.8.0_412", "i386", JavaArchitecture::X86),
        ("17.0.13", "amd64", JavaArchitecture::X86_64),
        ("21.0.5", "aarch64", JavaArchitecture::Aarch64),
        ("21.0.5", "armv7l", JavaArchitecture::Arm32),
        (
            "21.0.5",
            "riscv64",
            JavaArchitecture::Other("riscv64".into()),
        ),
    ] {
        let text = properties(version, Some("Amazon.com Inc."), arch);
        for (stdout, stderr) in [(&text[..], ""), ("", &text[..])] {
            let parsed = parse_version_output(stdout, stderr).unwrap();
            assert_eq!(
                parsed.version.major,
                parse_java_version(version).unwrap().major
            );
            assert_eq!(parsed.architecture, expected);
            assert_eq!(parsed.vendor.as_deref(), Some("Amazon.com Inc."));
        }
    }
    assert!(
        parse_version_output("", &properties("21.0.5", None, "arm64"))
            .unwrap()
            .vendor
            .is_none()
    );
}
#[test]
fn supports_unquoted_modern_headlines_but_never_guesses_isa_from_64bit_vm() {
    let parsed = parse_version_output(
        "",
        "openjdk 21.0.5 2024-10-15 LTS\n    os.arch = x86_64\nOpenJDK 64-Bit Server VM",
    )
    .unwrap();
    assert_eq!(parsed.version.major, 21);
    assert!(
        parse_version_output("", "openjdk version \"21\"\nOpenJDK 64-Bit Server VM")
            .unwrap_err()
            .contains("os.arch")
    );
}
#[test]
fn rejects_missing_conflicting_or_invalid_runtime_properties() {
    for text in [
        "unrecognized executable",
        "java.version = nonsense\nos.arch = amd64",
        "java.version = 21\njava.version = 17\nos.arch = amd64",
        "java.version = 21\nos.arch = amd64\nsun.arch.data.model = 32",
        "java.version = 21\njava.specification.version = 17\nos.arch = amd64",
        "java.version = 21\nos.arch = amd64\njava version \"17.0.13\"",
        "java.version = 21\nos.arch = amd64\nsun.arch.data.model = nonsense",
    ] {
        assert!(parse_version_output("", text).is_err(), "{text}");
    }
    let mut text = properties("1.8.0_412", None, "x86");
    text.push_str("java.specification.version = 1.8\nsun.arch.data.model = 32\n");
    assert!(parse_version_output("", &text).is_ok());
}
#[test]
fn valid_missing_invalid_and_inaccessible_executables_have_explicit_usability() {
    let temp = Temp::new();
    let valid = temp.home("valid Java installation");
    let seen = Mutex::new(Vec::new());
    let found = inspect(candidate(valid.clone()), &cancelled(), &|path, _| {
        seen.lock().unwrap().push(path.to_path_buf());
        Ok(output("21.0.5", "amd64"))
    });
    assert!(found.usable);
    assert_eq!(found.version.as_ref().unwrap().major, 21);
    assert_eq!(found.vendor.as_deref(), Some("Eclipse Adoptium"));
    assert_eq!(
        seen.lock().unwrap().as_slice(),
        &[fs::canonicalize(&valid).unwrap()]
    );
    let missing = inspect(
        candidate(temp.0.join("missing-java")),
        &cancelled(),
        &|_, _| panic!("missing executable must not be run"),
    );
    assert!(!missing.usable);
    assert!(missing.error.unwrap().contains("missing or inaccessible"));
    let directory = inspect(candidate(temp.0.clone()), &cancelled(), &|_, _| {
        panic!("directory must not be run")
    });
    assert!(!directory.usable);
    for result in [
        Err("permission denied".to_string()),
        Err("Java version probe timed out after 10 seconds".to_string()),
        Ok(ProbeOutput {
            success: false,
            stdout: Vec::new(),
            stderr: Vec::new(),
        }),
        Ok(ProbeOutput {
            success: true,
            stdout: b"not Java".to_vec(),
            stderr: Vec::new(),
        }),
    ] {
        let result = Mutex::new(Some(result));
        let runtime = inspect(candidate(valid.clone()), &cancelled(), &|_, _| {
            result.lock().unwrap().take().unwrap()
        });
        assert!(!runtime.usable);
        assert!(runtime.error.is_some());
    }
}
#[test]
fn windowless_configured_executable_uses_the_matching_console_probe_and_deduplicates() {
    let temp = Temp::new();
    let java = temp.file("jdk/bin/java.exe");
    let javaw = temp.file("jdk/bin/javaw.exe");
    let calls = AtomicUsize::new(0);
    let result = collect(&temp, vec![javaw.clone(), java.clone()], |path, _| {
        calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(path, fs::canonicalize(&java).unwrap());
        Ok(output("21.0.5", "amd64"))
    });
    assert_eq!(result.runtimes.len(), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let runtime = &result.runtimes[0];
    assert_eq!(runtime.executable, fs::canonicalize(&javaw).unwrap());
    assert_eq!(runtime.probe_executable, fs::canonicalize(java).unwrap());
    assert_eq!(runtime.aliases.len(), 2);
}
#[test]
fn discovers_multiple_chunk_managed_layouts_and_preserves_contents() {
    let temp = Temp::new();
    let managed = temp.paths().java();
    let a = temp.home(
        managed
            .strip_prefix(&temp.0)
            .unwrap()
            .join("java-runtime-gamma/windows-x64/java-runtime-gamma"),
    );
    let b = temp.home(managed.strip_prefix(&temp.0).unwrap().join("temurin-17"));
    let c = temp.home(
        managed
            .strip_prefix(&temp.0)
            .unwrap()
            .join("jdk-8.jdk/Contents/Home"),
    );
    fs::write(managed.join("unrelated.txt"), b"keep me").unwrap();
    let before = fs::read(&a).unwrap();
    let result = collect(&temp, vec![], |path, _| {
        Ok(if path == fs::canonicalize(&a).unwrap() {
            output("21.0.5", "amd64")
        } else if path == fs::canonicalize(&b).unwrap() {
            output("17.0.13", "amd64")
        } else {
            output("1.8.0_412", "amd64")
        })
    });
    assert_eq!(result.runtimes.len(), 3);
    assert!(
        result
            .runtimes
            .iter()
            .all(|r| r.usable && r.sources == [DetectionSource::ChunkManaged])
    );
    assert!(
        result
            .runtimes
            .iter()
            .any(|r| r.executable == fs::canonicalize(&c).unwrap())
    );
    assert_eq!(fs::read(a).unwrap(), before);
    assert_eq!(fs::read(managed.join("unrelated.txt")).unwrap(), b"keep me");
}
#[test]
fn deduplicates_sources_and_keeps_invalid_explicit_settings_in_the_results() {
    let temp = Temp::new();
    let home = temp.paths().java().join("same-runtime");
    let executable = temp.home(home.strip_prefix(&temp.0).unwrap());
    let calls = AtomicUsize::new(0);
    let result = collect(
        &temp,
        vec![
            executable.clone(),
            executable,
            temp.0.join("configured-but-missing"),
        ],
        |_, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(output("21.0.5", "amd64"))
        },
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(result.runtimes.len(), 2);
    let runtime = result.runtimes.iter().find(|r| r.usable).unwrap();
    assert!(runtime.sources.contains(&DetectionSource::Configured));
    assert!(runtime.sources.contains(&DetectionSource::ChunkManaged));
    assert!(
        result
            .runtimes
            .iter()
            .any(|r| !r.usable && r.error.is_some())
    );
}
#[test]
fn system_plans_include_environment_path_vendor_and_user_locations() {
    let temp = Temp::new();
    let home = temp.0.join("home");
    let programs = temp.0.join("Program Files");
    let java_home = temp.0.join("custom jdk");
    let mut vars = BTreeMap::new();
    for (key, value) in [
        ("JAVA_HOME", java_home.clone()),
        ("USERPROFILE", home.clone()),
        ("HOME", home.clone()),
        ("ProgramFiles", programs.clone()),
        ("LOCALAPPDATA", temp.0.join("Local")),
    ] {
        vars.insert(OsString::from(key), value.into_os_string());
    }
    vars.insert(
        "PATH".into(),
        env::join_paths([temp.0.join("bin"), temp.0.join("tools")]).unwrap(),
    );
    for os in ["windows", "linux", "macos"] {
        let mut plan = plan(&temp, vec![]);
        plan.extend_system(os, &vars);
        assert!(
            plan.roots.iter().any(|r| r.path == java_home
                && r.source == DetectionSource::Environment("JAVA_HOME".into()))
        );
        assert!(plan.roots.iter().any(|r| r.path == home.join(".jdks")));
        assert!(
            plan.direct.iter().any(|c| c.path
                == temp
                    .0
                    .join("bin")
                    .join(if os == "windows" { "java.exe" } else { "java" })
                && c.source == DetectionSource::SearchPath)
        );
        if os == "windows" {
            assert!(
                plan.roots
                    .iter()
                    .any(|r| r.path == programs.join("Eclipse Adoptium"))
            );
        }
        if os == "macos" {
            assert!(
                plan.roots
                    .iter()
                    .any(|r| r.path == home.join("Library/Java/JavaVirtualMachines"))
            );
        }
    }
}
#[test]
fn java_home_can_find_a_jdk_outside_standard_system_directories() {
    let temp = Temp::new();
    let path = temp.home("arbitrary location/custom java");
    let root = path.parent().unwrap().parent().unwrap();
    let mut vars = BTreeMap::new();
    vars.insert("JAVA_HOME".into(), root.as_os_str().to_os_string());
    let mut plan = plan(&temp, vec![]);
    plan.extend_system(if cfg!(windows) { "windows" } else { "linux" }, &vars);
    // Keep only the injected environment root so this mocked test never scans the host.
    plan.roots
        .retain(|r| matches!(r.source, DetectionSource::Environment(_)));
    plan.direct.clear();
    let found = discover_with(plan, &cancelled(), &progress(), |_, _| {
        Ok(output("17.0.13", "amd64"))
    })
    .unwrap();
    assert_eq!(found.runtimes.len(), 1);
    assert_eq!(
        found.runtimes[0].executable,
        fs::canonicalize(path).unwrap()
    );
}
#[test]
fn existing_settings_are_adapted_without_modification_or_new_configuration() {
    let settings = vec![
        JavaMemorySettings {
            runtime_index: Some(2),
            executable_path: None,
            memory_mb: 8192,
        },
        JavaMemorySettings::default(),
    ];
    let copy = settings.clone();
    let options = DiscoveryOptions::from_settings(&settings).unwrap();
    assert_eq!(settings, copy);
    assert_eq!(
        options.configured_paths,
        vec![PathBuf::from(crate::java_memory::LEGACY_RUNTIME_PATHS[2])]
    );
    assert!(options.include_system);
    assert!(
        DiscoveryOptions::from_settings(&[JavaMemorySettings {
            runtime_index: Some(usize::MAX),
            executable_path: None,
            memory_mb: 4096
        }])
        .is_err()
    );
}
#[test]
fn exact_metadata_majors_reject_older_and_newer_java_for_8_17_and_21() {
    let temp = Temp::new();
    for required in [8, 17, 21] {
        for actual in [8, 11, 16, 17, 21, 25] {
            let runtime = runtime(&temp, &format!("{actual}.0.1"), "amd64");
            let result = validate_runtime(&runtime, &metadata(Some(required)));
            if actual == required {
                assert!(result.is_ok());
            } else {
                assert_eq!(
                    result,
                    Err(CompatibilityError::WrongMajor { required, actual })
                );
            }
        }
    }
}
#[test]
fn unknown_requirements_prerelease_and_unusable_runtimes_are_not_guessed_compatible() {
    let temp = Temp::new();
    let mut r = runtime(&temp, "21.0.5", "amd64");
    assert_eq!(
        validate_runtime(&r, &metadata(None)),
        Err(CompatibilityError::MissingRequirement)
    );
    assert_eq!(
        required_java_major(&metadata(Some(0))),
        Err(CompatibilityError::InvalidRequirement)
    );
    r.usable = false;
    r.error = Some("permission denied".into());
    assert!(matches!(
        validate_runtime(&r, &metadata(Some(21))),
        Err(CompatibilityError::UnusableRuntime(_))
    ));
    let r = runtime(&temp, "21-ea+12", "amd64");
    assert_eq!(
        validate_runtime(&r, &metadata(Some(21))),
        Err(CompatibilityError::EarlyAccessRuntime)
    );
    let legacy = version_metadata::parse_metadata(
        include_bytes!("../fixtures/version_metadata_legacy.json"),
        "a1.0.0",
    )
    .unwrap();
    assert_eq!(
        required_java_major(&legacy),
        Err(CompatibilityError::MissingRequirement)
    );
}
#[test]
fn selection_filters_versions_architectures_and_unusable_candidates_then_prefers_configured() {
    let temp = Temp::new();
    let mut configured = runtime(&temp, "21.0.1", "amd64");
    configured.sources = vec![DetectionSource::Configured];
    let mut managed = runtime(&temp, "21.0.5", "amd64");
    managed.sources = vec![DetectionSource::ChunkManaged];
    let mut system = runtime(&temp, "21.0.9", "amd64");
    system.sources = vec![DetectionSource::System];
    let wrong_major = runtime(&temp, "25.0.1", "amd64");
    let wrong_arch = runtime(&temp, "21.0.10", "aarch64");
    let runtimes = vec![wrong_major, wrong_arch, system, managed, configured];
    assert_eq!(
        select_for_arch(&runtimes, &metadata(Some(21)), &JavaArchitecture::X86_64)
            .unwrap()
            .version
            .as_ref()
            .unwrap()
            .raw,
        "21.0.1"
    );
    assert_eq!(
        select_for_arch(
            &runtimes[..4],
            &metadata(Some(21)),
            &JavaArchitecture::X86_64
        )
        .unwrap()
        .version
        .as_ref()
        .unwrap()
        .raw,
        "21.0.5"
    );
    assert!(select_for_arch(&runtimes, &metadata(Some(17)), &JavaArchitecture::X86_64).is_none());
    assert!(matches!(
        suitable_runtime(&[], &metadata(Some(21))),
        Err(CompatibilityError::NoSuitableRuntime { required: 21 })
    ));
}
#[test]
fn newest_patch_is_chosen_within_the_same_source_priority() {
    let temp = Temp::new();
    let runtimes = vec![
        runtime(&temp, "17.0.9", "amd64"),
        runtime(&temp, "17.0.13", "amd64"),
        runtime(&temp, "17.0.2", "amd64"),
    ];
    assert_eq!(
        select_for_arch(&runtimes, &metadata(Some(17)), &JavaArchitecture::X86_64)
            .unwrap()
            .version
            .as_ref()
            .unwrap()
            .raw,
        "17.0.13"
    );
}
#[test]
fn asynchronous_discovery_keeps_the_caller_responsive_and_supports_cancellation() {
    let temp = Temp::new();
    let executable = temp.home("async jdk");
    let plan = plan(&temp, vec![executable]);
    let (entered, waiting) = mpsc::channel();
    let (release, receiver) = mpsc::channel();
    let mut task = start(move |cancelled, progress| {
        discover_with(plan, cancelled, progress, |_, cancelled| {
            entered.send(()).unwrap();
            receiver.recv_timeout(Duration::from_secs(5)).unwrap();
            check_cancel(cancelled)?;
            Ok(output("21.0.5", "amd64"))
        })
    })
    .unwrap();
    waiting.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(task.try_complete().is_none());
    let p = task.progress();
    assert_eq!(p.phase, DiscoveryPhase::Probing);
    assert_eq!(p.candidates_total, 1);
    assert!(p.current.is_some());
    task.cancel();
    release.send(()).unwrap();
    assert!(finish(task).unwrap_err().contains("cancelled"));
}
#[test]
fn empty_managed_discovery_does_not_create_directories_or_change_settings() {
    let temp = Temp::new();
    let paths = temp.paths();
    let result = finish(
        discover_runtimes(
            paths.clone(),
            DiscoveryOptions {
                configured_paths: vec![],
                include_system: false,
            },
        )
        .unwrap(),
    )
    .unwrap();
    assert!(result.runtimes.is_empty());
    assert!(!paths.application_data().exists());
}
#[test]
fn public_path_lookup_returns_missing_and_non_executable_files_as_unusable() {
    let temp = Temp::new();
    assert!(runtime_by_path(PathBuf::new()).is_err());
    let runtime = finish(runtime_by_path(temp.0.join("missing executable")).unwrap()).unwrap();
    assert!(!runtime.usable);
    assert!(runtime.sources.contains(&DetectionSource::Explicit));
    let invalid = temp.file("invalid executable");
    let runtime = finish(runtime_by_path(invalid).unwrap()).unwrap();
    assert!(!runtime.usable);
    assert!(runtime.error.unwrap().contains("Could not execute"));
}
#[test]
fn version_output_is_bounded_and_pipe_errors_are_reported() {
    assert!(
        read_pipe(Cursor::new(vec![b'x'; PIPE_LIMIT + 1]))
            .unwrap_err()
            .contains("64 KiB")
    );
    assert!(parse_version_output(&"x".repeat(PIPE_LIMIT + 1), "").is_err());
    struct Broken;
    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("broken output"))
        }
    }
    assert!(read_pipe(Broken).unwrap_err().contains("broken output"));
}
#[cfg(unix)]
#[test]
fn system_executable_symlinks_resolve_and_deduplicate_without_recursing_links() {
    use std::os::unix::fs::symlink;
    let temp = Temp::new();
    let original = temp.home("jdk");
    let alias = temp.0.join("java-alias");
    symlink(&original, &alias).unwrap();
    let calls = AtomicUsize::new(0);
    let result = collect(&temp, vec![original, alias], |_, _| {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(output("21.0.5", "amd64"))
    });
    assert_eq!(result.runtimes.len(), 1);
    assert_eq!(result.runtimes[0].aliases.len(), 2);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn filtered_formula_roots_only_probe_java_installations() {
    let temp = Temp::new();
    let java = temp.home("brew-opt/openjdk@21");
    temp.home("brew-opt/not-java");
    let mut plan = plan(&temp, vec![]);
    plan.roots = vec![Root {
        path: temp.0.join("brew-opt"),
        source: DetectionSource::System,
        depth: 3,
        child_prefix: Some("openjdk"),
    }];
    let found = discover_with(plan, &cancelled(), &progress(), |path, _| {
        assert_eq!(path, fs::canonicalize(&java).unwrap());
        Ok(output("21.0.5", "amd64"))
    })
    .unwrap();
    assert_eq!(found.runtimes.len(), 1);
    assert_eq!(found.runtimes[0].sources, vec![DetectionSource::System]);
}
#[test]
fn directory_budget_and_depth_bound_scanning() {
    let temp = Temp::new();
    temp.home("container/one/two/three");
    let mut candidates = Vec::new();
    let mut warnings = Vec::new();
    let mut budget = 1;
    scan_root(
        Root {
            path: temp.0.join("container"),
            source: DetectionSource::System,
            depth: 9,
            child_prefix: None,
        },
        cfg!(windows),
        &cancelled(),
        &mut candidates,
        &mut warnings,
        &mut budget,
    )
    .unwrap();
    assert!(candidates.is_empty());
    assert!(warnings.iter().any(|s| s.contains("limit")));
    let mut budget = MAX_DIRECTORIES;
    scan_root(
        Root {
            path: temp.0.join("container"),
            source: DetectionSource::System,
            depth: 1,
            child_prefix: None,
        },
        cfg!(windows),
        &cancelled(),
        &mut candidates,
        &mut warnings,
        &mut budget,
    )
    .unwrap();
    assert!(candidates.is_empty());
}
#[test]
fn malformed_build_suffixes_are_rejected() {
    for raw in ["21++12", "21+abc", "21+12-", "21+1.2", "21-ea+"] {
        assert!(parse_java_version(raw).is_err(), "{raw}");
    }
}
#[cfg(unix)]
#[test]
fn formula_symlinks_are_followed_and_directory_cycles_are_bounded() {
    use std::os::unix::fs::symlink;
    let temp = Temp::new();
    let executable = temp.home("Cellar/openjdk/21/libexec/openjdk.jdk/Contents/Home");
    fs::create_dir(temp.0.join("opt")).unwrap();
    symlink(
        temp.0.join("Cellar/openjdk/21/libexec/openjdk.jdk"),
        temp.0.join("opt/openjdk@21"),
    )
    .unwrap();
    let mut plan = plan(&temp, vec![]);
    plan.roots = vec![Root {
        path: temp.0.join("opt"),
        source: DetectionSource::System,
        depth: 3,
        child_prefix: Some("openjdk"),
    }];
    let result = discover_with(plan, &cancelled(), &progress(), |path, _| {
        assert_eq!(path, fs::canonicalize(&executable).unwrap());
        Ok(output("21.0.5", "aarch64"))
    })
    .unwrap();
    assert_eq!(result.runtimes.len(), 1);
    fs::create_dir_all(temp.0.join("cycle/child")).unwrap();
    symlink(temp.0.join("cycle"), temp.0.join("cycle/child/back")).unwrap();
    let mut budget = 10;
    scan_root(
        Root {
            path: temp.0.join("cycle"),
            source: DetectionSource::System,
            depth: 9,
            child_prefix: None,
        },
        false,
        &cancelled(),
        &mut Vec::new(),
        &mut Vec::new(),
        &mut budget,
    )
    .unwrap();
    assert!(budget > 0);
}
