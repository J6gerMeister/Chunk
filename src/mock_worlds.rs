pub struct World {
    pub id: u32,
    pub name: &'static str,
    pub mode: &'static str,
    pub version: &'static str,
    pub last_played: &'static str,
    pub size: &'static str,
    pub multiplayer: bool,
}

pub fn worlds() -> Vec<World> {
    [
        (
            1,
            "Birch Valley",
            "Survival",
            "1.21.8",
            "Nov 26, 2026",
            "248 MB",
        ),
        (
            2,
            "Redstone Workshop",
            "Creative",
            "1.21.8",
            "Nov 23, 2026",
            "96 MB",
        ),
        (
            3,
            "Deepwater Isles",
            "Survival",
            "1.21.1",
            "Nov 18, 2026",
            "612 MB",
        ),
        (
            4,
            "Skyward Paths",
            "Adventure",
            "1.20.1",
            "Nov 12, 2026",
            "183 MB",
        ),
        (
            5,
            "Copper Ridge",
            "Hardcore",
            "1.21.8",
            "Oct 30, 2026",
            "405 MB",
        ),
        (
            6,
            "Garden Builds",
            "Creative",
            "1.21.1",
            "Oct 21, 2026",
            "127 MB",
        ),
        (
            7,
            "Lantern Coast",
            "Survival",
            "1.20.1",
            "Oct 12, 2026",
            "356 MB",
        ),
        (
            8,
            "Mossy Ruins",
            "Adventure",
            "1.21.8",
            "Sep 28, 2026",
            "221 MB",
        ),
        (
            9,
            "Snowfield Camp",
            "Survival",
            "1.21.1",
            "Sep 17, 2026",
            "319 MB",
        ),
        (
            10,
            "Mesa Foundry",
            "Creative",
            "1.20.1",
            "Sep 02, 2026",
            "154 MB",
        ),
        (
            11,
            "Hollow Forest",
            "Hardcore",
            "1.21.8",
            "Aug 20, 2026",
            "483 MB",
        ),
    ]
    .into_iter()
    .map(|(id, name, mode, version, last_played, size)| World {
        id,
        name,
        mode,
        version,
        last_played,
        size,
        multiplayer: matches!(id, 3 | 6 | 8 | 10),
    })
    .collect()
}
