//! View state for one native logs window. Histories remain owned by ProcessHandle;
//! closing or selecting output has no process-control path.
use crate::minecraft::process::{OutputChunk, OutputStream, ProcessHandle, ProcessState};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard},
    time::SystemTime,
};
pub const MAX_ROWS: usize = 8192;
const MAX_LINE_BYTES: usize = 4096;
#[derive(Clone)]
pub struct LogSource {
    pub instance_id: String,
    pub name: String,
    pub handle: ProcessHandle,
}
pub struct RunView {
    pub source: LogSource,
    pub search: String,
    pub auto_scroll: bool,
    pub clear_before: u64,
    last_notified: ProcessState,
}
impl RunView {
    fn new(source: LogSource) -> Self {
        let last_notified = source.handle.snapshot().state;
        Self {
            source,
            search: String::new(),
            auto_scroll: true,
            clear_before: 0,
            last_notified,
        }
    }
    pub fn clear_visible(&mut self) {
        self.clear_before = self.source.handle.output_since(None).next_sequence;
    }
    pub fn rows(&self) -> LogRows {
        let output = self
            .source
            .handle
            .output_since(self.clear_before.checked_sub(1));
        let mut rows = project(&output.chunks);
        rows.dropped_bytes = output.dropped_bytes;
        let search = self.search.to_lowercase();
        if !search.is_empty() {
            rows.lines
                .retain(|line| line.text.to_lowercase().contains(&search));
        }
        rows
    }
}
#[derive(Default)]
pub struct WindowState {
    pub open: bool,
    pub focus_requested: bool,
    pub selected: Option<String>,
    pub runs: BTreeMap<String, RunView>,
}
impl WindowState {
    /// Newly handed-off process requests open once, including quick failures.
    /// Old terminal handles never reopen a window the user closed.
    pub fn sync(&mut self, sources: Vec<LogSource>) -> Vec<String> {
        let mut events = vec![];
        self.runs
            .retain(|id, _| sources.iter().any(|s| &s.instance_id == id));
        for source in sources {
            let snapshot = source.handle.snapshot();
            let is_new = self
                .runs
                .get(&source.instance_id)
                .is_none_or(|r| !r.source.handle.same_run(&source.handle));
            if is_new {
                self.open = true;
                self.focus_requested = true;
                self.selected = Some(source.instance_id.clone());
                events.push(format!(
                    "{}: Minecraft process {:?}",
                    source.name, snapshot.state
                ));
                self.runs
                    .insert(source.instance_id.clone(), RunView::new(source));
            } else if let Some(run) = self.runs.get_mut(&source.instance_id) {
                run.source.name = source.name;
                if run.last_notified != snapshot.state {
                    events.push(format!(
                        "{}: Minecraft process {:?}{}",
                        run.source.name,
                        snapshot.state,
                        snapshot
                            .exit_code
                            .map(|c| format!(" (exit code {c})"))
                            .unwrap_or_default()
                    ));
                    run.last_notified = snapshot.state;
                }
            }
        }
        if self
            .selected
            .as_ref()
            .is_none_or(|id| !self.runs.contains_key(id))
        {
            self.selected = self.runs.keys().next().cloned();
        }
        events
    }
    pub fn has_active(&self) -> bool {
        self.runs
            .values()
            .any(|r| r.source.handle.snapshot().state.is_active())
    }
    /// Opening is independent of process activity. Prefer the requested instance,
    /// preserve the inspected history, or leave selection empty for the empty state.
    pub fn request_open(&mut self, preferred: Option<&str>) {
        let selected = preferred
            .filter(|id| self.runs.contains_key(*id))
            .map(str::to_owned)
            .or_else(|| {
                self.selected
                    .as_ref()
                    .filter(|id| self.runs.contains_key(*id))
                    .cloned()
            })
            .or_else(|| {
                self.runs
                    .iter()
                    .find(|(_, run)| run.source.handle.snapshot().state.is_active())
                    .map(|(id, _)| id.clone())
            })
            .or_else(|| self.runs.keys().next().cloned());
        self.selected = selected;
        self.open = true;
        self.focus_requested = true;
    }
    pub fn close(&mut self) {
        self.open = false;
        self.focus_requested = false;
    }
}
#[derive(Clone, Default)]
pub struct MinecraftLogs {
    pub(super) state: Arc<Mutex<WindowState>>,
}
impl MinecraftLogs {
    pub fn state(&self) -> MutexGuard<'_, WindowState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn sync(&self, sources: Vec<LogSource>) -> Vec<String> {
        self.state().sync(sources)
    }
}

pub struct LogLine {
    pub timestamp: SystemTime,
    pub stream: OutputStream,
    pub text: String,
    pub sequence: u64,
    order: u64,
}
pub struct LogRows {
    pub lines: Vec<LogLine>,
    pub dropped_bytes: u64,
    pub omitted_rows: usize,
}
struct Partial {
    bytes: Vec<u8>,
    timestamp: SystemTime,
    sequence: u64,
    order: u64,
}
/// Lines are assembled per stream, then ordered by first observed bytes. Arbitrary
/// interleaving between independent pipes cannot recover the original write order.
pub fn project(chunks: &[OutputChunk]) -> LogRows {
    let mut pending: [Option<Partial>; 2] = [None, None];
    let mut lines = VecDeque::new();
    let mut omitted = 0;
    let mut order = 0;
    fn finish(
        pending: &mut Option<Partial>,
        stream: OutputStream,
        lines: &mut VecDeque<LogLine>,
        omitted: &mut usize,
    ) {
        if let Some(p) = pending.take() {
            let text = String::from_utf8_lossy(&p.bytes).replace('\r', "");
            lines.push_back(LogLine {
                timestamp: p.timestamp,
                stream,
                text,
                sequence: p.sequence,
                order: p.order,
            });
            if lines.len() > MAX_ROWS {
                lines.pop_front();
                *omitted += 1;
            }
        }
    }
    for chunk in chunks {
        let stream = match chunk.stream {
            OutputStream::Stdout => 0,
            OutputStream::Stderr => 1,
        };
        for &byte in &chunk.bytes {
            let p = pending[stream].get_or_insert_with(|| {
                let p = Partial {
                    bytes: Vec::new(),
                    timestamp: chunk.captured_at,
                    sequence: chunk.sequence,
                    order,
                };
                order += 1;
                p
            });
            if byte != b'\n' {
                p.bytes.push(byte);
            }
            let full = p.bytes.len() >= MAX_LINE_BYTES
                && !matches!(std::str::from_utf8(&p.bytes),Err(error) if error.error_len().is_none());
            if byte == b'\n' || full {
                finish(&mut pending[stream], chunk.stream, &mut lines, &mut omitted);
            }
        }
    }
    finish(
        &mut pending[0],
        OutputStream::Stdout,
        &mut lines,
        &mut omitted,
    );
    finish(
        &mut pending[1],
        OutputStream::Stderr,
        &mut lines,
        &mut omitted,
    );
    let mut lines: Vec<_> = lines.into_iter().collect();
    lines.sort_by_key(|line| (line.sequence, line.order));
    LogRows {
        lines,
        dropped_bytes: 0,
        omitted_rows: omitted,
    }
}

#[cfg(test)]
#[path = "tests/minecraft_logs.rs"]
mod tests;
