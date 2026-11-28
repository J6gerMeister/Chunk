use super::*;
use std::{
    ffi::OsString,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

const CHILD: &str = "minecraft::process::tests::child_process_fixture";
struct Fixture {
    root: PathBuf,
    id: String,
}
impl Fixture {
    fn new() -> Self {
        let root =
            std::env::temp_dir().join(format!("chunk-process-test-{}", crate::instances::new_id()));
        fs::create_dir(&root).unwrap();
        fs::create_dir(root.join("game with spaces")).unwrap();
        Self {
            root,
            id: crate::instances::new_id(),
        }
    }
    fn game(&self) -> PathBuf {
        self.root.join("game with spaces")
    }
    fn config(&self, mode: &str) -> LaunchConfiguration {
        let payload = serde_json::json!({"mode":mode,"literal":"spaces ; & | $(echo injected) `literal` \"quoted\" %PATH%"}).to_string();
        let jvm_arguments = vec![OsString::from("--exact")];
        let game_arguments = vec![
            "--ignored".into(),
            "--nocapture".into(),
            "--test-threads=1".into(),
            "--skip".into(),
            OsString::from(payload),
        ];
        let mut arguments = jvm_arguments.clone();
        arguments.push(CHILD.into());
        arguments.extend(game_arguments.clone());
        LaunchConfiguration {
            instance_id: self.id.clone(),
            version_id: "test-version".into(),
            java_executable: std::env::current_exe().unwrap(),
            working_directory: self.game(),
            native_directory: self.game(),
            jvm_arguments,
            classpath_entries: vec![],
            classpath: OsString::new(),
            main_class: CHILD.into(),
            game_arguments,
            arguments,
            warnings: vec![],
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let root = fs::canonicalize(&self.root).unwrap();
        assert_eq!(
            root.parent(),
            Some(fs::canonicalize(std::env::temp_dir()).unwrap().as_path())
        );
        assert!(
            root.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("chunk-process-test-")
        );
        // Manager shutdown is asynchronous, including during assertion unwinding.
        let deadline = Instant::now() + Duration::from_secs(10);
        while let Err(error) = fs::remove_dir_all(&root) {
            if error.kind() == io::ErrorKind::NotFound {
                break;
            }
            if Instant::now() >= deadline {
                if !std::thread::panicking() {
                    panic!("Could not clean test directory: {error}");
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
fn manager() -> ProcessManager {
    ProcessManager::with_options(ProcessOptions {
        graceful_stop_timeout: Duration::from_millis(100),
        ..Default::default()
    })
    .unwrap()
}
fn until(handle: &ProcessHandle, predicate: impl Fn(&ProcessSnapshot) -> bool) -> ProcessSnapshot {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let s = handle.snapshot();
        if predicate(&s) {
            return s;
        }
        assert!(Instant::now() < deadline, "Timed out: {s:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn exited(handle: &ProcessHandle) -> ProcessSnapshot {
    until(handle, |s| !s.state.is_active())
}
fn bytes(handle: &ProcessHandle, stream: OutputStream) -> Vec<u8> {
    handle
        .output_since(None)
        .chunks
        .iter()
        .filter(|c| c.stream == stream)
        .flat_map(|c| c.bytes.iter().copied())
        .collect()
}
fn ready(handle: &ProcessHandle) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !String::from_utf8_lossy(&bytes(handle, OutputStream::Stdout)).contains("FIXTURE_READY") {
        assert!(
            handle.snapshot().state.is_active(),
            "Child exited: {:?}",
            handle.snapshot()
        );
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Invoked only by the tests below, as a real child executable. No Java or shell.
#[test]
#[ignore = "Subprocess fixture, run by process manager tests"]
fn child_process_fixture() {
    let args = std::env::args().collect::<Vec<_>>();
    let Some(payload) = args.windows(2).find(|v| v[0] == "--skip").map(|v| &v[1]) else {
        return;
    };
    let data: serde_json::Value = serde_json::from_str(payload).unwrap();
    println!("FIXTURE_ARGS={}", serde_json::to_string(&args).unwrap());
    println!(
        "FIXTURE_CWD={}",
        serde_json::to_string(&std::env::current_dir().unwrap()).unwrap()
    );
    println!("STDOUT_MARKER");
    eprintln!("STDERR_MARKER");
    let mode = data["mode"].as_str().unwrap();
    if mode == "secret" {
        let secret = data["secret"].as_str().unwrap();
        for part in secret.as_bytes().chunks(3) {
            std::io::stdout().write_all(part).unwrap();
            std::io::stderr().write_all(part).unwrap();
            std::io::stdout().flush().unwrap();
            std::io::stderr().flush().unwrap();
            std::thread::sleep(Duration::from_millis(10));
        }
        return;
    }
    #[cfg(windows)]
    if mode == "window" || mode == "window-hung" {
        windows_fixture_window(mode == "window");
        return;
    }
    if mode == "crash" {
        std::process::exit(23);
    }
    if mode == "large" {
        let block = vec![b'x'; 8192];
        for _ in 0..512 {
            std::io::stdout().write_all(&block).unwrap();
            std::io::stderr().write_all(&block).unwrap();
        }
        println!("LARGE_COMPLETE");
        return;
    }
    #[cfg(unix)]
    if mode == "ignore-stop" {
        unsafe extern "C" {
            fn signal(signal: i32, handler: usize) -> usize;
        }
        // SAFETY: SIG_IGN is 1 on supported Unix platforms; only this child is changed.
        unsafe {
            signal(15, 1);
        }
    }
    println!("FIXTURE_READY");
    std::io::stdout().flush().unwrap();
    if mode == "wait" || mode == "ignore-stop" {
        let deadline = Instant::now() + Duration::from_secs(15);
        while !Path::new("release").exists() {
            if Instant::now() >= deadline {
                std::process::exit(91);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[test]
fn authenticated_process_output_is_redacted_and_identities_are_independent() {
    let first = Fixture::new();
    let second = Fixture::new();
    let manager = manager();
    let secret = "unique-minecraft-secret-123";
    let mut config = first.config("secret");
    let payload = serde_json::json!({"mode":"secret","secret":secret}).to_string();
    *config.game_arguments.last_mut().unwrap() = payload.clone().into();
    *config.arguments.last_mut().unwrap() = payload.into();
    assert!(!format!("{config:?}").contains(secret));
    let identity = crate::accounts::AccountIdentity {
        id: "first-profile".into(),
        username: "FirstPlayer".into(),
    };
    let handle = manager
        .start_authenticated(
            config,
            identity.clone(),
            crate::accounts::now() + 3600,
            secret.into(),
        )
        .unwrap();
    let other = manager
        .start_authenticated(
            second.config("wait"),
            crate::accounts::AccountIdentity {
                id: "second-profile".into(),
                username: "SecondPlayer".into(),
            },
            crate::accounts::now() + 3600,
            "different-secret".into(),
        )
        .unwrap();
    assert_eq!(exited(&handle).state, ProcessState::Exited);
    ready(&other);
    for stream in [OutputStream::Stdout, OutputStream::Stderr] {
        let output = String::from_utf8(bytes(&handle, stream)).unwrap();
        assert!(!output.contains(secret));
        assert!(output.contains("[REDACTED]"));
    }
    assert_eq!(handle.snapshot().account, Some(identity));
    assert_eq!(other.snapshot().account.unwrap().username, "SecondPlayer");
    assert!(other.snapshot().state.is_active());
    other.stop().unwrap();
    exited(&other);
}

#[test]
fn startup_structured_arguments_cwd_output_and_natural_exit() {
    let f = Fixture::new();
    let manager = manager();
    let configuration = f.config("echo");
    let expected = configuration.arguments.clone();
    let h = manager.start(configuration).unwrap();
    let s = exited(&h);
    assert_eq!(s.state, ProcessState::Exited);
    assert_eq!(s.exit_code, Some(0));
    assert!(s.error.is_none(), "{s:?}");
    assert!(s.process_id.is_some());
    assert!(s.started_at.is_some());
    assert!(s.exited_at >= s.started_at);
    assert!(s.output_complete);
    assert_eq!(
        s.transitions,
        vec![
            ProcessState::Starting,
            ProcessState::Running,
            ProcessState::Exited
        ]
    );
    let stdout = String::from_utf8(bytes(&h, OutputStream::Stdout)).unwrap();
    let stderr = String::from_utf8(bytes(&h, OutputStream::Stderr)).unwrap();
    assert!(stdout.contains("STDOUT_MARKER"));
    assert!(stderr.contains("STDERR_MARKER"));
    let arg_line = stdout
        .lines()
        .find_map(|l| l.split_once("FIXTURE_ARGS=").map(|(_, v)| v))
        .unwrap();
    let arguments: Vec<String> = serde_json::from_str(arg_line).unwrap();
    assert_eq!(
        arguments[1..]
            .iter()
            .map(OsString::from)
            .collect::<Vec<_>>(),
        expected
    );
    let cwd_line = stdout
        .lines()
        .find_map(|l| l.split_once("FIXTURE_CWD=").map(|(_, v)| v))
        .unwrap();
    let cwd: PathBuf = serde_json::from_str(cwd_line).unwrap();
    assert_eq!(
        fs::canonicalize(cwd).unwrap(),
        fs::canonicalize(f.game()).unwrap()
    );
    assert!(!manager.is_running(&f.id));
    assert!(h.output_since(None).closed);
    let output = h.output_since(None);
    assert!(
        output
            .chunks
            .windows(2)
            .all(|p| p[0].sequence < p[1].sequence)
    );
    let last = output.chunks.last().unwrap().sequence;
    assert!(h.output_since(Some(last)).chunks.is_empty());
    manager.forget(&f.id).unwrap();
    assert!(manager.handle(&f.id).is_none());
    assert!(!h.output_since(None).chunks.is_empty()); // no UI subscriber was needed
}

#[test]
fn nonzero_exit_is_a_crash_with_a_useful_error_and_code() {
    let f = Fixture::new();
    let manager = manager();
    let h = manager.start(f.config("crash")).unwrap();
    let s = exited(&h);
    assert_eq!(s.state, ProcessState::Crashed);
    assert_eq!(s.exit_code, Some(23));
    assert!(s.error.unwrap().contains("unexpectedly"));
}

#[test]
fn duplicate_requests_are_rejected_across_managers_and_retry_is_allowed_after_exit() {
    let f = Fixture::new();
    let manager = manager();
    let other = ProcessManager::default();
    let h = manager.start(f.config("wait")).unwrap();
    ready(&h);
    assert!(manager.is_running(&f.id));
    assert!(manager.start(f.config("echo")).is_err());
    assert!(other.start(f.config("echo")).is_err());
    assert!(manager.forget(&f.id).is_err());
    h.terminate().unwrap();
    exited(&h);
    let retry = manager.start(f.config("echo")).unwrap();
    assert_eq!(exited(&retry).state, ProcessState::Exited);
    assert_ne!(h.snapshot().process_id, retry.snapshot().process_id);
}

#[test]
fn different_instances_run_and_stop_independently() {
    let first = Fixture::new();
    let second = Fixture::new();
    let manager = manager();
    let a = manager.start(first.config("wait")).unwrap();
    let b = manager.start(second.config("wait")).unwrap();
    ready(&a);
    ready(&b);
    assert_eq!(manager.snapshots().len(), 2);
    manager.terminate(&first.id).unwrap();
    let s = exited(&a);
    assert_eq!(s.state, ProcessState::Exited);
    assert!(s.force_terminated);
    assert!(manager.is_running(&second.id));
    fs::write(second.game().join("release"), b"done").unwrap();
    assert_eq!(exited(&b).exit_code, Some(0));
}

#[test]
fn graceful_stop_or_platform_fallback_is_observable_and_reaped() {
    let f = Fixture::new();
    let manager = manager();
    let h = manager.start(f.config("wait")).unwrap();
    ready(&h);
    manager.stop(&f.id).unwrap();
    assert!(h.snapshot().transitions.contains(&ProcessState::Stopping));
    let s = exited(&h);
    assert_eq!(s.state, ProcessState::Exited);
    assert!(s.stop_requested);
    assert!(s.output_complete);
    #[cfg(unix)]
    {
        assert!(!s.force_terminated);
        assert_eq!(s.exit_signal, Some(15));
    }
    // This child has no GUI window on Windows, so WM_CLOSE is unavailable.
    #[cfg(windows)]
    assert!(s.force_terminated);
    assert!(h.stop().is_err());
    assert!(h.terminate().is_err());
}

#[cfg(unix)]
#[test]
fn unresponsive_child_is_force_terminated_after_grace_period() {
    let f = Fixture::new();
    let manager = manager();
    let h = manager.start(f.config("ignore-stop")).unwrap();
    ready(&h);
    h.stop().unwrap();
    let s = exited(&h);
    assert_eq!(s.state, ProcessState::Exited);
    assert!(s.force_terminated);
    assert_eq!(s.exit_signal, Some(9));
}

#[test]
fn output_is_captured_without_subscribers_and_memory_is_bounded_under_large_output() {
    let f = Fixture::new();
    let manager = ProcessManager::with_options(ProcessOptions {
        log_capacity_bytes: 16384,
        log_capacity_chunks: 4,
        ..Default::default()
    })
    .unwrap();
    let h = manager.start(f.config("large")).unwrap();
    let s = exited(&h);
    assert_eq!(s.state, ProcessState::Exited, "{s:?}");
    let output = h.output_since(None);
    assert!(output.retained_bytes <= 16384);
    assert!(output.chunks.len() <= 4);
    assert!(output.dropped_bytes > 8_000_000);
    assert!(s.output_complete);
    assert!(output.closed);
}

#[test]
fn invalid_config_missing_executable_directory_and_creation_errors_are_failed_runs() {
    for failure in ["arguments", "java", "directory", "spawn"] {
        let f = Fixture::new();
        let manager = manager();
        let mut c = f.config("echo");
        match failure {
            "arguments" => c.arguments.push("tampered".into()),
            "java" => c.java_executable = f.root.join("missing-java"),
            "directory" => c.working_directory = f.root.join("missing-game"),
            _ => {
                c.java_executable = f.root.join("not-an-executable.exe");
                fs::write(&c.java_executable, b"invalid program").unwrap();
            }
        }
        let h = manager.start(c).unwrap();
        let s = exited(&h);
        assert_eq!(s.state, ProcessState::Failed, "{failure}");
        assert!(s.process_id.is_none());
        assert!(s.error.is_some());
        assert!(s.exited_at.is_some());
        assert!(h.output_since(None).closed);
        assert_eq!(
            exited(&manager.start(f.config("echo")).unwrap()).state,
            ProcessState::Exited
        );
    }
}

#[test]
fn dropping_last_manager_requests_cleanup_without_losing_the_process_handle() {
    let f = Fixture::new();
    let manager = manager();
    let clone = manager.clone();
    let h = manager.start(f.config("wait")).unwrap();
    ready(&h);
    drop(manager);
    assert!(h.snapshot().state.is_active());
    drop(clone);
    let s = exited(&h);
    assert_eq!(s.state, ProcessState::Exited);
    assert!(s.force_terminated);
    assert!(s.output_complete);
}

#[test]
fn ring_buffer_accounts_for_truncation_and_preserves_binary_data() {
    let mut buffer = OutputBuffer {
        chunks: VecDeque::new(),
        bytes: 0,
        next: 0,
        dropped: 0,
        capacity: 4,
        entries: 2,
        closed: false,
    };
    buffer.append(OutputStream::Stdout, &[0xff, 0, 1, 2, 3, 4]);
    assert_eq!(buffer.snapshot(None).chunks[0].bytes, vec![1, 2, 3, 4]);
    assert_eq!(buffer.dropped, 2);
    buffer.append(OutputStream::Stderr, b"ok");
    assert_eq!(buffer.bytes, 2);
    assert_eq!(buffer.dropped, 6);
    assert_eq!(buffer.snapshot(None).first_retained_sequence, 1);
}

#[test]
fn stopping_during_startup_never_leaves_an_active_entry() {
    let f = Fixture::new();
    let manager = manager();
    let h = manager.start(f.config("wait")).unwrap();
    h.stop().unwrap();
    let s = exited(&h);
    assert_eq!(s.state, ProcessState::Exited);
    assert!(s.stop_requested);
    assert!(s.transitions.contains(&ProcessState::Stopping));
    assert!(!manager.is_running(&f.id));
}

#[test]
fn output_reader_errors_are_reported() {
    #[cfg(windows)]
    struct BadPipe;
    #[cfg(windows)]
    impl std::os::windows::io::AsRawHandle for BadPipe {
        fn as_raw_handle(&self) -> std::os::windows::io::RawHandle {
            std::ptr::null_mut()
        }
    }
    #[cfg(unix)]
    struct BadPipe;
    #[cfg(unix)]
    impl std::os::fd::AsRawFd for BadPipe {
        fn as_raw_fd(&self) -> std::os::fd::RawFd {
            i32::MAX
        }
    }
    impl std::io::Read for BadPipe {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("mock read failure"))
        }
    }
    let f = Fixture::new();
    let manager = manager();
    let h = manager.start(f.config("wait")).unwrap();
    ready(&h);
    let error = capture(&mut Some(BadPipe), OutputStream::Stderr, &h.entry).unwrap_err();
    assert!(error.contains("capture Stderr"));
    h.terminate().unwrap();
    exited(&h);
}

#[cfg(windows)]
fn windows_fixture_window(respond: bool) {
    use std::{ffi::c_void, ptr::null_mut};
    type Window = *mut c_void;
    #[repr(C)]
    struct Message {
        window: Window,
        message: u32,
        wparam: usize,
        lparam: isize,
        time: u32,
        x: i32,
        y: i32,
        private: u32,
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn CreateWindowExW(
            ex: u32,
            class: *const u16,
            name: *const u16,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: Window,
            menu: Window,
            instance: Window,
            param: Window,
        ) -> Window;
        fn PeekMessageW(
            message: *mut Message,
            window: Window,
            min: u32,
            max: u32,
            remove: u32,
        ) -> i32;
        fn DispatchMessageW(message: *const Message) -> isize;
        fn IsWindow(window: Window) -> i32;
        fn DestroyWindow(window: Window) -> i32;
    }
    let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
    // SAFETY: predefined window class, terminated string, optional pointers null.
    // No WS_VISIBLE style: this fixture never displays a window to the user.
    let window = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            class.as_ptr(),
            0,
            0,
            0,
            1,
            1,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
        )
    };
    assert!(
        !window.is_null(),
        "Could not create hidden shutdown fixture: {}",
        io::Error::last_os_error()
    );
    println!("FIXTURE_READY");
    std::io::stdout().flush().unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if respond {
            let mut message = Message {
                window: null_mut(),
                message: 0,
                wparam: 0,
                lparam: 0,
                time: 0,
                x: 0,
                y: 0,
                private: 0,
            };
            // SAFETY: MSG layout/storage is valid; this thread owns the window.
            while unsafe { PeekMessageW(&mut message, null_mut(), 0, 0, 1) } != 0 {
                unsafe {
                    DispatchMessageW(&message);
                }
            }
            if unsafe { IsWindow(window) } == 0 {
                println!("WINDOW_CLOSED_GRACEFULLY");
                return;
            }
        }
        if Instant::now() >= deadline {
            unsafe {
                DestroyWindow(window);
            }
            panic!("Shutdown fixture timed out");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(windows)]
#[test]
fn windows_window_closes_gracefully_and_unresponsive_window_uses_force_fallback() {
    for (mode, forced) in [("window", false), ("window-hung", true)] {
        let f = Fixture::new();
        let manager = ProcessManager::with_options(ProcessOptions {
            graceful_stop_timeout: Duration::from_millis(500),
            ..Default::default()
        })
        .unwrap();
        let h = manager.start(f.config(mode)).unwrap();
        ready(&h);
        h.stop().unwrap();
        let s = exited(&h);
        assert_eq!(s.state, ProcessState::Exited, "{s:?}");
        assert_eq!(s.force_terminated, forced, "{s:?}");
        if !forced {
            assert_eq!(s.exit_code, Some(0));
            assert!(
                String::from_utf8_lossy(&bytes(&h, OutputStream::Stdout))
                    .contains("WINDOW_CLOSED_GRACEFULLY")
            );
        }
    }
}

#[cfg(windows)]
#[test]
fn batch_scripts_are_rejected_before_rust_could_invoke_a_shell() {
    let f = Fixture::new();
    let manager = manager();
    let mut c = f.config("echo");
    c.java_executable = f.root.join("java.cmd");
    fs::write(&c.java_executable, b"@echo should not execute").unwrap();
    let s = exited(&manager.start(c).unwrap());
    assert_eq!(s.state, ProcessState::Failed);
    assert!(s.error.unwrap().contains("shell script"));
}
