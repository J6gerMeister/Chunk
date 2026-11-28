//! Minecraft process ownership, monitoring and bounded output capture. No shell,
//! authentication, launch preparation or UI logic lives here.
use super::launch::LaunchConfiguration;
use std::{
    collections::{HashMap, VecDeque},
    io,
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, Weak,
        atomic::{AtomicU8, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessState {
    Starting,
    Running,
    Stopping,
    Exited,
    Crashed,
    Failed,
}
impl ProcessState {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Starting | Self::Running | Self::Stopping)
    }
}
#[derive(Clone, Debug)]
pub struct ProcessSnapshot {
    pub account: Option<crate::accounts::AccountIdentity>,
    pub instance_id: String,
    pub version_id: String,
    pub process_id: Option<u32>,
    pub requested_at: SystemTime,
    pub started_at: Option<SystemTime>,
    pub exited_at: Option<SystemTime>,
    pub exit_code: Option<i32>,
    pub exit_signal: Option<i32>,
    pub state: ProcessState,
    pub error: Option<String>,
    pub stop_requested: bool,
    pub force_terminated: bool,
    /// False if a read failed or inherited pipes did not close after parent exit.
    pub output_complete: bool,
    /// Retains even transitions too fast for a polling consumer to observe.
    pub transitions: Vec<ProcessState>,
}
impl ProcessSnapshot {
    fn transition(&mut self, state: ProcessState) {
        if self.state != state {
            self.state = state;
            self.transitions.push(state);
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputStream {
    Stdout,
    Stderr,
}
#[derive(Clone, Debug)]
pub struct OutputChunk {
    pub sequence: u64,
    pub captured_at: SystemTime,
    pub stream: OutputStream,
    /// Raw bytes: UTF-8 characters and lines may span chunks.
    pub bytes: Vec<u8>,
}
#[derive(Clone, Debug)]
pub struct OutputSnapshot {
    pub chunks: Vec<OutputChunk>,
    pub next_sequence: u64,
    pub first_retained_sequence: u64,
    pub dropped_bytes: u64,
    pub retained_bytes: usize,
    /// No more output will be appended, including after capture failures.
    pub closed: bool,
}
struct OutputBuffer {
    chunks: VecDeque<OutputChunk>,
    bytes: usize,
    next: u64,
    dropped: u64,
    capacity: usize,
    entries: usize,
    closed: bool,
}
impl OutputBuffer {
    fn append(&mut self, stream: OutputStream, bytes: &[u8]) {
        let skip = bytes.len().saturating_sub(self.capacity);
        self.dropped = self.dropped.saturating_add(skip as u64);
        let bytes = &bytes[skip..];
        while self.bytes + bytes.len() > self.capacity || self.chunks.len() >= self.entries {
            if let Some(old) = self.chunks.pop_front() {
                self.bytes -= old.bytes.len();
                self.dropped = self.dropped.saturating_add(old.bytes.len() as u64);
            } else {
                break;
            }
        }
        self.chunks.push_back(OutputChunk {
            sequence: self.next,
            captured_at: SystemTime::now(),
            stream,
            bytes: bytes.to_vec(),
        });
        self.bytes += bytes.len();
        self.next = self.next.saturating_add(1);
    }
    fn snapshot(&self, after: Option<u64>) -> OutputSnapshot {
        OutputSnapshot {
            chunks: self
                .chunks
                .iter()
                .filter(|c| after.is_none_or(|s| c.sequence > s))
                .cloned()
                .collect(),
            next_sequence: self.next,
            first_retained_sequence: self.chunks.front().map_or(self.next, |c| c.sequence),
            dropped_bytes: self.dropped,
            retained_bytes: self.bytes,
            closed: self.closed,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ProcessOptions {
    pub log_capacity_bytes: usize,
    pub log_capacity_chunks: usize,
    pub graceful_stop_timeout: Duration,
    /// Bounds draining if descendants keep the child's output handles open.
    pub output_drain_timeout: Duration,
}
impl Default for ProcessOptions {
    fn default() -> Self {
        Self {
            log_capacity_bytes: 1024 * 1024,
            log_capacity_chunks: 4096,
            graceful_stop_timeout: Duration::from_secs(3),
            output_drain_timeout: Duration::from_secs(1),
        }
    }
}
struct Entry {
    account_expiry: Option<u64>,
    secret: String,
    redactors: Mutex<[super::redaction::Redactor; 2]>,
    snapshot: Mutex<ProcessSnapshot>,
    output: Mutex<OutputBuffer>,
    /// Monotonic: 0 = run, 1 = graceful stop, 2 = force termination.
    control: AtomicU8,
}
fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(|e| e.into_inner())
}
impl Entry {
    fn request_stop(&self, force: bool) -> Result<(), String> {
        let mut snapshot = lock(&self.snapshot);
        if !snapshot.state.is_active() {
            return Err("This instance has no active process".into());
        }
        self.control
            .fetch_max(if force { 2 } else { 1 }, Ordering::Release);
        snapshot.stop_requested = true;
        snapshot.transition(ProcessState::Stopping);
        Ok(())
    }
    fn error(&self, message: String) {
        lock(&self.snapshot).error = Some(if self.secret.is_empty() {
            message
        } else {
            message.replace(&self.secret, "[REDACTED]")
        });
    }
}

/// Handles remain valid after a retry or manager removal, retaining that run's logs.
#[derive(Clone)]
pub struct ProcessHandle {
    entry: Arc<Entry>,
}
impl ProcessHandle {
    /// Identity of a single run, including before a PID exists and after a retry.
    pub fn same_run(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.entry, &other.entry)
    }
    pub fn snapshot(&self) -> ProcessSnapshot {
        lock(&self.entry.snapshot).clone()
    }
    /// Sequence numbers merge observed stream arrival order. Cross-stream write
    /// ordering cannot be reconstructed from two independent OS pipes.
    pub fn output_since(&self, after_sequence: Option<u64>) -> OutputSnapshot {
        lock(&self.entry.output).snapshot(after_sequence)
    }
    pub fn stop(&self) -> Result<(), String> {
        self.entry.request_stop(false)
    }
    pub fn terminate(&self) -> Result<(), String> {
        self.entry.request_stop(true)
    }
}

struct ManagerInner {
    processes: Mutex<HashMap<String, Arc<Entry>>>,
    options: ProcessOptions,
}
impl Drop for ManagerInner {
    fn drop(&mut self) {
        // Nonblocking shutdown. Workers retain ownership until children are reaped
        // and pipes closed; dropping the last manager never orphans its children.
        for entry in lock(&self.processes).values() {
            let _ = entry.request_stop(true);
        }
    }
}
#[derive(Clone)]
pub struct ProcessManager {
    inner: Arc<ManagerInner>,
}
static ACTIVE: OnceLock<Mutex<HashMap<String, Weak<Entry>>>> = OnceLock::new();
impl Default for ProcessManager {
    fn default() -> Self {
        Self::with_options(ProcessOptions::default()).expect("Default process options are valid")
    }
}
impl ProcessManager {
    pub fn with_options(options: ProcessOptions) -> Result<Self, String> {
        if options.log_capacity_bytes == 0
            || options.log_capacity_chunks == 0
            || options.output_drain_timeout.is_zero()
        {
            return Err("Process output capacities and drain timeout must be positive".into());
        }
        if Instant::now()
            .checked_add(options.graceful_stop_timeout)
            .is_none()
        {
            return Err("Graceful stop timeout is too large".into());
        }
        Ok(Self {
            inner: Arc::new(ManagerInner {
                processes: Mutex::new(HashMap::new()),
                options,
            }),
        })
    }
    /// Reserves the stable ID synchronously, then validates/spawns/monitors on a
    /// worker. Startup errors appear on the returned handle as Failed.
    pub fn start(&self, configuration: LaunchConfiguration) -> Result<ProcessHandle, String> {
        self.start_inner(configuration, None, None, String::new())
    }
    pub(crate) fn start_authenticated(
        &self,
        configuration: LaunchConfiguration,
        account: crate::accounts::AccountIdentity,
        expires: u64,
        secret: String,
    ) -> Result<ProcessHandle, String> {
        self.start_inner(configuration, Some(account), Some(expires), secret)
    }
    fn start_inner(
        &self,
        configuration: LaunchConfiguration,
        account: Option<crate::accounts::AccountIdentity>,
        expires: Option<u64>,
        secret: String,
    ) -> Result<ProcessHandle, String> {
        let id = &configuration.instance_id;
        if id.trim().is_empty() || id.contains('\0') {
            return Err("Instance ID is missing or invalid".into());
        }
        let options = self.inner.options.clone();
        let entry = Arc::new(Entry {
            account_expiry: expires,
            redactors: Mutex::new([
                super::redaction::Redactor::new(&secret),
                super::redaction::Redactor::new(&secret),
            ]),
            secret,
            snapshot: Mutex::new(ProcessSnapshot {
                account,
                instance_id: id.clone(),
                version_id: configuration.version_id.clone(),
                process_id: None,
                requested_at: SystemTime::now(),
                started_at: None,
                exited_at: None,
                exit_code: None,
                exit_signal: None,
                state: ProcessState::Starting,
                error: None,
                stop_requested: false,
                force_terminated: false,
                output_complete: false,
                transitions: vec![ProcessState::Starting],
            }),
            output: Mutex::new(OutputBuffer {
                chunks: VecDeque::new(),
                bytes: 0,
                next: 0,
                dropped: 0,
                capacity: options.log_capacity_bytes,
                entries: options.log_capacity_chunks,
                closed: false,
            }),
            control: AtomicU8::new(0),
        });
        {
            let mut active = lock(ACTIVE.get_or_init(|| Mutex::new(HashMap::new())));
            active.retain(|_, entry| {
                entry
                    .upgrade()
                    .is_some_and(|e| lock(&e.snapshot).state.is_active())
            });
            if active.contains_key(id) {
                return Err(format!("Instance {id} already has an active process"));
            }
            active.insert(id.clone(), Arc::downgrade(&entry));
        }
        lock(&self.inner.processes).insert(id.clone(), entry.clone());
        let worker = entry.clone();
        if let Err(error) = std::thread::Builder::new()
            .name("chunk-minecraft-process".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    supervise(configuration, &worker, &options)
                }))
                .unwrap_or_else(|_| {
                    Err("Minecraft process worker panicked during execution".into())
                });
                if let Err(error) = result {
                    worker.error(error);
                    finish(&worker, ProcessState::Failed);
                }
            })
        {
            let error = format!("Could not create process worker: {error}");
            entry.error(error.clone());
            finish(&entry, ProcessState::Failed);
            return Err(error);
        }
        Ok(ProcessHandle { entry })
    }
    pub fn handle(&self, instance_id: &str) -> Option<ProcessHandle> {
        lock(&self.inner.processes)
            .get(instance_id)
            .cloned()
            .map(|entry| ProcessHandle { entry })
    }
    pub fn is_running(&self, instance_id: &str) -> bool {
        self.handle(instance_id)
            .is_some_and(|h| h.snapshot().state.is_active())
    }
    pub fn snapshots(&self) -> Vec<ProcessSnapshot> {
        lock(&self.inner.processes)
            .values()
            .map(|e| lock(&e.snapshot).clone())
            .collect()
    }
    pub fn stop(&self, instance_id: &str) -> Result<(), String> {
        self.handle(instance_id)
            .ok_or("Unknown instance process")?
            .stop()
    }
    pub fn terminate(&self, instance_id: &str) -> Result<(), String> {
        self.handle(instance_id)
            .ok_or("Unknown instance process")?
            .terminate()
    }
    /// Terminal runs/logs remain available until forgotten or replaced by a retry.
    pub fn forget(&self, instance_id: &str) -> Result<(), String> {
        let mut entries = lock(&self.inner.processes);
        if entries
            .get(instance_id)
            .is_some_and(|e| lock(&e.snapshot).state.is_active())
        {
            return Err("Cannot forget an active process".into());
        }
        entries.remove(instance_id);
        Ok(())
    }
}

