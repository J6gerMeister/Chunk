use super::*;
use serde_json::json;
use std::{
    io::{self, Cursor, Write},
    sync::atomic::AtomicUsize,
    time::Duration,
};
use zip::{ZipWriter, write::SimpleFileOptions};

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "chunk-java-install-test-{}",
            crate::instances::new_id()
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
    fn paths(&self) -> LauncherPaths {
        LauncherPaths::at(self.0.join("Chunk"))
    }
    fn clean(&self) {
        fn walk(root: &Path) {
            if !root.is_dir() {
                return;
            }
            for entry in fs::read_dir(root).unwrap() {
                let path = entry.unwrap().path();
                let name = path.file_name().unwrap().to_string_lossy();
                assert!(
                    !name.starts_with(".install-")
                        && !name.starts_with(".remove-")
                        && !name.ends_with(".part")
                        && !name.ends_with(".tmp"),
                    "{}",
                    path.display()
                );
                if fs::symlink_metadata(&path).unwrap().is_dir() {
                    walk(&path);
                }
            }
        }
        walk(&self.0);
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let root = fs::canonicalize(&self.0).unwrap();
        assert_eq!(
            root.parent(),
            Some(fs::canonicalize(std::env::temp_dir()).unwrap().as_path())
        );
        assert!(
            root.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("chunk-java-install-test-")
        );
        fs::remove_dir_all(root).unwrap();
    }
}
fn request() -> RuntimeRequest {
    RuntimeRequest::host(21).unwrap()
}
fn control() -> Control {
    Control {
        state: AtomicU8::new(0),
        cancelled: AtomicBool::new(false),
    }
}
fn sha(bytes: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, bytes)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, data) in entries {
        zip.start_file(name, SimpleFileOptions::default().unix_permissions(0o755))
            .unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap().into_inner()
}
fn tar(entries: &[(&str, &[u8])], links: &[(&str, &str, bool)]) -> Vec<u8> {
    let gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    let mut tar = tar::Builder::new(gzip);
    for (name, bytes) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o755);
        tar.append_data(&mut header, name, Cursor::new(bytes))
            .unwrap();
    }
    for (name, target, hard) in links {
        let mut header = tar::Header::new_gnu();
        header.set_size(0);
        header.set_mode(0o777);
        header.set_entry_type(if *hard {
            tar::EntryType::Link
        } else {
            tar::EntryType::Symlink
        });
        tar.append_link(&mut header, name, target).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}
