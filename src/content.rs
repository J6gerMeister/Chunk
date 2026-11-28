#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ContentType {
    Mod,
    Modpack,
    ResourcePack,
}

pub struct InstalledContent {
    pub id: u32,
    pub kind: ContentType,
    pub name: &'static str,
    pub creator: &'static str,
    pub version: &'static str,
    pub filename: &'static str,
    pub enabled: bool,
}

pub fn mock_content() -> Vec<InstalledContent> {
    use ContentType::*;
    [
        (
            1,
            Mod,
            "Amberlight",
            "redstonefox",
            "1.4.2",
            "amberlight-1.4.2.jar",
        ),
        (
            2,
            Mod,
            "Cave Compass",
            "copperfern",
            "2.1.0",
            "cave-compass-2.1.0.jar",
        ),
        (
            3,
            Mod,
            "Quiet Rain",
            "mossbyte",
            "1.0.3",
            "quiet-rain-1.0.3.jar",
        ),
        (
            4,
            Mod,
            "Mapmaker's Tools",
            "northstar",
            "3.2.1",
            "mapmakers-tools-3.2.1.jar",
        ),
        (
            5,
            Modpack,
            "Birchwood Adventures",
            "juniperdev",
            "1.6.0",
            "birchwood-adventures-1.6.0.zip",
        ),
        (
            6,
            Modpack,
            "Deepstone Journey",
            "cavepilot",
            "2.0.4",
            "deepstone-journey-2.0.4.zip",
        ),
        (
            7,
            ResourcePack,
            "Softstone Textures",
            "pixelmoth",
            "1.3",
            "softstone-textures-1.3.zip",
        ),
        (
            8,
            ResourcePack,
            "Lantern Glow",
            "ashenleaf",
            "2.2",
            "lantern-glow-2.2.zip",
        ),
        (
            9,
            Mod,
            "Village Notes",
            "willowcode",
            "0.9.5",
            "village-notes-0.9.5.jar",
        ),
        (
            10,
            ResourcePack,
            "Cloudline",
            "skyloom",
            "1.1",
            "cloudline-1.1.zip",
        ),
        (
            11,
            Modpack,
            "Copper Horizon",
            "quietorbit",
            "1.2.3",
            "copper-horizon-1.2.3.zip",
        ),
        (
            12,
            Mod,
            "Forest Paths",
            "greenstone",
            "2.3.0",
            "forest-paths-2.3.0.jar",
        ),
    ]
    .into_iter()
    .map(
        |(id, kind, name, creator, version, filename)| InstalledContent {
            id,
            kind,
            name,
            creator,
            version,
            filename,
            enabled: true,
        },
    )
    .collect()
}
