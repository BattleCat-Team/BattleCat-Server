//! Game content shared by every build, read from data/content at startup: factions,
//! characters, Practice loadouts, weapons, abilities and gadgets.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;

use anyhow::Context;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::wire::Id;

/// The abilities a faction offers (skill slot 3, one is chosen), its ultimate (slot 4) and
/// its passive talents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Faction {
    pub abilities: Vec<Id>,
    pub ultimate: Id,
    pub talents: Vec<Talent>,
}

/// A passive faction trait. Its script applies the bonuses and drawbacks in the client;
/// a talent without one only has a native bonus list, which is not reconstructed yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct Talent {
    pub id: Id,
    pub script: Option<Id>,
}

impl Faction {
    /// The requested ability when this faction offers it, otherwise its first ability.
    pub fn ability(&self, requested: Id) -> Option<Id> {
        self.abilities.iter().copied().find(|&ability| ability == requested).or(self.abilities.first().copied())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Character {
    pub faction: i32,
    /// Confirm its selection (FactionUpdate kind 7), then grant and equip it.
    pub default_outfit: Option<Id>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadoutWeapon {
    pub item_type: Id,
    pub modifiers: Vec<Id>,
}

/// A preset loadout's weapons and gadget, as the client lists them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loadout {
    pub id: Id,
    pub primary: LoadoutWeapon,
    pub secondary: LoadoutWeapon,
    pub gadget: Option<Id>,
}

/// Rounds per clip and starting reserve of a weapon item type, without attachments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ammo {
    pub clip: i32,
    pub reserve: i32,
}

impl Ammo {
    /// Ammunition with attachments: the magazine bonus changes the clip, and the reserve keeps
    /// its number of clips. Live: an M4A1 with Quick Mag (+5) reloads to 35 rounds, and the
    /// client's own preview of that weapon holds 35 / 140 instead of 30 / 120.
    pub fn with_magazine(self, bonus: i32) -> Option<Self> {
        let clip = self.clip.checked_add(bonus).filter(|clip| *clip > 0)?;
        (self.clip > 0 && self.reserve % self.clip == 0)
            .then(|| Self { clip, reserve: self.reserve / self.clip * clip })
    }
}

/// An attachment fits the socket whose tag it lists; the client drops an attachment sent
/// for any other socket.
#[derive(Debug, Deserialize)]
pub struct Attachment {
    tags: HashSet<u32>,
    /// Flat magazine-capacity bonus.
    #[serde(default)]
    pub magazine: i32,
}

/// The module an ability needs to pass the client's readiness check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct Module {
    pub id: Id,
    pub socket: i32,
}

/// How the server runs an ability or gadget; see docs/abilities.md.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Mechanic {
    ThrownImpact(ThrownImpact),
    DeployedNpc(DeployedNpc),
    EquippedTimed(EquippedTimed),
}

/// A grenade whose native impact graph keeps it on the ground and explodes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThrownImpact {
    pub impact_script: Id,
    pub variant: u8,
    pub max_fuse_ms: i64,
}

/// A thrown device that becomes an owned NPC for a limited time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeployedNpc {
    /// Inherited by the deployment graph as its HUD resource.
    pub equip_script: Id,
    pub deploy_script: Id,
    pub npc_template: Id,
    /// The deployment graph's SpawnNPC node, which receives the spawned UID.
    pub spawn_node: i32,
    pub lifetime_ms: u64,
    pub max_flight_ms: i64,
}

/// An ultimate the client equips and the server drains over its duration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EquippedTimed {
    pub equip_script: Id,
    pub duration_ms: u64,
    /// Native ultimate charge capacity.
    pub charge: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct Spawn {
    pub position: [f32; 3],
    pub angle: f32,
}

/// The map that hosts the Practice Zone and its entry spawn after the loadout menu.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PracticeZone {
    pub map: Id,
    pub spawn: Spawn,
    pub refill_script: Id,
}