fn fixture_archive(request: RuntimeRequest) -> Vec<u8> {
    let name = if request.os == JavaOs::Windows {
        "jdk/bin/java.exe"
    } else if request.os == JavaOs::Mac {
        "jdk.jdk/Contents/Home/bin/java"
    } else {
        "jdk/bin/java"
    };
    if request.os == JavaOs::Windows {
        zip(&[
            (name, b"mock Java"),
            ("jdk/lib/runtime.dat", b"library bytes"),
        ])
    } else {
        tar(
            &[
                (name, b"mock Java"),
                ("jdk/lib/runtime.dat", b"library bytes"),
            ],
            &[],
        )
    }
}
fn release(request: RuntimeRequest, bytes: &[u8]) -> TemurinRelease {
    let name = format!(
        "OpenJDK{}U-{}_{}_{}.{}",
        request.major,
        request.image.api(),
        request.arch.api(),
        request.os.api(),
        request.os.format().extension()
    );
    TemurinRelease {
        request,
        release_name: format!("jdk-{}+11", request.major),
        java_version: if request.major == 8 {
            "1.8.0_412-b08".into()
        } else {
            format!("{}.0.5+11-LTS", request.major)
        },
        package: TemurinPackage {
            name: name.clone(),
            link: format!(
                "https://github.com/adoptium/temurin{}-binaries/releases/download/release-tag/{name}",
                request.major
            ),
            checksum: sha(bytes),
            size: bytes.len() as u64,
        },
    }
}
fn metadata(release: &TemurinRelease) -> Vec<u8> {
    serde_json::to_vec(&json!([{
    "vendor":"eclipse","release_name":release.release_name,"version":{"major":release.request.major,"openjdk_version":release.java_version},
    "binary":{"architecture":release.request.arch.api(),"os":release.request.os.api(),"image_type":release.request.image.api(),"jvm_impl":"hotspot","heap_size":"normal","package":release.package}
}])).unwrap()
}
fn properties(release: &TemurinRelease) -> String {
    format!(
        "java.version = {}\njava.vendor = Eclipse Adoptium\nos.arch = {}\nopenjdk version \"{}\"\n",
        release.java_version,
        if release.request.arch == JavaArch::X64 {
            "amd64"
        } else {
            "aarch64"
        },
        release.java_version
    )
}
struct Mock {
    release: TemurinRelease,
    bytes: Vec<u8>,
    metadata_calls: AtomicUsize,
    download_calls: AtomicUsize,
    probe_calls: AtomicUsize,
    fail_download: AtomicBool,
    fail_probe: AtomicBool,
    wrong_arch: AtomicBool,
    cancel_at_probe: AtomicBool,
    gate: Mutex<Option<(mpsc::Sender<()>, Receiver<()>)>>,
}
impl Mock {
    fn new(request: RuntimeRequest) -> Arc<Self> {
        Self::with_bytes(request, fixture_archive(request))
    }
    fn with_bytes(request: RuntimeRequest, bytes: Vec<u8>) -> Arc<Self> {
        Arc::new(Self {
            release: release(request, &bytes),
            bytes,
            metadata_calls: AtomicUsize::new(0),
            download_calls: AtomicUsize::new(0),
            probe_calls: AtomicUsize::new(0),
            fail_download: AtomicBool::new(false),
            fail_probe: AtomicBool::new(false),
            wrong_arch: AtomicBool::new(false),
            cancel_at_probe: AtomicBool::new(false),
            gate: Mutex::new(None),
        })
    }
}
impl Services for Mock {
    fn metadata(&self, request: RuntimeRequest) -> Result<Vec<u8>, String> {
        self.metadata_calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(request, self.release.request);
        Ok(metadata(&self.release))
    }
    fn download(&self, url: &str) -> Result<http::DownloadResponse, String> {
        self.download_calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(url, self.release.package.link);
        if self.fail_download.load(Ordering::Relaxed) {
            return Err("mock network failure".into());
        }
        struct Reader {
            bytes: Cursor<Vec<u8>>,
            gate: Option<(mpsc::Sender<()>, Receiver<()>)>,
        }
        impl Read for Reader {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                if self.bytes.position() > 0 {
                    if let Some((entered, release)) = self.gate.take() {
                        entered.send(()).unwrap();
                        release.recv_timeout(Duration::from_secs(5)).unwrap();
                    }
                }
                let length = out.len().min(64);
                self.bytes.read(&mut out[..length])
            }
        }
        Ok(http::DownloadResponse {
            reader: Box::new(Reader {
                bytes: Cursor::new(self.bytes.clone()),
                gate: self.gate.lock().unwrap().take(),
            }),
            content_length: Some(self.bytes.len() as u64),
        })
    }
    fn inspect(&self, path: PathBuf, cancelled: &AtomicBool) -> RuntimeInfo {
        self.probe_calls.fetch_add(1, Ordering::SeqCst);
        assert!(path.is_file());
        let parsed = java::parse_version_output("", &properties(&self.release)).unwrap();
        if self.cancel_at_probe.load(Ordering::Relaxed) {
            cancelled.store(true, Ordering::SeqCst);
        }
        RuntimeInfo {
            executable: path.clone(),
            probe_executable: path.clone(),
            aliases: vec![path],
            version: Some(parsed.version),
            vendor: parsed.vendor,
            architecture: if self.wrong_arch.load(Ordering::Relaxed) {
                JavaArchitecture::Other("wrong-cpu".into())
            } else {
                parsed.architecture
            },
            usable: !self.fail_probe.load(Ordering::Relaxed),
            sources: vec![java::DetectionSource::ChunkManaged],
            error: if self.fail_probe.load(Ordering::Relaxed) {
                Some("mock invalid JVM".into())
            } else {
                None
            },
        }
    }
}
fn finish<T>(mut task: RuntimeTask<T>) -> Result<T, String> {
    task.completed
        .take()
        .unwrap()
        .recv_timeout(Duration::from_secs(10))
        .unwrap()
}
fn install(temp: &Temp, mock: Arc<Mock>) -> Result<InstallResult, String> {
    finish(install_with(temp.paths(), mock.release.request, None, mock).unwrap())
}
fn list(temp: &Temp, mock: &Mock) -> ManagedRuntimes {
    list_with(&temp.paths(), &control(), mock).unwrap()
}
fn stage(temp: &Temp) -> PathBuf {
    let root = temp.0.join("extraction");
    fs::create_dir(&root).unwrap();
    root
}

