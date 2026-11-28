pub struct FileEntry {
    pub id: u32,
    pub parent: Option<u32>,
    pub name: &'static str,
    pub folder: bool,
    pub kind: &'static str,
    pub size: &'static str,
    pub modified: &'static str,
}

macro_rules! folder {
    ($id:expr, $parent:expr, $name:expr) => {
        FileEntry {
            id: $id,
            parent: Some($parent),
            name: $name,
            folder: true,
            kind: "Folder",
            size: "—",
            modified: "Nov 26, 2026",
        }
    };
}
macro_rules! file {
    ($id:expr, $parent:expr, $name:expr, $kind:expr, $size:expr, $date:expr) => {
        FileEntry {
            id: $id,
            parent: Some($parent),
            name: $name,
            folder: false,
            kind: $kind,
            size: $size,
            modified: $date,
        }
    };
}

pub const FILES: &[FileEntry] = &[
    FileEntry {
        id: 0,
        parent: None,
        name: "Instance",
        folder: true,
        kind: "Folder",
        size: "—",
        modified: "Nov 26, 2026",
    },
    folder!(1, 0, ".minecraft"),
    folder!(2, 1, "mods"),
    folder!(3, 1, "config"),
    folder!(4, 1, "resourcepacks"),
    folder!(5, 1, "saves"),
    folder!(6, 1, "screenshots"),
    folder!(7, 1, "logs"),
    folder!(8, 1, "shaderpacks"),
    file!(9, 1, "options.txt", "Text", "4 KB", "Nov 26, 2026"),
    file!(10, 1, "servers.dat", "Data", "2 KB", "Nov 25, 2026"),
    file!(
        11,
        2,
        "amberlight-1.4.2.jar",
        "JAR",
        "384 KB",
        "Nov 24, 2026"
    ),
    file!(
        12,
        2,
        "cave-compass-2.1.0.jar",
        "JAR",
        "612 KB",
        "Nov 22, 2026"
    ),
    file!(
        13,
        2,
        "quiet-rain-1.0.3.jar",
        "JAR",
        "208 KB",
        "Nov 21, 2026"
    ),
    file!(14, 3, "amberlight.toml", "TOML", "3 KB", "Nov 26, 2026"),
    file!(15, 3, "cave-compass.json", "JSON", "2 KB", "Nov 24, 2026"),
    file!(
        16,
        4,
        "softstone-textures-1.3.zip",
        "ZIP",
        "8.2 MB",
        "Nov 23, 2026"
    ),
    folder!(17, 5, "Survival World"),
    file!(
        18,
        6,
        "2026-11-26_14.32.10.png",
        "PNG",
        "1.4 MB",
        "Nov 26, 2026"
    ),
    file!(19, 7, "latest.log", "Log", "92 KB", "Nov 26, 2026"),
    file!(
        20,
        7,
        "2026-11-25-1.log.gz",
        "Archive",
        "18 KB",
        "Nov 25, 2026"
    ),
    file!(21, 8, "sunset-shaders.zip", "ZIP", "2.1 MB", "Nov 20, 2026"),
    file!(22, 17, "level.dat", "Data", "11 KB", "Nov 26, 2026"),
];

pub fn get(id: u32) -> Option<&'static FileEntry> {
    FILES.iter().find(|entry| entry.id == id)
}
pub fn children(id: u32) -> impl Iterator<Item = &'static FileEntry> {
    FILES.iter().filter(move |entry| entry.parent == Some(id))
}
