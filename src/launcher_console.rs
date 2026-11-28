//! Launcher diagnostics only. This buffer deliberately has no process-output API.
use std::{
    collections::VecDeque,
    time::{SystemTime, UNIX_EPOCH},
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Info,
    Error,
}
pub struct Diagnostic {
    pub time: SystemTime,
    pub level: Level,
    pub message: String,
}
#[derive(Default)]
pub struct LauncherConsole {
    entries: VecDeque<Diagnostic>,
    bytes: usize,
}
impl LauncherConsole {
    pub fn push(&mut self, level: Level, message: impl Into<String>) {
        let mut message = message.into();
        let mut end = message.len().min(4096);
        while !message.is_char_boundary(end) {
            end -= 1;
        }
        message.truncate(end);
        self.bytes += message.len();
        self.entries.push_back(Diagnostic {
            time: SystemTime::now(),
            level,
            message,
        });
        while self.entries.len() > 512 || self.bytes > 64 * 1024 {
            if let Some(old) = self.entries.pop_front() {
                self.bytes -= old.message.len();
            }
        }
    }
    pub fn entries(&self) -> impl Iterator<Item = &Diagnostic> {
        self.entries.iter()
    }
}
pub fn timestamp(time: SystemTime) -> String {
    let elapsed = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let seconds = elapsed.as_secs() % 86400;
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60,
        elapsed.subsec_millis()
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn diagnostics_are_real_bounded_messages_with_timestamps() {
        let mut console = LauncherConsole::default();
        for _ in 0..1000 {
            console.push(Level::Info, "launcher event".repeat(100));
        }
        assert!(console.entries.len() <= 512);
        assert!(console.bytes <= 64 * 1024);
        assert_eq!(
            timestamp(UNIX_EPOCH + std::time::Duration::from_millis(3723004)),
            "01:02:03.004"
        );
    }
}