/// An ability, ultimate or gadget. Unknown modules and unreconstructed mechanics are absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct Ability {
    pub item: Id,
    pub module: Option<Module>,
    pub mechanic: Option<Mechanic>,
}

#[derive(Debug)]
pub struct Content {
    maps: HashMap<String, Id>,
    pub practice_zone: PracticeZone,
    pub factions: HashMap<i32, Faction>,
    pub characters: HashMap<Id, Character>,
    pub loadouts: Vec<Loadout>,
    ammo: HashMap<Id, Ammo>,
    /// Socket tag per socket index of each weapon; None for an untyped socket.
    sockets: HashMap<Id, Vec<Option<u32>>>,
    attachments: HashMap<Id, Attachment>,
    abilities: HashMap<Id, Ability>,
}

impl Content {
    /// A map by name, or any map by its 32-digit GUID.
    pub fn map(&self, name_or_guid: &str) -> anyhow::Result<Id> {
        match self.maps.get(name_or_guid) {
            Some(&id) => Ok(id),
            None => Id::from_guid(name_or_guid).context("unknown map; use a name from maps.json or a 32-digit GUID"),
        }
    }

    pub fn faction(&self, faction: i32) -> Option<&Faction> {
        self.factions.get(&faction)
    }

    pub fn character(&self, character: Id) -> Option<&Character> {
        self.characters.get(&character)
    }

    pub fn loadout(&self, id: Id) -> Option<&Loadout> {
        self.loadouts.iter().find(|loadout| loadout.id == id)
    }

    pub fn ammo(&self, item_type: Id) -> Option<Ammo> {
        self.ammo.get(&item_type).copied()
    }

    pub fn ability(&self, item_type: Id) -> Option<&Ability> {
        self.abilities.get(&item_type)
    }

    /// The attachment's socket index on the weapon, if exactly one socket fits.
    pub fn socket(&self, weapon: Id, modifier: Id) -> Option<(i32, &Attachment)> {
        let attachment = self.attachments.get(&modifier)?;
        let mut fitting = self.sockets.get(&weapon)?.iter().enumerate()
            .filter(|(_, tag)| tag.is_some_and(|tag| attachment.tags.contains(&tag)));
        let (socket, _) = fitting.next()?;
        if fitting.next().is_some() {
            return None;
        }
        Some((i32::try_from(socket).ok()?, attachment))
    }
}