#[test]
fn parses_official_metadata_and_matches_all_supported_platforms_and_majors() {
    for major in [8, 17, 21] {
        for os in [JavaOs::Windows, JavaOs::Linux, JavaOs::Mac] {
            for arch in [JavaArch::X64, JavaArch::Arm64] {
                let request = RuntimeRequest {
                    major,
                    os,
                    arch,
                    image: ImageType::Jre,
                };
                let release = release(request, &fixture_archive(request));
                let found = parse_releases(&metadata(&release), request).unwrap();
                assert_eq!(found, vec![release]);
                let url = request.api_url().unwrap();
                assert!(url.starts_with("https://api.adoptium.net/"));
                assert!(url.contains(request.os.api()) && url.contains(request.arch.api()));
            }
        }
    }
    let mut unsupported = request();
    unsupported.major = 11;
    assert!(unsupported.api_url().is_err());
}
#[test]
fn rejects_invalid_or_unofficial_release_metadata() {
    let mock = Mock::new(request());
    let mut json: serde_json::Value = serde_json::from_slice(&metadata(&mock.release)).unwrap();
    for (field, value) in [
        ("checksum", json!("not-a-sha256")),
        ("size", json!(0)),
        ("name", json!("runtime.msi")),
        ("link", json!("https://unofficial.example/runtime.zip")),
    ] {
        let mut bad = json.clone();
        bad[0]["binary"]["package"][field] = value;
        assert!(parse_releases(&serde_json::to_vec(&bad).unwrap(), request()).is_err());
    }
    json[0]["vendor"] = json!("unofficial");
    assert!(parse_releases(&serde_json::to_vec(&json).unwrap(), request()).is_err());
    assert!(parse_releases(b"{}", request()).is_err());
    assert!(parse_releases(b"not JSON", request()).is_err());
    assert!(
        parse_releases(b"[]", request())
            .unwrap_err()
            .contains("No official")
    );
    let mut wrong = mock.release.clone();
    wrong.java_version = "21-ea+5".into();
    assert!(wrong.validate().is_err());
}
#[test]
fn redirect_policy_only_accepts_adoptium_assets_and_the_official_release_cdn() {
    let mock = Mock::new(request());
    assert!(http::validate_temurin_url(&mock.release.package.link, false).is_ok());
    assert!(http::validate_temurin_url("https://release-assets.githubusercontent.com/github-production-release-asset/123/asset?sig=value",true).is_ok());
    for url in [
        "http://github.com/adoptium/temurin21-binaries/releases/download/tag/a.zip",
        "https://github.com/evil/temurin21-binaries/releases/download/tag/a.zip",
        "https://raw.githubusercontent.com/adoptium/java/a.zip",
        "https://github.com:444/adoptium/temurin21-binaries/releases/download/tag/a.zip",
        "https://github.com/adoptium/temurin21-binaries/releases/download/../../evil/a.zip",
        "https://user@github.com/adoptium/temurin21-binaries/releases/download/tag/a.zip",
    ] {
        assert!(http::validate_temurin_url(url, true).is_err(), "{url}");
    }
}
#[test]
fn installs_verifies_records_and_reuses_without_network() {
    let temp = Temp::new();
    let mock = Mock::new(request());
    let first = install(&temp, mock.clone()).unwrap();
    assert!(!first.reused);
    assert_eq!(first.archive_reused, Some(false));
    assert!(first.runtime.runtime.usable);
    assert!(
        first
            .runtime
            .runtime
            .executable
            .starts_with(&first.runtime.root)
    );
    assert_eq!(
        fs::read(&first.runtime.runtime.executable).unwrap(),
        b"mock Java"
    );
    assert!(first.runtime.root.join("runtime.json").is_file());
    let before = fs::metadata(&first.runtime.runtime.executable)
        .unwrap()
        .modified()
        .unwrap();
    let result = install(&temp, mock.clone()).unwrap();
    assert!(result.reused);
    assert_eq!(result.runtime.root, first.runtime.root);
    assert_eq!(mock.metadata_calls.load(Ordering::Relaxed), 1);
    assert_eq!(mock.download_calls.load(Ordering::Relaxed), 1);
    assert_eq!(
        fs::metadata(&result.runtime.runtime.executable)
            .unwrap()
            .modified()
            .unwrap(),
        before
    );
    let listed = list(&temp, &mock);
    assert_eq!(listed.runtimes.len(), 1);
    assert!(listed.runtimes[0].runtime.usable);
    temp.clean();
}
#[test]
fn installed_payload_is_found_by_the_existing_java_discovery_service() {
    let temp = Temp::new();
    let mock = Mock::new(request());
    let installed = install(&temp, mock.clone()).unwrap();
    let mut task =
        java::discover_managed_with_output(temp.paths(), properties(&mock.release)).unwrap();
    let start = std::time::Instant::now();
    let found = loop {
        if let Some(result) = task.try_complete() {
            break result.unwrap();
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(found.runtimes.len(), 1);
    assert!(found.runtimes[0].usable);
    assert_eq!(
        fs::canonicalize(&found.runtimes[0].executable).unwrap(),
        fs::canonicalize(installed.runtime.runtime.executable).unwrap()
    );
}
#[test]
fn checksum_mismatch_and_network_failure_cleanup_and_retry() {
    let temp = Temp::new();
    let mock = Mock::new(request());
    let mut bad = mock.release.clone();
    bad.package.checksum = "0".repeat(64);
    let error =
        finish(install_with(temp.paths(), request(), Some(bad.clone()), mock.clone()).unwrap())
            .unwrap_err();
    assert!(error.contains("SHA-256"));
    assert!(!temp.paths().managed_java(&bad.id()).unwrap().exists());
    temp.clean();
    mock.fail_download.store(true, Ordering::SeqCst);
    assert!(
        install(&temp, mock.clone())
            .unwrap_err()
            .contains("network")
    );
    temp.clean();
    mock.fail_download.store(false, Ordering::SeqCst);
    assert!(install(&temp, mock).is_ok());
}
#[test]
fn cancellation_interrupts_a_stream_and_cleans_incomplete_output() {
    let temp = Temp::new();
    let mock = Mock::new(request());
    let (entered, wait) = mpsc::channel();
    let (release, receiver) = mpsc::channel();
    *mock.gate.lock().unwrap() = Some((entered, receiver));
    let task = install_with(temp.paths(), request(), None, mock.clone()).unwrap();
    wait.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(task.progress().phase, Phase::Downloading);
    assert!(task.cancel());
    release.send(()).unwrap();
    assert!(finish(task).unwrap_err().contains("cancelled"));
    assert!(
        !temp
            .paths()
            .managed_java(&mock.release.id())
            .unwrap()
            .exists()
    );
    temp.clean();
    assert!(install(&temp, mock).is_ok());
}
#[test]
fn invalid_archives_or_failed_runtime_verification_never_publish_an_installation() {
    let temp = Temp::new();
    let bad = Mock::with_bytes(request(), b"invalid archive".to_vec());
    assert!(install(&temp, bad.clone()).is_err());
    assert!(
        !temp
            .paths()
            .managed_java(&bad.release.id())
            .unwrap()
            .exists()
    );
    temp.clean();
    let mock = Mock::new(request());
    mock.fail_probe.store(true, Ordering::SeqCst);
    assert!(
        install(&temp, mock.clone())
            .unwrap_err()
            .contains("verification")
    );
    assert!(
        !temp
            .paths()
            .managed_java(&mock.release.id())
            .unwrap()
            .exists()
    );
    temp.clean();
    mock.fail_probe.store(false, Ordering::SeqCst);
    let installed = install(&temp, mock.clone()).unwrap();
    assert_eq!(installed.archive_reused, Some(true));
    assert_eq!(mock.download_calls.load(Ordering::Relaxed), 1);
}
#[test]
fn wrong_architecture_and_cancellation_before_publication_cleanup_staging() {
    let temp = Temp::new();
    let mock = Mock::new(request());
    mock.wrong_arch.store(true, Ordering::SeqCst);
    assert!(
        install(&temp, mock.clone())
            .unwrap_err()
            .contains("architecture")
    );
    temp.clean();
    mock.wrong_arch.store(false, Ordering::SeqCst);
    mock.cancel_at_probe.store(true, Ordering::SeqCst);
    assert!(
        install(&temp, mock.clone())
            .unwrap_err()
            .contains("cancelled")
    );
    assert!(
        !temp
            .paths()
            .managed_java(&mock.release.id())
            .unwrap()
            .exists()
    );
    temp.clean();
}
#[test]
fn archive_traversal_absolute_paths_and_duplicate_entries_are_rejected() {
    for name in [
        "../escape",
        "jdk/../../escape",
        "/absolute",
        "C:/escape",
        "jdk\\..\\escape",
    ] {
        let temp = Temp::new();
        let root = stage(&temp);
        let path = temp.0.join("archive.zip");
        fs::write(&path, zip(&[(name, b"evil")])).unwrap();
        assert!(
            archive::extract(
                &path,
                Format::Zip,
                &root,
                &AtomicBool::new(false),
                |_, _| {}
            )
            .is_err(),
            "{name}"
        );
    }
    let temp = Temp::new();
    let mut bytes = zip(&[("jdk/one", b"one"), ("jdk/two", b"two")]);
    for offset in 0..bytes.len() - 6 {
        if &bytes[offset..offset + 7] == b"jdk/two" {
            bytes[offset..offset + 7].copy_from_slice(b"jdk/one");
        }
    }
    let root = stage(&temp);
    let path = temp.0.join("duplicate.zip");
    fs::write(&path, bytes).unwrap();
    assert!(
        archive::extract(
            &path,
            Format::Zip,
            &root,
            &AtomicBool::new(false),
            |_, _| {}
        )
        .is_err()
    );
}
#[test]
fn tar_links_are_materialized_as_independent_files_and_escape_links_are_rejected() {
    let temp = Temp::new();
    let bytes = tar(
        &[("jdk/bin/java", b"java"), ("jdk/lib/data", b"original")],
        &[
            ("jdk/lib/alias", "data", false),
            ("jdk/hard", "jdk/lib/data", true),
        ],
    );
    let path = temp.0.join("runtime.tar.gz");
    fs::write(&path, bytes).unwrap();
    let root = stage(&temp);
    archive::extract(
        &path,
        Format::TarGz,
        &root,
        &AtomicBool::new(false),
        |_, _| {},
    )
    .unwrap();
    assert_eq!(fs::read(root.join("jdk/lib/alias")).unwrap(), b"original");
    assert!(
        !fs::symlink_metadata(root.join("jdk/lib/alias"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    fs::write(root.join("jdk/lib/alias"), b"changed").unwrap();
    assert_eq!(fs::read(root.join("jdk/lib/data")).unwrap(), b"original");
    let temp = Temp::new();
    let path = temp.0.join("bad.tar.gz");
    fs::write(&path, tar(&[], &[("jdk/link", "../../outside", false)])).unwrap();
    let root = stage(&temp);
    assert!(
        archive::extract(
            &path,
            Format::TarGz,
            &root,
            &AtomicBool::new(false),
            |_, _| {}
        )
        .is_err()
    );
}
#[test]
fn directory_links_cycles_and_corrupt_gzip_are_handled_safely() {
    let temp = Temp::new();
    let path = temp.0.join("runtime.tar.gz");
    fs::write(
        &path,
        tar(
            &[("jdk/original/data", b"data")],
            &[("jdk/alias", "original", false)],
        ),
    )
    .unwrap();
    let root = stage(&temp);
    archive::extract(
        &path,
        Format::TarGz,
        &root,
        &AtomicBool::new(false),
        |_, _| {},
    )
    .unwrap();
    assert_eq!(fs::read(root.join("jdk/alias/data")).unwrap(), b"data");
    let temp = Temp::new();
    let path = temp.0.join("cycle.tar.gz");
    fs::write(
        &path,
        tar(&[], &[("jdk/a", "b", false), ("jdk/b", "a", false)]),
    )
    .unwrap();
    let root = stage(&temp);
    assert!(
        archive::extract(
            &path,
            Format::TarGz,
            &root,
            &AtomicBool::new(false),
            |_, _| {}
        )
        .is_err()
    );
    let temp = Temp::new();
    let path = temp.0.join("corrupt.tar.gz");
    let mut bytes = tar(&[("jdk/data", b"data")], &[]);
    let last = bytes.len() - 8;
    bytes[last] ^= 1;
    fs::write(&path, bytes).unwrap();
    let root = stage(&temp);
    assert!(
        archive::extract(
            &path,
            Format::TarGz,
            &root,
            &AtomicBool::new(false),
            |_, _| {}
        )
        .is_err()
    );
}
#[test]
fn preserves_existing_installations_and_removes_only_owned_runtime_data() {
    let temp = Temp::new();
    let mock = Mock::new(request());
    let installed = install(&temp, mock.clone()).unwrap();
    let external = temp.0.join("external-java");
    fs::create_dir(&external).unwrap();
    fs::write(external.join("java"), b"external").unwrap();
    let original = fs::read(&installed.runtime.runtime.executable).unwrap();
    let mut bad = mock.release.clone();
    bad.package.checksum = "1".repeat(64);
    mock.fail_download.store(true, Ordering::SeqCst);
    assert!(
        finish(install_with(temp.paths(), request(), Some(bad), mock.clone()).unwrap()).is_err()
    );
    assert_eq!(
        fs::read(&installed.runtime.runtime.executable).unwrap(),
        original
    );
    assert!(remove_runtime(temp.paths(), "../external-java".into()).is_err());
    assert!(remove_runtime(temp.paths(), external.to_string_lossy().into_owned()).is_err());
    finish(remove_runtime(temp.paths(), installed.runtime.id).unwrap()).unwrap();
    assert!(!installed.runtime.root.exists());
    assert_eq!(fs::read(external.join("java")).unwrap(), b"external");
    temp.clean();
}
#[test]
fn existing_unknown_or_damaged_destinations_are_never_overwritten() {
    let temp = Temp::new();
    let mock = Mock::new(request());
    temp.paths().prepare_java_storage().unwrap();
    let root = temp.paths().managed_java(&mock.release.id()).unwrap();
    fs::create_dir(&root).unwrap();
    assert!(install(&temp, mock.clone()).is_err());
    assert!(root.is_dir());
    assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    assert_eq!(mock.download_calls.load(Ordering::Relaxed), 0);
    fs::remove_dir(root).unwrap();
    let installed = install(&temp, mock.clone()).unwrap();
    fs::write(&installed.runtime.runtime.executable, b"modified").unwrap();
    let listed = list(&temp, &mock);
    assert!(!listed.runtimes[0].runtime.usable);
    assert!(install(&temp, mock.clone()).is_err());
    assert_eq!(
        fs::read(installed.runtime.runtime.executable).unwrap(),
        b"modified"
    );
    temp.clean();
}
#[test]
fn selected_foreign_platform_is_rejected_before_any_download() {
    let mut foreign = request();
    foreign.os = if foreign.os == JavaOs::Windows {
        JavaOs::Linux
    } else {
        JavaOs::Windows
    };
    let temp = Temp::new();
    assert!(install_runtime(temp.paths(), foreign).is_err());
}
#[test]
fn list_missing_managed_storage_is_read_only_and_empty() {
    let temp = Temp::new();
    let listed = finish(list_managed_runtimes(temp.paths()).unwrap()).unwrap();
    assert!(listed.runtimes.is_empty());
    assert!(!temp.paths().application_data().exists());
    assert!(
        finish(installed_major(temp.paths(), request()).unwrap())
            .unwrap()
            .is_none()
    );
}
#[test]
fn extraction_cancellation_and_special_entries_are_rejected() {
    let temp = Temp::new();
    let path = temp.0.join("cancel.zip");
    fs::write(&path, zip(&[("jdk/big", &vec![1; 128 * 1024])])).unwrap();
    let root = stage(&temp);
    let cancelled = AtomicBool::new(false);
    assert!(
        archive::extract(&path, Format::Zip, &root, &cancelled, |_, _| cancelled
            .store(true, Ordering::SeqCst))
        .unwrap_err()
        .contains("cancelled")
    );
    let temp = Temp::new();
    let path = temp.0.join("special.tar.gz");
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    let mut tar = tar::Builder::new(encoder);
    let mut header = tar::Header::new_gnu();
    header.set_mode(0o644);
    header.set_size(0);
    header.set_entry_type(tar::EntryType::Fifo);
    tar.append_data(&mut header, "jdk/pipe", io::empty())
        .unwrap();
    fs::write(&path, tar.into_inner().unwrap().finish().unwrap()).unwrap();
    let root = stage(&temp);
    assert!(
        archive::extract(
            &path,
            Format::TarGz,
            &root,
            &AtomicBool::new(false),
            |_, _| {}
        )
        .is_err()
    );
}
#[cfg(unix)]
#[test]
fn executable_modes_are_preserved_and_managed_root_symlinks_never_delete_external_java() {
    use std::os::unix::{fs::PermissionsExt, fs::symlink};
    let temp = Temp::new();
    let mock = Mock::new(request());
    let installed = install(&temp, mock).unwrap();
    assert!(
        fs::metadata(&installed.runtime.runtime.executable)
            .unwrap()
            .permissions()
            .mode()
            & 0o111
            != 0
    );
    let external = temp.0.join("external");
    fs::create_dir(&external).unwrap();
    fs::write(external.join("java"), b"external").unwrap();
    let link = temp.paths().managed_java("temurin-link").unwrap();
    symlink(&external, &link).unwrap();
    assert!(finish(remove_runtime(temp.paths(), "temurin-link".into()).unwrap()).is_err());
    assert_eq!(fs::read(external.join("java")).unwrap(), b"external");
    fs::remove_file(link).unwrap();
}

#[test]
fn a_managed_jdk_satisfies_a_runtime_request_without_another_download() {
    let temp = Temp::new();
    let mut jdk = request();
    jdk.image = ImageType::Jdk;
    let first = Mock::new(jdk);
    install(&temp, first).unwrap();
    let jre = Mock::new(request());
    let result = install(&temp, jre.clone()).unwrap();
    assert!(result.reused);
    assert_eq!(result.runtime.release.request.image, ImageType::Jdk);
    assert_eq!(jre.metadata_calls.load(Ordering::SeqCst), 0);
    assert_eq!(jre.download_calls.load(Ordering::SeqCst), 0);
}
#[test]
fn extraction_failure_keeps_other_managed_runtimes_and_external_files_intact() {
    let temp = Temp::new();
    let good = Mock::new(request());
    let installed = install(&temp, good).unwrap();
    let before = fs::read(&installed.runtime.runtime.executable).unwrap();
    let bad = Mock::with_bytes(request(), zip(&[("../escape", b"evil")]));
    assert!(
        finish(install_with(temp.paths(), request(), Some(bad.release.clone()), bad).unwrap())
            .is_err()
    );
    assert_eq!(
        fs::read(installed.runtime.runtime.executable).unwrap(),
        before
    );
    temp.clean();
}
#[test]
fn tar_entry_paths_are_checked_before_writing_any_files() {
    let temp = Temp::new();
    let gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    let mut writer = tar::Builder::new(gzip);
    let mut header = tar::Header::new_gnu();
    header.set_size(4);
    header.set_mode(0o644);
    let raw = b"../escape";
    header.as_mut_bytes()[..raw.len()].copy_from_slice(raw);
    header.set_cksum();
    writer.append(&header, Cursor::new(b"evil")).unwrap();
    let path = temp.0.join("unsafe.tar.gz");
    fs::write(&path, writer.into_inner().unwrap().finish().unwrap()).unwrap();
    let root = stage(&temp);
    assert!(
        archive::extract(
            &path,
            Format::TarGz,
            &root,
            &AtomicBool::new(false),
            |_, _| {}
        )
        .is_err()
    );
    assert_eq!(fs::read_dir(root).unwrap().count(), 0);
}

#[test]
#[ignore = "live official Temurin download and version probe; opt in explicitly"]
fn live_temurin_installation() {
    // There are deliberately no assertions while a worker is pending: consume its
    // terminal result (and child cleanup) before any panic can drop Temp's tree.
    fn wait<T>(mut task: RuntimeTask<T>) -> Result<T, String> {
        let mut printed = std::time::Instant::now();
        loop {
            if let Some(result) = task.try_complete() {
                return result;
            }
            if printed.elapsed() > Duration::from_secs(2) {
                println!("Temurin: {:?}", task.progress());
                printed = std::time::Instant::now();
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    let temp = Temp::new();
    let target = request();
    println!("Live Temurin storage: {}", temp.0.display());
    let first = wait(install_runtime(temp.paths(), target).unwrap()).unwrap();
    assert!(!first.reused);
    assert!(first.runtime.runtime.usable);
    println!(
        "Installed {} at {}",
        first.runtime.runtime.version.as_ref().unwrap().raw,
        first.runtime.root.display()
    );
    let second = wait(install_runtime(temp.paths(), target).unwrap()).unwrap();
    assert!(second.reused);
    assert_eq!(second.runtime.id, first.runtime.id);
    let listed = wait(list_managed_runtimes(temp.paths()).unwrap()).unwrap();
    assert_eq!(listed.runtimes.len(), 1);
    assert!(listed.runtimes[0].runtime.usable);
    assert!(
        wait(installed_major(temp.paths(), target).unwrap())
            .unwrap()
            .is_some()
    );
    wait(remove_runtime(temp.paths(), first.runtime.id).unwrap()).unwrap();
    assert!(!first.runtime.root.exists());
    temp.clean();
    println!(
        "Verified install, reuse, listing and safe removal; temporary directory will now be removed."
    );
}

#[test]
fn concurrent_installs_reserve_the_destination_without_duplicate_downloads() {
    let temp = Temp::new();
    let mock = Mock::new(request());
    let (entered, wait) = mpsc::channel();
    let (release, receiver) = mpsc::channel();
    *mock.gate.lock().unwrap() = Some((entered, receiver));
    let first = install_with(temp.paths(), request(), None, mock.clone()).unwrap();
    wait.recv_timeout(Duration::from_secs(5)).unwrap();
    let second = install_with(
        temp.paths(),
        request(),
        Some(mock.release.clone()),
        mock.clone(),
    )
    .unwrap();
    assert!(finish(second).unwrap_err().contains("already in progress"));
    release.send(()).unwrap();
    assert!(finish(first).is_ok());
    assert_eq!(mock.download_calls.load(Ordering::SeqCst), 1);
    temp.clean();
}
#[test]
fn ownership_metadata_cannot_redirect_removal_to_an_external_installation() {
    let temp = Temp::new();
    let mock = Mock::new(request());
    let installed = install(&temp, mock).unwrap();
    let external = temp.0.join("external-java");
    fs::create_dir(&external).unwrap();
    fs::write(external.join("java"), b"preserve external").unwrap();
    let marker = installed.runtime.root.join("runtime.json");
    let original = fs::read(&marker).unwrap();
    let mut record: serde_json::Value = serde_json::from_slice(&original).unwrap();
    record["executable"] = json!(external.join("java").to_string_lossy());
    fs::write(&marker, serde_json::to_vec(&record).unwrap()).unwrap();
    assert!(finish(remove_runtime(temp.paths(), installed.runtime.id.clone()).unwrap()).is_err());
    assert!(installed.runtime.root.exists());
    assert_eq!(
        fs::read(external.join("java")).unwrap(),
        b"preserve external"
    );
    fs::write(marker, original).unwrap();
    finish(remove_runtime(temp.paths(), installed.runtime.id).unwrap()).unwrap();
    assert_eq!(
        fs::read(external.join("java")).unwrap(),
        b"preserve external"
    );
    temp.clean();
}
#[test]
fn discovery_ignores_retired_runtime_directories() {
    let temp = Temp::new();
    let mock = Mock::new(request());
    let installed = install(&temp, mock.clone()).unwrap();
    let retired = temp.paths().java().join(".remove-fixture/bin");
    fs::create_dir_all(&retired).unwrap();
    fs::write(
        retired.join(if cfg!(windows) { "java.exe" } else { "java" }),
        b"retired",
    )
    .unwrap();
    let mut task =
        java::discover_managed_with_output(temp.paths(), properties(&mock.release)).unwrap();
    let found = loop {
        if let Some(result) = task.try_complete() {
            break result.unwrap();
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(found.runtimes.len(), 1);
    assert_eq!(
        fs::canonicalize(&found.runtimes[0].executable).unwrap(),
        fs::canonicalize(installed.runtime.runtime.executable).unwrap()
    );
}