fn finish(entry: &Entry, state: ProcessState) {
    lock(&entry.output).closed = true;
    let mut snapshot = lock(&entry.snapshot);
    snapshot.exited_at.get_or_insert_with(SystemTime::now);
    snapshot.transition(state);
}
fn record_exit(entry: &Entry, status: ExitStatus) {
    let mut snapshot = lock(&entry.snapshot);
    snapshot.exit_code = status.code();
    snapshot.exited_at = Some(SystemTime::now());
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        snapshot.exit_signal = status.signal();
    }
}
struct OwnedChild<'a> {
    child: Child,
    reaped: bool,
    entry: &'a Entry,
}
impl Drop for OwnedChild<'_> {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.child.kill();
            match self.child.wait() {
                Ok(status) => record_exit(self.entry, status),
                Err(error) => self.entry.error(format!("Could not reap process: {error}")),
            }
        }
    }
}
fn supervise(
    configuration: LaunchConfiguration,
    entry: &Entry,
    options: &ProcessOptions,
) -> Result<(), String> {
    configuration.validate_command()?;
    if entry
        .account_expiry
        .is_some_and(|expiry| expiry <= crate::accounts::now() + 60)
    {
        return Err("Minecraft authentication expired. Open Accounts and refresh sign-in.".into());
    }
    if entry.control.load(Ordering::Acquire) != 0 {
        lock(&entry.snapshot).output_complete = true;
        finish(entry, ProcessState::Exited);
        return Ok(());
    }
    if !configuration.java_executable.is_file() {
        return Err(format!(
            "Java executable is unavailable: {}",
            configuration.java_executable.display()
        ));
    }
    if !configuration.working_directory.is_dir() {
        return Err(format!(
            "Game working directory is unavailable: {}",
            configuration.working_directory.display()
        ));
    }
    let mut command = Command::new(&configuration.java_executable);
    command
        .args(&configuration.arguments)
        .current_dir(&configuration.working_directory)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    } // CREATE_NO_WINDOW
    let child = command.spawn().map_err(|e| {
        format!(
            "Could not start Java executable {}: {e}",
            configuration.java_executable.display()
        )
    })?;
    let mut owned = OwnedChild {
        child,
        reaped: false,
        entry,
    };
    {
        let mut snapshot = lock(&entry.snapshot);
        snapshot.process_id = Some(owned.child.id());
        snapshot.started_at = Some(SystemTime::now());
        snapshot.transition(if entry.control.load(Ordering::Acquire) == 0 {
            ProcessState::Running
        } else {
            ProcessState::Stopping
        });
    }
    let mut stdout = owned.child.stdout.take();
    let mut stderr = owned.child.stderr.take();
    if stdout.is_none() || stderr.is_none() {
        return Err("Process output pipes were not created".into());
    }
    let mut grace_deadline = None;
    let mut force_sent = false;
    let mut retry_kill = Instant::now();
    let mut exited = None;
    loop {
        // Alternate bounded reads so either stream can make progress under load.
        let activity = capture(&mut stdout, OutputStream::Stdout, entry)?
            | capture(&mut stderr, OutputStream::Stderr, entry)?;
        if exited.is_none() {
            if let Some(status) = owned
                .child
                .try_wait()
                .map_err(|e| format!("Could not monitor process: {e}"))?
            {
                owned.reaped = true;
                record_exit(entry, status);
                exited = Some((status, Instant::now()));
            } else {
                let control = entry.control.load(Ordering::Acquire);
                if control == 1 && grace_deadline.is_none() {
                    let sent = match platform::graceful_stop(owned.child.id()) {
                        Ok(sent) => sent,
                        Err(error) => {
                            entry.error(format!(
                                "Graceful stop failed; attempting force termination: {error}"
                            ));
                            false
                        }
                    };
                    grace_deadline = Some(if sent {
                        Instant::now() + options.graceful_stop_timeout
                    } else {
                        Instant::now()
                    });
                }
                let force = control == 2
                    || grace_deadline.is_some_and(|deadline| Instant::now() >= deadline);
                if force && !force_sent && Instant::now() >= retry_kill {
                    match owned.child.kill() {
                        Ok(()) => {
                            force_sent = true;
                            lock(&entry.snapshot).force_terminated = true;
                        }
                        Err(error) => {
                            entry.error(format!("Force termination failed: {error}"));
                            retry_kill = Instant::now() + Duration::from_millis(250);
                        }
                    }
                }
            }
        }
        if let Some((status, exit_time)) = exited {
            if stdout.is_none() && stderr.is_none() {
                lock(&entry.snapshot).output_complete = true;
            } else if exit_time.elapsed() < options.output_drain_timeout {
                if !activity {
                    std::thread::sleep(Duration::from_millis(5));
                }
                continue;
            } else {
                entry.error("Process exited but output pipes remained open; capture stopped after the drain timeout".into());
            }
            // Close all OS pipe handles before publishing the terminal state.
            drop(stdout.take());
            drop(stderr.take());
            let stopped = lock(&entry.snapshot).stop_requested;
            if !status.success() && !stopped {
                let mut snapshot = lock(&entry.snapshot);
                if snapshot.error.is_none() {
                    snapshot.error =
                        Some(format!("Java process terminated unexpectedly: {status}"));
                }
            }
            finish(
                entry,
                if status.success() || stopped {
                    ProcessState::Exited
                } else {
                    ProcessState::Crashed
                },
            );
            return Ok(());
        }
        if !activity {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

fn capture<P: platform::Pipe>(
    pipe: &mut Option<P>,
    stream: OutputStream,
    entry: &Entry,
) -> Result<bool, String> {
    let Some(reader) = pipe.as_mut() else {
        return Ok(false);
    };
    let mut bytes = [0; 8192];
    match platform::read_available(reader, &mut bytes) {
        Ok(Some(0)) => {
            let index = if stream == OutputStream::Stdout { 0 } else { 1 };
            let sanitized = lock(&entry.redactors)[index].push(&[], true);
            if !sanitized.is_empty() {
                lock(&entry.output).append(stream, &sanitized);
            }
            pipe.take();
            Ok(false)
        }
        Ok(Some(count)) => {
            let index = if stream == OutputStream::Stdout { 0 } else { 1 };
            let sanitized = lock(&entry.redactors)[index].push(&bytes[..count], false);
            if !sanitized.is_empty() {
                lock(&entry.output).append(stream, &sanitized);
            }
            Ok(true)
        }
        Ok(None) => Ok(false),
        Err(error)
            if error.kind() == io::ErrorKind::Interrupted
                || error.kind() == io::ErrorKind::WouldBlock =>
        {
            Ok(false)
        }
        Err(error) => Err(format!("Could not capture {stream:?}: {error}")),
    }
}

#[path = "process_platform.rs"]
mod platform;
#[cfg(test)]
#[path = "tests/process.rs"]
mod tests;
