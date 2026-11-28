#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
    Error,
    Debug,
}

impl Level {
    pub fn label(self) -> &'static str {
        match self {
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
            Self::Debug => "DEBUG",
        }
    }
}

pub struct LogEntry {
    pub timestamp: String,
    pub level: Level,
    pub message: String,
}

pub fn entries() -> Vec<LogEntry> {
    use Level::*;
    let events = [
        (Info, "Initializing instance configuration"),
        (Debug, "Preparing isolated game directory"),
        (Info, "Detected Minecraft version 1.21.8"),
        (Info, "Detected Java runtime Temurin 21.0.5"),
        (Debug, "Checking launcher arguments and memory limits"),
        (Info, "Preparing game libraries"),
        (Warn, "Optional metadata cache is unavailable; continuing"),
        (Info, "Loading installed mods"),
        (Debug, "Resolved mock mod dependencies"),
        (Info, "Loading resource packs"),
        (Warn, "One optional resource texture is missing"),
        (Info, "Starting game client"),
        (Debug, "Initializing rendering resources"),
        (Info, "Opening world Birch Valley"),
        (Info, "World data loaded successfully"),
        (Error, "Optional example resource could not be loaded"),
        (Info, "Continuing with default resource settings"),
        (Debug, "Saving world state"),
        (Info, "Shutting down game client"),
        (Info, "Game process exited normally"),
    ];
    (0..40)
        .map(|index| {
            let (level, message) = events[index % events.len()];
            let minute = 30 + index / 60;
            let second = index % 60;
            LogEntry {
                timestamp: format!("14:{minute:02}:{second:02}"),
                level,
                message: message.to_owned(),
            }
        })
        .collect()
}
