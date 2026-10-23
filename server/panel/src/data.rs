//! What the panel knows about the game, read from the server's data folder: each client
//! build's profile and event layouts, the names of loadouts and abilities, and the store
//! item categories a host can unlock.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

pub struct Build {
    pub app_build_id: String,
    /// "Season 3" for the folder season3.
    pub season: String,
    pub default_port: u16,
    /// Named events (build.json keys) by name.
    pub events: BTreeMap<String, u16>,
    pub names: HashMap<u16, String>,
    /// The serializer's field layout of each event, one line per delimiter.
    pub schemas: HashMap<u16, String>,
}

impl Build {
    pub fn name(&self, delimiter: u16) -> String {
        self.names.get(&delimiter).cloned().unwrap_or_else(|| format!("#{delimiter}"))
    }

    /// A delimiter, or the delimiter of a named event.
    pub fn delimiter(&self, event: &str) -> Option<u16> {
        event.parse().ok().or_else(|| self.events.iter().find(|(name, _)| name.eq_ignore_ascii_case(event)).map(|(_, &d)| d))
    }
}

#[derive(Default)]
pub struct Content {
    /// Display names of content GUIDs: Practice loadouts and abilities.
    pub names: HashMap<String, String>,
    /// Store item category -> number of distinct items in the builds' store-items.json.
    pub store: BTreeMap<String, usize>,
    /// Distinct unreleased placeholder items among them.
    pub unreleased: usize,
}

/// A package carries its own data folder; a source checkout uses the repository's
/// (as server/start_services.cjs decides).
pub fn folder(server: &Path) -> PathBuf {
    let packaged = server.join("data");
    if packaged.is_dir() { packaged } else { server.join("..").join("data") }
}

fn read_json(path: &Path) -> Result<Value, String> {
    let text = fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
    serde_json::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))
}

/// Builds by folder name.
pub fn builds(data: &Path) -> Result<BTreeMap<String, Build>, String> {
    let folders = fs::read_dir(data.join("builds")).map_err(|error| format!("{}: {error}", data.join("builds").display()))?;
    let mut builds = BTreeMap::new();
    for folder in folders {
        let folder = folder.map_err(|error| error.to_string())?.path();
        if folder.is_dir() {
            let name = folder.file_name().expect("build folder").to_string_lossy().into_owned();
            let build = read(&folder, &name)?;
            builds.insert(name, build);
        }
    }
    Ok(builds)
}

fn read(folder: &Path, name: &str) -> Result<Build, String> {
    let profile = read_json(&folder.join("build.json"))?;
    let events: BTreeMap<String, u16> = profile["events"].as_object().ok_or("build.json has no events")?.iter()
        .filter_map(|(name, delimiter)| Some((name.clone(), u16::try_from(delimiter.as_u64()?).ok()?))).collect();
    let names = events.iter().map(|(name, &delimiter)| (delimiter, name.clone())).collect();
    let layouts = folder.join("event-schemas.txt");
    let schemas = schemas(&fs::read_to_string(&layouts).map_err(|error| format!("{}: {error}", layouts.display()))?);
    Ok(Build {
        app_build_id: profile["appBuildId"].as_str().ok_or("build.json has no appBuildId")?.to_owned(),
        season: name.strip_prefix("season").map_or_else(|| name.to_owned(), |number| format!("Season {number}")),
        default_port: profile["defaultPort"].as_u64().and_then(|port| u16::try_from(port).ok()).ok_or("build.json has no defaultPort")?,
        events,
        names,
        schemas,
    })
}