/// A catalog reference; its name only documents the file.
#[derive(Deserialize)]
struct Named {
    id: Id,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MapFile {
    maps: HashMap<String, Id>,
    practice_zone: PracticeZoneEntry,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PracticeZoneEntry {
    map: String,
    spawn: Spawn,
    refill_script: Id,
}

#[derive(Deserialize)]
struct FactionFile {
    factions: Vec<FactionEntry>,
}

#[derive(Deserialize)]
struct FactionEntry {
    faction: i32,
    abilities: Vec<Named>,
    ultimate: Named,
    talents: Vec<Talent>,
}

#[derive(Deserialize)]
struct CharacterFile {
    characters: Vec<CharacterEntry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CharacterEntry {
    id: Id,
    faction: i32,
    default_outfit: Option<Named>,
}

#[derive(Deserialize)]
struct LoadoutFile {
    loadouts: Vec<LoadoutEntry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoadoutEntry {
    id: Id,
    primary: Named,
    primary_modifiers: Vec<Named>,
    secondary: Named,
    secondary_modifiers: Vec<Named>,
    gadget: Option<Named>,
}

#[derive(Deserialize)]
struct AmmoFile {
    weapons: HashMap<Id, AmmoEntry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AmmoEntry {
    clip_size: i32,
    reserve: i32,
}

#[derive(Deserialize)]
struct AttachmentFile {
    weapons: HashMap<Id, SocketEntry>,
    mods: HashMap<Id, Attachment>,
}

#[derive(Deserialize)]
struct SocketEntry {
    sockets: Vec<Option<u32>>,
}

fn read<T: DeserializeOwned>(path: &Path) -> anyhow::Result<T> {
    let text = std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("invalid {}", path.display()))
}

/// Every JSON file in a content folder, such as one per ability.
fn read_folder<T: DeserializeOwned>(folder: &Path) -> anyhow::Result<Vec<T>> {
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(folder).with_context(|| format!("cannot read {}", folder.display()))? {
        paths.push(entry?.path());
    }
    paths.sort();
    paths.iter().filter(|path| path.extension().is_some_and(|extension| extension == "json")).map(|path| read(path)).collect()
}

fn read_all(data: &Path) -> anyhow::Result<Content> {
    let folder = data.join("content");
    let maps: MapFile = read(&folder.join("maps.json"))?;
    let practice_map = *maps.maps.get(&maps.practice_zone.map).context("the Practice Zone map is not listed in maps.json")?;
    let practice_zone = PracticeZone { map: practice_map, spawn: maps.practice_zone.spawn,
        refill_script: maps.practice_zone.refill_script };
    let factions =read::<FactionFile>(&folder.join("factions.json"))?.factions.into_iter().map(|entry| (entry.faction, Faction {
        abilities: entry.abilities.iter().map(|ability| ability.id).collect(),
        ultimate: entry.ultimate.id,
        talents: entry.talents,
    })).collect();
    let characters = read::<CharacterFile>(&folder.join("characters.json"))?.characters.into_iter().map(|entry| (entry.id, Character {
        faction: entry.faction,
        default_outfit: entry.default_outfit.map(|outfit| outfit.id),
    })).collect();
    let weapon = |weapon: Named, modifiers: Vec<Named>| LoadoutWeapon {
        item_type: weapon.id,
        modifiers: modifiers.iter().map(|modifier| modifier.id).collect(),
    };
    let loadouts = read::<LoadoutFile>(&folder.join("practice-loadouts.json"))?.loadouts.into_iter().map(|entry| Loadout {
        id: entry.id,
        primary: weapon(entry.primary, entry.primary_modifiers),
        secondary: weapon(entry.secondary, entry.secondary_modifiers),
        gadget: entry.gadget.map(|gadget| gadget.id),
    }).collect();
    let ammo = read::<AmmoFile>(&folder.join("weapons/ammo.json"))?.weapons.into_iter()
        .map(|(item_type, entry)| (item_type, Ammo { clip: entry.clip_size, reserve: entry.reserve })).collect();
    let attachments: AttachmentFile = read(&folder.join("weapons/attachments.json"))?;
    let mut abilities = HashMap::new();
    for ability in read_folder::<Ability>(&folder.join("abilities"))?.into_iter().chain(read_folder(&folder.join("gadgets"))?) {
        anyhow::ensure!(abilities.insert(ability.item, ability).is_none(), "{} is described twice", ability.item.to_guid());
    }
    Ok(Content {
        maps: maps.maps,
        practice_zone,
        factions,
        characters,
        loadouts,
        ammo,
        sockets: attachments.weapons.into_iter().map(|(weapon, entry)| (weapon, entry.sockets)).collect(),
        attachments: attachments.mods,
        abilities,
    })
}

static CONTENT: OnceLock<Content> = OnceLock::new();

/// Reads the game content under `data`; the server calls this once at startup.
pub fn load(data: &Path) -> anyhow::Result<()> {
    let content = read_all(data)?;
    CONTENT.set(content).map_err(|_| anyhow::anyhow!("game content is already loaded"))
}

pub fn get() -> &'static Content {
    #[cfg(test)]
    return CONTENT.get_or_init(|| read_all(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data")).unwrap());
    #[cfg(not(test))]
    CONTENT.get().expect("game content is loaded at startup")
}

/// Item types the tests refer to by name.
#[cfg(test)]
pub mod items {
    use crate::wire::Id;

    pub const MAG_BARRIER: Id = Id { low: 0x2736_EF8C_5E72_F0C5, high: 0x0003_224B_F992_71FD };
    pub const AEGIS: Id = Id { low: 0xD68B_02A4_5F6B_22DD, high: 0x0002_F702_AE7F_DD86 };
    pub const FRAG: Id = Id { low: 0x5C42_1F5C_5FCD_F460, high: 0x0002_D876_115C_6466 };

    pub fn grenade() -> super::ThrownImpact {
        let Some(super::Mechanic::ThrownImpact(grenade)) = super::get().ability(FRAG).unwrap().mechanic else { panic!("Frag mechanic") };
        grenade
    }

    pub fn deployed_npc() -> super::DeployedNpc {
        let Some(super::Mechanic::DeployedNpc(npc)) = super::get().ability(MAG_BARRIER).unwrap().mechanic else { panic!("Mag Barrier mechanic") };
        npc
    }

    pub fn equipped_timed() -> super::EquippedTimed {
        let Some(super::Mechanic::EquippedTimed(timed)) = super::get().ability(AEGIS).unwrap().mechanic else { panic!("Aegis mechanic") };
        timed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guid(text: &str) -> Id {
        Id::from_guid(text).unwrap()
    }

    #[test]
    fn maps_resolve_by_name_or_guid_and_host_the_practice_zone() {
        assert_eq!(get().map("bc_frontend").unwrap(), guid("4F163D6C5F4EF4320002F198D055DBDC"));
        assert_eq!(get().map("3668D4135E956C9F00031B698F4DFE2F").unwrap(), get().map("ubermap_alpha").unwrap());
        assert!(get().map("no_such_map").is_err());
        assert_eq!(get().practice_zone.map, get().map("ubermap_alpha").unwrap());
    }

    #[test]
    fn faction_data_matches_the_live_client() {
        // Cleaners (faction 0): drone strike in skill slot 3 and the flamethrower ultimate in slot 4.
        let cleaners = get().faction(0).unwrap();
        let drone_strike = guid("2736EF8C5DA75D6200032CAD1A5EE460");
        assert_eq!(cleaners.ultimate, guid("EBE060C25ED6282300033CB8C360A908"));
        assert_eq!(cleaners.ability(drone_strike), Some(drone_strike));
        // An ability of another faction falls back to this faction's first one.
        assert_eq!(get().faction(8).unwrap().ability(items::MAG_BARRIER), Some(items::MAG_BARRIER));
        assert_eq!(cleaners.ability(items::MAG_BARRIER), Some(drone_strike));
        assert!(get().faction(18).is_none(), "18 is the client's 'no faction' value");
    }

    #[test]
    fn characters_name_their_faction_and_default_outfit() {
        // Fac001_Char016 (Cleaners) wears player_gear_fac001_char016_var001 by default.
        let char016 = get().character(guid("75CD3A246160DE670002FE2E1349B63B")).unwrap();
        assert_eq!(char016.faction, 0);
        assert_eq!(char016.default_outfit, Some(guid("75CD3A246164C60A0002FE07D651E680")));
        assert!(get().characters.values().all(|character| get().faction(character.faction).is_some()
            || character.default_outfit.is_none()), "every playable character belongs to a listed faction");
    }

    #[test]
    fn abilities_name_their_module_and_mechanic() {
        let barrier = get().ability(items::MAG_BARRIER).unwrap();
        assert_eq!(barrier.module, Some(Module { id: guid("2736EF8C5E72F0EF00032251AC422885"), socket: 0 }));
        assert!(matches!(barrier.mechanic, Some(Mechanic::DeployedNpc(npc)) if npc.spawn_node == 3343));
        assert!(matches!(get().ability(items::AEGIS).unwrap().mechanic, Some(Mechanic::EquippedTimed(_))));
        assert!(matches!(get().ability(items::FRAG).unwrap().mechanic, Some(Mechanic::ThrownImpact(_))));
        // Every faction ability with a known module is listed.
        assert_eq!(get().abilities.values().filter(|ability| ability.module.is_some()).count(), 12);
    }
}