pub fn content(data: &Path) -> Result<Content, String> {
    let mut names = HashMap::new();
    let loadouts = read_json(&data.join("content/practice-loadouts.json"))?;
    for loadout in loadouts["loadouts"].as_array().into_iter().flatten() {
        if let (Some(id), Some(name)) = (loadout["id"].as_str(), loadout["name"].as_str()) {
            names.insert(id.to_owned(), name.to_owned());
        }
    }
    let abilities = data.join("content/abilities");
    for file in fs::read_dir(&abilities).map_err(|error| format!("{}: {error}", abilities.display()))? {
        let ability = read_json(&file.map_err(|error| error.to_string())?.path())?;
        if let (Some(id), Some(name)) = (ability["item"].as_str(), ability["name"].as_str()) {
            names.insert(id.to_owned(), name.to_owned());
        }
    }
    let mut store: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut unreleased = BTreeSet::new();
    let folder = data.join("builds");
    for build in fs::read_dir(&folder).map_err(|error| format!("{}: {error}", folder.display()))? {
        let items = read_json(&build.map_err(|error| error.to_string())?.path().join("store-items.json"))?;
        for item in items["items"].as_array().into_iter().flatten() {
            if let (Some(category), Some(id)) = (item["category"].as_str(), item["store"].as_str()) {
                store.entry(category.to_owned()).or_default().insert(id.to_owned());
                if item["unreleased"].as_bool() == Some(true) {
                    unreleased.insert(id.to_owned());
                }
            }
        }
    }
    Ok(Content { names, store: store.into_iter().map(|(category, items)| (category, items.len())).collect(),
        unreleased: unreleased.len() })
}

fn schemas(text: &str) -> HashMap<u16, String> {
    text.lines().filter(|line| !line.starts_with('#'))
        .filter_map(|line| {
            let (delimiter, layout) = line.split_once('\t')?;
            Some((delimiter.parse().ok()?, layout.replace('\t', "  ")))
        })
        .collect()
}

/// Message opcodes of a hex frame sequence (varint length << 1 | control, varint opcode, body).
pub fn opcodes(hex: &str) -> Vec<u16> {
    let Some(bytes) = decode_hex(hex) else { return Vec::new() };
    let mut opcodes = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let Some((header, length)) = varint(&bytes[at..]) else { break };
        let start = at + length;
        let end = start + (header >> 1) as usize;
        let Some((opcode, _)) = bytes.get(start..end).and_then(varint) else { break };
        opcodes.push(opcode as u16);
        at = end;
    }
    opcodes
}

fn varint(bytes: &[u8]) -> Option<(u64, usize)> {
    let mut value = 0u64;
    for (index, byte) in bytes.iter().enumerate().take(10) {
        value |= u64::from(byte & 0x7f) << (7 * index);
        if byte & 0x80 == 0 {
            return Some((value, index + 1));
        }
    }
    None
}

fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    (0..hex.len()).step_by(2).map(|at| u8::from_str_radix(hex.get(at..at + 2)?, 16).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repository_data() -> PathBuf {
        folder(Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap())
    }

    #[test]
    fn frames_name_their_opcodes() {
        // Two frames: opcode 17 with a 2-byte body, then opcode 300 (two-byte varint) without one.
        assert_eq!(opcodes("0611010204ac02"), [17, 300]);
        assert!(opcodes("zz").is_empty());
        assert_eq!(opcodes("0611"), Vec::<u16>::new(), "a truncated frame ends the list");
    }

    #[test]
    fn schemas_are_keyed_by_delimiter() {
        let schemas = schemas("# delimiter\n3\t80\ts2c\tid:16\n");
        assert_eq!(schemas[&3], "80  s2c  id:16");
    }

    #[test]
    fn every_build_profile_and_content_name_loads() {
        let builds = builds(&repository_data()).unwrap();
        assert_eq!(builds["season3"].season, "Season 3");
        assert_eq!(builds["season3"].app_build_id, "main_1963");
        for build in builds.values() {
            let delimiter = build.delimiter("healthSnapshot").unwrap();
            assert_eq!(build.delimiter("HEALTHSNAPSHOT"), Some(delimiter));
            assert!(build.schemas.contains_key(&delimiter));
        }
        let content = content(&repository_data()).unwrap();
        assert_eq!(content.names["EC556D615F737E2800030008DA78AECE"], "M4A1 / M9 / Frag Grenade");
        assert_eq!(content.names["2736EF8C5E72F0C50003224BF99271FD"], "Mag Barrier");
        assert!(content.store["WeaponSkins"] > 1000);
    }
}
