//! Profile loadout selections and edits; accepted edits are confirmed back to the client.

use anyhow::{Context, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::build::{Build, DefaultLoadout};
use crate::wire::{Id, IdTable, Reader, Writer};

use super::events::announce;

/// Operation 4 selects a loadout; the trailing entry is ignored by the native handler.
const SELECT_LOADOUT: i32 = 4;
/// Operation 3, sent with the same prefix when the loadout changes during play; the client
/// then shows "Changes apply on respawn".
const SELECT_FOR_RESPAWN: i32 = 3;
/// Custom loadout edits. The client applies one only when the server sends it back (S3 handler
/// 17fd010, S2 2ad1790). Op 1 creates the loadout first if its index is the next free one.
const ADD_ITEM: i32 = 1;
const REMOVE_ITEM: i32 = 2;
/// Replaces the contents and keeps the name.
const PASTE: i32 = 5;
/// Replaces the contents and, if the entry has one, the name.
const SET: i32 = 6;
/// The menu's "UNRANKED" custom loadouts; the other categories are not reconstructed.
pub const STANDARD: i32 = 0;
/// Item slots of add and remove (S3 24faa90, S2 1a94f20).
const PRIMARY: i32 = 0;
const SECONDARY: i32 = 1;
const GADGET: i32 = 2;
const SKILL: i32 = 3;
const PRIMARY_ATTACHMENTS: i32 = 4;
const SECONDARY_ATTACHMENTS: i32 = 5;
/// The mods of the attachment named by the operation's key.
const PRIMARY_MODS: i32 = 6;
const SECONDARY_MODS: i32 = 7;
/// The client keeps a new name only up to this many bytes (S3 2608a10).
const MAX_NAME: usize = 64;
const MAX_TEXT: usize = 128;
/// Attachments of a weapon, attachments with mods, and mods of one attachment.
const MAX_ITEMS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadoutId {
    Preset(Id),
    Custom(usize),
    /// Set by the `kit` admin command; the player holds its contents.
    Admin,
}

impl From<Id> for LoadoutId {
    fn from(id: Id) -> Self { Self::Preset(id) }
}

/// Profile-local identifiers, stable across worlds; these are not inventory instances.
pub fn custom_id(index: usize) -> Id {
    Id { low: 0x0000_0002_0000_0000, high: index as u64 + 1 }
}

pub(super) fn ids(loadouts: &[CustomLoadout]) -> Vec<Id> {
    let mut ids = Vec::new();
    for (index, entry) in loadouts.iter().enumerate() {
        ids.push(custom_id(index));
        entry_ids(entry, &mut ids);
    }
    ids
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Selection {
    Now(LoadoutId),
    OnRespawn(LoadoutId),
}

/// A preset UID or a custom slot index; other categories remain unsupported.
pub fn selected(body: &[u8], count: usize) -> anyhow::Result<Option<Selection>> {
    let mut r = Reader::new(body);
    let operation = r.int()?;
    if operation != SELECT_LOADOUT && operation != SELECT_FOR_RESPAWN {
        return Ok(None);
    }
    let loadout = r.raw_id()?;
    let index = r.int()?;
    r.int()?; // Slot.
    r.raw_id()?; // Item.
    r.raw_id()?; // Key.
    let virtual_loadout = r.boolean()?;
    let category = r.int()?;
    if category != STANDARD { return Ok(None); }
    let loadout = if virtual_loadout {
        // The native op-3 sender names the UID and leaves index at -1; indexed selections
        // name a slot instead. Both must resolve to one of this profile's custom slots.
        let selected = if index == -1 {
            (0..count).find(|&i| custom_id(i) == loadout)
        } else {
            usize::try_from(index).ok().filter(|&i| i < count && (loadout == Id::NULL || loadout == custom_id(i)))
        }.context("selected custom loadout does not identify a valid slot")?;
        LoadoutId::Custom(selected)
    } else {
        ensure!(loadout != Id::NULL, "null selected loadout");
        LoadoutId::Preset(loadout)
    };
    let selection = if operation == SELECT_LOADOUT { Selection::Now(loadout) } else { Selection::OnRespawn(loadout) };
    Ok(Some(selection))
}

/// Makes `loadout` the client's current and next loadout (S3 `17fd010` case 4 -> `2513110`), as its own selection would.
/// The loadout screen lists the kind that loadout is of, custom or preset, while a round restricts the loadouts.
pub fn select(build: &Build, loadout: LoadoutId, ids: &mut IdTable) -> Vec<u8> {
    let (uid, custom) = match loadout {
        LoadoutId::Preset(id) => (id, false),
        LoadoutId::Custom(index) => (custom_id(index), true),
        LoadoutId::Admin => return Vec::new(),
    };
    let entry = CustomLoadout::new(&build.custom_loadouts.default);
    let mut referenced = vec![Id::NULL, uid];
    entry_ids(&entry, &mut referenced);
    let mut frames = announce(build, ids, &referenced);
    let mut w = Writer::with_ids(ids);
    w.int(SELECT_LOADOUT);
    w.id(uid);
    w.int(-1);
    w.int(0);
    w.id(Id::NULL);
    w.id(Id::NULL);
    w.boolean(custom);
    w.int(STANDARD);
    write_entry(&mut w, &entry, Id::NULL); // The handler ignores it.
    frames.extend(w.into_message(build.events.profile_operation));
    frames
}

/// ChangeLoadoutName is separate from ProfileOperation: name, slot index, category.
pub fn rename_request(body: &[u8], count: usize) -> anyhow::Result<(usize, String)> {
    let mut r = Reader::new(body);
    let name = r.string(MAX_NAME)?.to_owned();
    let index = r.int()?;
    let category = r.int()?;
    r.finish()?;
    ensure!(!name.is_empty() && !name.contains('\0'), "a loadout name must be nonempty without NUL");
    ensure!(category == STANDARD, "custom loadout category {category} is not supported");
    let index = usize::try_from(index).ok().filter(|&index| index < count)
        .with_context(|| format!("custom loadout index {index} is out of range"))?;
    Ok((index, name))
}

/// Localized text of a loadout: its localization ID, a fallback string and a number.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Text {
    pub id: Id,
    pub text: String,
    pub number: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Weapon {
    pub item: Id,
    pub attachments: Vec<Id>,
    /// Attachment -> its mods.
    pub mods: Vec<(Id, Vec<Id>)>,
    /// The weapon render on the loadout card; the presets name one and a paste copies it.
    pub texture: String,
}

/// A loadout's contents (vtable S3 44fe5b0). Its profile-local UID comes from its slot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Loadout {
    pub title: Text,
    pub description: Text,
    pub primary: Weapon,
    pub secondary: Weapon,
    pub skill: Id,
    pub gadget: Id,
}

/// One of the player's custom loadouts (a 0x138-byte entry of the local player's list).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomLoadout {
    /// The player's name for it; empty shows the client's "Custom Loadout N".
    pub name: String,
    /// Two fields the client creates as -1 and copies on op 6; their meaning is not
    /// reconstructed. Wire order.
    pub unknown: [i32; 2],
    pub loadout: Loadout,
}

impl CustomLoadout {
    /// A slot the player has not edited yet: the build's default custom loadout.
    pub fn new(default: &DefaultLoadout) -> Self {
        let weapon = |item, texture: &str| Weapon { item, texture: texture.to_owned(), ..Weapon::default() };
        let loadout = Loadout { primary: weapon(default.primary, &default.primary_texture), secondary: weapon(default.secondary, &default.secondary_texture), skill: default.skill,
            gadget: default.gadget, ..Loadout::default() };
        Self { name: String::new(), unknown: [-1, -1], loadout }
    }

    pub fn inventory(&self) -> Option<crate::content::Loadout> {
        let content = crate::content::get();
        if content.ability(self.loadout.primary.item).is_some() || content.ability(self.loadout.secondary.item).is_some() {
            return None;
        }
        if self.loadout.gadget != Id::NULL
            && (content.ability(self.loadout.gadget).is_none() || content.ammo(self.loadout.gadget).is_none())
        {
            return None;
        }
        let weapon = |weapon: &Weapon| crate::content::LoadoutWeapon {
            item_type: weapon.item,
            modifiers: weapon.attachments.iter().copied()
                .chain(weapon.mods.iter().flat_map(|(_, mods)| mods.iter().copied())).collect(),
        };
        Some(crate::content::Loadout { id: Id::NULL, primary: weapon(&self.loadout.primary),
            secondary: weapon(&self.loadout.secondary), gadget: (self.loadout.gadget != Id::NULL).then_some(self.loadout.gadget) })
    }
}

/// A custom loadout edit, applied to the server's copy before it is sent back.
#[derive(Debug, Clone, PartialEq)]
pub struct Edit {
    operation: i32,
    pub index: usize,
    slot: i32,
    item: Id,
    key: Id,
    flag: bool,
    entry: CustomLoadout,
}

impl Edit {
    /// Confirm a rename through the native full-entry update, preserving its equipment.
    pub fn rename(index: usize, name: String, mut entry: CustomLoadout) -> Self {
        entry.name = name;
        Self { operation: SET, index, slot: PRIMARY, item: Id::NULL, key: Id::NULL, flag: true, entry }
    }

    /// The backend restores a weapon's saved setup only for a weapon selection.
    pub fn save_mode(&self) -> &'static str {
        match (self.operation, self.slot) {
            (ADD_ITEM, PRIMARY) => "primary",
            (ADD_ITEM, SECONDARY) => "secondary",
            _ => "edit",
        }
    }

    /// A custom loadout edit, or None for another operation. `count`: the build's custom loadouts.
    pub fn parse(body: &[u8], count: usize) -> Option<anyhow::Result<Edit>> {
        let mut r = Reader::new(body);
        let operation = r.int().ok()?;
        if ![ADD_ITEM, REMOVE_ITEM, PASTE, SET].contains(&operation) {
            return None;
        }
        Some((|| {
            let loadout_uid = r.raw_id()?;
            let index = r.int()?;
            let slot = r.int()?;
            let item = r.raw_id()?;
            let key = r.raw_id()?;
            let flag = r.boolean()?;
            if matches!(operation, ADD_ITEM | REMOVE_ITEM) {
                ensure!(flag, "an item edit must set the virtual-loadout flag");
            }
            let category = r.int()?;
            let entry = read_entry(&mut r)?;
            r.finish()?;
            ensure!(category == STANDARD, "custom loadout category {category} is not supported");
            let index = if index == -1 && loadout_uid != Id::NULL {
                (0..count).find(|&i| custom_id(i) == loadout_uid)
                    .with_context(|| format!("custom loadout UID {} is out of range", loadout_uid.to_guid()))?
            } else {
                usize::try_from(index).ok().filter(|&index| index < count)
                    .with_context(|| format!("custom loadout index {index} is out of range"))?
            };
            Ok(Edit { operation, index, slot, item, key, flag, entry })
        })())
    }

    pub fn apply(&self, current: &CustomLoadout) -> anyhow::Result<CustomLoadout> {
        let mut result = current.clone();
        let loadout = &mut result.loadout;
        match self.operation {
            ADD_ITEM => {
                ensure!(self.item != Id::NULL, "op 1 adds no item");
                match self.slot {
                    PRIMARY => loadout.primary.item = self.item,
                    SECONDARY => loadout.secondary.item = self.item,
                    GADGET => loadout.gadget = self.item,
                    SKILL => loadout.skill = self.item,
                    PRIMARY_ATTACHMENTS => add(&mut loadout.primary.attachments, self.item)?,
                    SECONDARY_ATTACHMENTS => add(&mut loadout.secondary.attachments, self.item)?,
                    PRIMARY_MODS | SECONDARY_MODS => {
                        ensure!(self.key != Id::NULL, "op 1 adds a mod to no attachment");
                        let weapon = if self.slot == PRIMARY_MODS { &mut loadout.primary } else { &mut loadout.secondary };
                        let at = match weapon.mods.iter().position(|(attachment, _)| *attachment == self.key) {
                            Some(at) => at,
                            None => {
                                ensure!(weapon.mods.len() < MAX_ITEMS, "too many attachments with mods");
                                weapon.mods.push((self.key, Vec::new()));
                                weapon.mods.len() - 1
                            }
                        };
                        add(&mut weapon.mods[at].1, self.item)?;
                    }
                    slot => bail!("unknown loadout slot {slot}"),
                }
            }
            REMOVE_ITEM => match self.slot {
                PRIMARY | SECONDARY | GADGET | SKILL => {
                    let item = match self.slot {
                        PRIMARY => &mut loadout.primary.item,
                        SECONDARY => &mut loadout.secondary.item,
                        GADGET => &mut loadout.gadget,
                        _ => &mut loadout.skill,
                    };
                    if self.item == Id::NULL || *item == self.item {
                        *item = Id::NULL;
                    }
                }
                PRIMARY_ATTACHMENTS | SECONDARY_ATTACHMENTS => {
                    let weapon = if self.slot == PRIMARY_ATTACHMENTS { &mut loadout.primary } else { &mut loadout.secondary };
                    // A null item clears the list.
                    weapon.attachments.retain(|&attachment| self.item != Id::NULL && attachment != self.item);
                }
                PRIMARY_MODS | SECONDARY_MODS => {
                    let weapon = if self.slot == PRIMARY_MODS { &mut loadout.primary } else { &mut loadout.secondary };
                    if self.key == Id::NULL {
                        // Null key and item clear all mods; a mod without its attachment changes nothing.
                        if self.item == Id::NULL {
                            weapon.mods.clear();
                        }
                    } else {
                        for (_, mods) in weapon.mods.iter_mut().filter(|(attachment, _)| *attachment == self.key) {
                            mods.retain(|&item| self.item != Id::NULL && item != self.item);
                        }
                        weapon.mods.retain(|(attachment, mods)| *attachment != self.key || !mods.is_empty());
                    }
                }
                slot => bail!("unknown loadout slot {slot}"),
            },
            PASTE => *loadout = self.entry.loadout.clone(),
            _ => {
                if (1..=MAX_NAME).contains(&self.entry.name.len()) {
                    result.name.clone_from(&self.entry.name);
                }
                result.unknown = self.entry.unknown;
                result.loadout = self.entry.loadout.clone();
            }
        }
        Ok(result)
    }

    /// Confirm the entire accepted contents if the backend restored a weapon setup or
    /// replaced an attachment. Echoing op 1 would leave the old attachments in the native list.
    pub fn confirmation(&self, build: &Build, ids: &mut IdTable, current: &CustomLoadout, accepted: &CustomLoadout) -> Vec<u8> {
        if self.apply(current).expect("validated loadout edit") != *accepted {
            let operation = if self.operation == SET { SET } else { PASTE };
            let update = Edit { operation, entry: accepted.clone(), ..self.clone() };
            update.message(build, ids)
        } else {
            self.message(build, ids)
        }
    }

    pub fn message(&self, build: &Build, ids: &mut IdTable) -> Vec<u8> {
        let mut referenced = vec![Id::NULL, self.item, self.key];
        entry_ids(&self.entry, &mut referenced);
        let mut frames = announce(build, ids, &referenced);
        let mut w = Writer::with_ids(ids);
        w.int(self.operation);
        w.id(Id::NULL);
        w.int(i32::try_from(self.index).expect("custom loadout index"));
        w.int(self.slot);
        w.id(self.item);
        w.id(self.key);
        w.boolean(self.flag);
        w.int(STANDARD);
        write_entry(&mut w, &self.entry, Id::NULL);
        frames.extend(w.into_message(build.events.profile_operation));
        frames
    }
}

fn add(items: &mut Vec<Id>, item: Id) -> anyhow::Result<()> {
    if !items.contains(&item) {
        ensure!(items.len() < MAX_ITEMS, "too many items in a loadout list");
        items.push(item);
    }
    Ok(())
}

fn read_entry(r: &mut Reader) -> anyhow::Result<CustomLoadout> {
    let unknown = [r.int()?, r.int()?];
    let name = r.string(MAX_TEXT)?.to_owned();
    r.raw_id()?; // The loadout's own UID.
    let title = read_text(r)?;
    let description = read_text(r)?;
    let primary = read_weapon(r)?;
    let secondary = read_weapon(r)?;
    let loadout = Loadout { title, description, primary, secondary, skill: r.raw_id()?, gadget: r.raw_id()? };
    Ok(CustomLoadout { name, unknown, loadout })
}

fn read_text(r: &mut Reader) -> anyhow::Result<Text> {
    Ok(Text { id: r.raw_id()?, text: r.string(MAX_TEXT)?.to_owned(), number: r.uint()? })
}

fn read_weapon(r: &mut Reader) -> anyhow::Result<Weapon> {
    let item = r.raw_id()?;
    let attachments = read_ids(r)?;
    let count = r.uint()? as usize;
    ensure!(count <= MAX_ITEMS, "too many attachments with mods");
    let mods = (0..count).map(|_| Ok((r.raw_id()?, read_ids(r)?))).collect::<anyhow::Result<_>>()?;
    Ok(Weapon { item, attachments, mods, texture: r.string(MAX_TEXT)?.to_owned() })
}

fn read_ids(r: &mut Reader) -> anyhow::Result<Vec<Id>> {
    let count = r.uint()? as usize;
    ensure!(count <= MAX_ITEMS, "too many items in a loadout list");
    (0..count).map(|_| r.raw_id()).collect()
}

fn entry_ids(entry: &CustomLoadout, ids: &mut Vec<Id>) {
    let loadout = &entry.loadout;
    ids.extend([loadout.title.id, loadout.description.id]);
    for weapon in [&loadout.primary, &loadout.secondary] {
        ids.push(weapon.item);
        ids.extend(&weapon.attachments);
        for (attachment, mods) in &weapon.mods {
            ids.push(*attachment);
            ids.extend(mods);
        }
    }
    ids.extend([loadout.skill, loadout.gadget]);
}

pub(super) fn write_entry(w: &mut Writer, entry: &CustomLoadout, uid: Id) {
    w.int(entry.unknown[0]);
    w.int(entry.unknown[1]);
    w.string(&entry.name);
    w.id(uid); // Edit confirmations preserve the existing UID in the native handler.
    let loadout = &entry.loadout;
    for text in [&loadout.title, &loadout.description] {
        w.id(text.id);
        w.string(&text.text);
        w.uint(text.number);
    }
    for weapon in [&loadout.primary, &loadout.secondary] {
        w.id(weapon.item);
        w.uint(weapon.attachments.len() as u32);
        for &attachment in &weapon.attachments {
            w.id(attachment);
        }
        w.uint(weapon.mods.len() as u32);
        for (attachment, mods) in &weapon.mods {
            w.id(*attachment);
            w.uint(mods.len() as u32);
            for &item in mods {
                w.id(item);
            }
        }
        w.string(&weapon.texture);
    }
    w.id(loadout.skill);
    w.id(loadout.gadget);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::season3;
    use crate::wire::Message;

    fn captured() -> Vec<u8> {
        Message::parse(&fixture!("season2-selected-loadout")).unwrap().body
    }

    fn id(guid: &str) -> Id {
        Id::from_guid(guid).unwrap()
    }

    #[test]
    fn captured_normal_selection_uses_raw_ids() {
        let assault = Id { high: 844462955212494, low: 17029637830952058408 };
        assert_eq!(selected(&captured(), 10).unwrap(), Some(Selection::Now(assault.into())));
    }

    #[test]
    fn a_loadout_the_server_chose_is_named_like_the_clients_own_selection() {
        let build = season3();
        for (loadout, uid, custom) in [(LoadoutId::Custom(2), custom_id(2), true),
            (id("EC556D615F737E320003002F9517F25E").into(), id("EC556D615F737E320003002F9517F25E"), false)] {
            let mut table = crate::wire::IdTable::default();
            let frames = select(build, loadout, &mut table);
            let mut reader = crate::wire::FrameReader::default();
            reader.push(&frames);
            let message = std::iter::from_fn(|| reader.next_frame().unwrap()).map(|frame| Message::parse(&frame).unwrap())
                .find(|message| message.opcode == build.events.profile_operation).unwrap();
            let mut r = Reader::new(&message.body);
            assert_eq!((r.int().unwrap(), r.uint().unwrap(), r.int().unwrap()), (SELECT_LOADOUT, table.index(uid).unwrap(), -1));
            assert_eq!((r.int().unwrap(), r.uint().unwrap(), r.uint().unwrap()), (0, table.index(Id::NULL).unwrap(), table.index(Id::NULL).unwrap()));
            assert_eq!((r.boolean().unwrap(), r.int().unwrap()), (custom, STANDARD));
        }
        assert!(select(build, LoadoutId::Admin, &mut crate::wire::IdTable::default()).is_empty());
    }

    #[test]
    fn captured_change_during_play_applies_on_respawn() {
        let body = Message::parse(&fixture!("season2-respawn-loadout")).unwrap().body;
        let smg = id("EC556D615F737E320003002F9517F25E");
        assert_eq!(selected(&body, 10).unwrap(), Some(Selection::OnRespawn(smg.into())));
    }

    #[test]
    fn malformed_selection_prefix_cannot_start_gameplay() {
        let body = captured();
        // The native selected-loadout prefix ends after the category at byte 27.
        for length in 0..27 {
            assert!(selected(&body[..length], 10).is_err(), "length {length}");
        }
        let mut other = body;
        other[0] = 10; // Operation 5.
        assert_eq!(selected(&other, 10).unwrap(), None);
    }

    #[test]
    fn custom_selection_uses_a_bounded_index_and_allows_a_null_uid() {
        let make = |index, category| {
            let mut w = Writer::default();
            w.int(SELECT_LOADOUT); w.raw_id(Id::NULL); w.int(index); w.int(0);
            w.raw_id(Id::NULL); w.raw_id(Id::NULL); w.boolean(true); w.int(category);
            w.into_bytes()
        };
        assert_eq!(selected(&make(9, STANDARD), 10).unwrap(), Some(Selection::Now(LoadoutId::Custom(9))));
        for index in [-1, 10, i32::MAX] { assert!(selected(&make(index, STANDARD), 10).is_err()); }
        assert_eq!(selected(&make(0, 1), 10).unwrap(), None);
    }

    #[test]
    fn native_custom_selection_resolves_the_uid_instead_of_the_unused_index() {
        // Native op 3 names the WorldInfo UID and leaves the edit index at -1.
        let body = fixture!("custom-loadout-select-raw");
        assert_eq!(selected(&body, 10).unwrap(), Some(Selection::OnRespawn(LoadoutId::Custom(1))));
        assert!(selected(&body, 1).is_err());
        for (index, uid) in [(-1, Id::NULL), (-2, custom_id(1)), (0, custom_id(1))] {
            let mut w = Writer::default();
            w.int(SELECT_FOR_RESPAWN); w.raw_id(uid); w.int(index); w.int(8);
            w.raw_id(Id::NULL); w.raw_id(Id::NULL); w.boolean(true); w.int(STANDARD);
            assert!(selected(&w.into_bytes(), 10).is_err(), "unidentified or contradictory selection");
        }
    }

    #[test]
    fn captured_rename_preserves_equipment_and_matches_the_native_confirmation() {
        let (index, name) = rename_request(&fixture!("custom-loadout-rename-raw"), 10).unwrap();
        assert_eq!((index, name.as_str()), (1, "Test"));
        let native = Edit::parse(&fixture!("custom-loadout-rename-confirmation-raw"), 10).unwrap().unwrap();
        for build in crate::build::all() {
            let current = CustomLoadout::new(&build.custom_loadouts.default);
            let edit = Edit::rename(index, name.clone(), current.clone());
            assert_eq!(edit, native);
            let renamed = edit.apply(&current).unwrap();
            assert_eq!(renamed.name, "Test");
            assert_eq!(renamed.unknown, current.unknown);
            assert_eq!(renamed.loadout, current.loadout);
        }
    }

    #[test]
    fn rename_requests_reject_invalid_names_slots_categories_and_trailing_data() {
        let make = |name: &str, index, category| {
            let mut w = Writer::default();
            w.string(name); w.int(index); w.int(category);
            w.into_bytes()
        };
        assert!(rename_request(&make(&"Ä".repeat(32), 9, STANDARD), 10).is_ok());
        for name in [String::new(), "a\0b".to_owned(), "a".repeat(65), "Ä".repeat(33)] {
            assert!(rename_request(&make(&name, 0, STANDARD), 10).is_err());
        }
        for index in [-1, 10, i32::MAX] {
            assert!(rename_request(&make("Test", index, STANDARD), 10).is_err());
        }
        for category in [-1, 1, 4] {
            assert!(rename_request(&make("Test", 0, category), 10).is_err());
        }
        let body = fixture!("custom-loadout-rename-raw");
        for end in 0..body.len() { assert!(rename_request(&body[..end], 10).is_err()); }
        assert!(rename_request(&body, 1).is_err());
        assert!(rename_request(&[body, vec![0]].concat(), 10).is_err());
    }

    #[test]
    fn default_contents_match_both_original_encoders_decoders_and_is_valid() {
        // Raw-ID body from S2 1a6bcb0 and S3 1848000; the native template has no render paths.
        let body = fixture!("custom-loadout-default-raw");
        let edit = Edit::parse(&body, 10).unwrap().unwrap();
        for build in crate::build::all() {
            let default = CustomLoadout::new(&build.custom_loadouts.default);
            assert_eq!(edit.entry, default);
            let mut w = Writer::default();
            w.int(PASTE); w.raw_id(Id::NULL); w.int(0); w.int(PRIMARY);
            w.raw_id(Id::NULL); w.raw_id(Id::NULL); w.boolean(true); w.int(STANDARD);
            write_entry(&mut w, &default, Id::NULL);
            assert_eq!(w.into_bytes(), body);
        }
    }

    #[test]
    fn a_captured_gadget_choice_edits_the_custom_loadout() {
        let body = Message::parse(&fixture!("season3-loadout-add-gadget")).unwrap().body;
        let edit = Edit::parse(&body, 10).unwrap().unwrap();
        assert_eq!((edit.operation, edit.index, edit.slot, edit.flag), (ADD_ITEM, 0, GADGET, true));
        let frag = id("5C421F5C5FCDF4600002D876115C6466");
        assert_eq!(edit.item, frag);
        let default = CustomLoadout::new(&season3().custom_loadouts.default);
        let empty = CustomLoadout { loadout: Loadout::default(), ..default.clone() };
        assert_eq!(edit.apply(&empty).unwrap().loadout, Loadout { gadget: frag, ..Loadout::default() });
        assert!(Edit::parse(&body, 0).unwrap().is_err(), "index beyond the build's custom loadouts");
        for length in 1..body.len() {
            assert!(Edit::parse(&body[..length], 10).unwrap().is_err(), "length {length}");
        }
        assert!(Edit::parse(&captured(), 10).is_none(), "a selection is no edit");
    }

    #[test]
    fn the_sent_back_edit_matches_what_the_client_applied() {
        // Op 1 as sent to the S3 client, which then held the ACR 6.8 as its first custom
        // loadout's primary weapon.
        let acr = id("6ACD23B05EDFC45A000330FD32B42D10");
        let edit = Edit { operation: ADD_ITEM, index: 0, slot: PRIMARY, item: acr, key: Id::NULL, flag: true,
            entry: CustomLoadout { name: String::new(), unknown: [-1, -1], loadout: Loadout::default() } };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, acr]);
        let message = Message::parse(&edit.message(season3(), &mut ids)).unwrap();
        assert_eq!(message.opcode, season3().events.profile_operation);
        // Operation, UID, index, slot, item, key, flag, category; entry: -1, -1, name, UID,
        // two texts, two weapons, skill, gadget.
        assert_eq!(message.body, [2, 0, 0, 0, 1, 0, 1, 0, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn weapon_changes_confirm_the_accepted_setup_instead_of_only_replacing_the_uid() {
        let request = Message::parse(&fixture!("season3-loadout-select-g36k")).unwrap();
        let captured = Edit::parse(&request.body, 10).unwrap().unwrap();
        assert_eq!(captured.save_mode(), "primary");
        let g36 = id("6945663662559D1C0002BC94AE29C372");
        assert_eq!(captured.item, g36);
        // The complete replacement (including an unchanged sidearm's magazine) was checked
        // with both original encoders, decoders and IsValid.
        let native = Edit::parse(&fixture!("custom-loadout-weapon-change-raw"), 10).unwrap().unwrap();
        assert_eq!(native.operation, PASTE);
        assert_eq!(native.entry.name, "My setup");
        assert_eq!(native.entry.loadout.primary, Weapon { item: g36, ..Weapon::default() });
        assert_eq!(native.entry.loadout.secondary.attachments, [id("6945663662F2CE0A0002D3A52A5E63DD")]);
        for build in crate::build::all() {
            for slot in [PRIMARY, SECONDARY] {
                let edit = Edit { slot, ..captured.clone() };
                let mut current = CustomLoadout::new(&build.custom_loadouts.default);
                current.name = "My setup".into();
                current.loadout.primary.attachments = vec![id("6ACD23B05FCE7DD10003210DA8CCB4BE")];
                current.loadout.secondary.attachments = vec![id("6945663662F2CE0A0002D3A52A5E63DD")];
                let mut accepted = current.clone();
                let weapon = if slot == PRIMARY { &mut accepted.loadout.primary } else { &mut accepted.loadout.secondary };
                *weapon = Weapon { item: g36, ..Weapon::default() };
                let mut ids = IdTable::default();
                let frames = edit.confirmation(build, &mut ids, &current, &accepted);
                let mut frames_reader = crate::wire::FrameReader::default(); frames_reader.push(&frames);
                let mut message = None;
                while let Some(frame) = frames_reader.next_frame().unwrap() {
                    let frame = Message::parse(&frame).unwrap();
                    if frame.opcode == build.events.profile_operation { message = Some(frame); }
                }
                let message = message.unwrap();
                let mut r = Reader::new(&message.body);
                assert_eq!(r.int().unwrap(), PASTE, "op 1 would leave the old attachment list in the client");
                assert_eq!(r.uint().unwrap(), ids.index(Id::NULL).unwrap());
                assert_eq!(r.int().unwrap(), 0);
                assert_eq!(r.int().unwrap(), slot);
                assert_eq!(r.uint().unwrap(), ids.index(g36).unwrap());
                assert_eq!(r.uint().unwrap(), ids.index(Id::NULL).unwrap());
                assert!(r.boolean().unwrap()); assert_eq!(r.int().unwrap(), STANDARD);
                assert_eq!([r.int().unwrap(), r.int().unwrap()], accepted.unknown);
                assert_eq!(r.string(MAX_NAME).unwrap(), accepted.name);
                assert_eq!(r.uint().unwrap(), ids.index(Id::NULL).unwrap());
                for text in [&accepted.loadout.title, &accepted.loadout.description] {
                    assert_eq!(r.uint().unwrap(), ids.index(text.id).unwrap());
                    assert_eq!(r.string(MAX_TEXT).unwrap(), text.text);
                    assert_eq!(r.uint().unwrap(), text.number);
                }
                for weapon in [&accepted.loadout.primary, &accepted.loadout.secondary] {
                    assert_eq!(r.uint().unwrap(), ids.index(weapon.item).unwrap());
                    assert_eq!(r.uint().unwrap() as usize, weapon.attachments.len());
                    for &item in &weapon.attachments { assert_eq!(r.uint().unwrap(), ids.index(item).unwrap()); }
                    assert_eq!(r.uint().unwrap(), 0); // Neither fixture has keyed mods.
                    assert_eq!(r.string(MAX_TEXT).unwrap(), weapon.texture);
                }
                for item in [accepted.loadout.skill, accepted.loadout.gadget] {
                    assert_eq!(r.uint().unwrap(), ids.index(item).unwrap());
                }
                r.finish().unwrap();
                let unchanged = Edit { item: if slot == PRIMARY { current.loadout.primary.item } else { current.loadout.secondary.item }, ..edit };
                let mut expected_ids = ids.clone();
                assert_eq!(unchanged.confirmation(build, &mut ids, &current, &current), unchanged.message(build, &mut expected_ids));
            }
        }
    }

    #[test]
    fn camo_replacement_confirms_one_skin_in_both_builds() {
        let request = Message::parse(&fixture!("season3-loadout-add-camo")).unwrap();
        let edit = Edit::parse(&request.body, 10).unwrap().unwrap();
        let old_skin = id("1D0A189865BAC6320004E78F0816594E");
        let glacial = id("FF2B9A2D65F37B550004A492D1FDEEA6");
        assert_eq!((edit.operation, edit.index, edit.slot, edit.item), (ADD_ITEM, 0, PRIMARY_ATTACHMENTS, glacial));
        let native = Edit::parse(&fixture!("custom-loadout-camo-change-raw"), 10).unwrap().unwrap();
        assert_eq!(native.operation, PASTE);
        assert_eq!(native.entry.loadout.primary.attachments, [glacial]);
        assert_eq!(native.entry.loadout.secondary.attachments, [id("6945663662F2CE0A0002D3A52A5E63DD")]);
        let mut raw = Writer::default();
        raw.int(PASTE); raw.raw_id(Id::NULL); raw.int(0); raw.int(PRIMARY);
        raw.raw_id(native.item); raw.raw_id(Id::NULL); raw.boolean(true); raw.int(STANDARD);
        write_entry(&mut raw, &native.entry, Id::NULL);
        assert_eq!(raw.into_bytes(), fixture!("custom-loadout-camo-change-raw"));
        for build in crate::build::all() {
            for slot in [PRIMARY_ATTACHMENTS, SECONDARY_ATTACHMENTS] {
                let edit = Edit { slot, ..edit.clone() };
                let mut current = native.entry.clone();
                let weapon = if slot == PRIMARY_ATTACHMENTS { &mut current.loadout.primary } else { &mut current.loadout.secondary };
                weapon.attachments = vec![old_skin];
                let mut accepted = edit.apply(&current).unwrap();
                let weapon = if slot == PRIMARY_ATTACHMENTS { &mut accepted.loadout.primary } else { &mut accepted.loadout.secondary };
                assert_eq!(weapon.attachments, [old_skin, glacial], "native op 1 appends the second skin");
                weapon.attachments = vec![glacial];
                let mut ids = IdTable::default();
                let mut expected_ids = ids.clone();
                let expected = Edit { operation: PASTE, entry: accepted.clone(), ..edit.clone() };
                assert_eq!(edit.confirmation(build, &mut ids, &current, &accepted), expected.message(build, &mut expected_ids));
                let mut ordinary_ids = IdTable::default();
                assert_ne!(expected.message(build, &mut IdTable::default()), edit.message(build, &mut ordinary_ids));
            }
        }
    }

    #[test]
    fn edits_follow_the_clients_rules() {
        let at = |operation, slot, item, key| Edit { operation, index: 0, slot, item, key, flag: true,
            entry: CustomLoadout::new(&season3().custom_loadouts.default) };
        let [optic, grip, mod_a, mod_b] = [1, 2, 3, 4].map(|low| Id { low, high: 9 });
        let mut loadout = CustomLoadout::new(&season3().custom_loadouts.default);
        for edit in [at(ADD_ITEM, PRIMARY_ATTACHMENTS, optic, Id::NULL), at(ADD_ITEM, PRIMARY_ATTACHMENTS, grip, Id::NULL),
                     at(ADD_ITEM, PRIMARY_ATTACHMENTS, optic, Id::NULL), at(ADD_ITEM, PRIMARY_MODS, mod_a, optic),
                     at(ADD_ITEM, PRIMARY_MODS, mod_b, optic)] {
            loadout = edit.apply(&loadout).unwrap();
        }
        assert_eq!(loadout.loadout.primary.attachments, [optic, grip]);
        assert_eq!(loadout.loadout.primary.mods, [(optic, vec![mod_a, mod_b])]);
        let removed = at(REMOVE_ITEM, PRIMARY_MODS, mod_a, optic).apply(&loadout).unwrap();
        assert_eq!(removed.loadout.primary.mods, [(optic, vec![mod_b])]);
        assert!(at(REMOVE_ITEM, PRIMARY_MODS, mod_b, optic).apply(&removed).unwrap().loadout.primary.mods.is_empty());
        assert!(at(REMOVE_ITEM, PRIMARY_ATTACHMENTS, Id::NULL, Id::NULL).apply(&loadout).unwrap().loadout.primary.attachments.is_empty());
        // Removing another item keeps the slot; a null item empties it.
        let gadget = loadout.loadout.gadget;
        assert_eq!(at(REMOVE_ITEM, GADGET, optic, Id::NULL).apply(&loadout).unwrap().loadout.gadget, gadget);
        assert_eq!(at(REMOVE_ITEM, GADGET, Id::NULL, Id::NULL).apply(&loadout).unwrap().loadout.gadget, Id::NULL);
        assert!(at(ADD_ITEM, 8, optic, Id::NULL).apply(&loadout).is_err());
        assert!(at(ADD_ITEM, PRIMARY_MODS, mod_a, Id::NULL).apply(&loadout).is_err());
        // A rename keeps the contents it carries; a paste keeps the name.
        let mut renamed = at(SET, PRIMARY, Id::NULL, Id::NULL);
        renamed.entry.name = "Rush".to_owned();
        let named = renamed.apply(&loadout).unwrap();
        assert_eq!((named.name.as_str(), &named.loadout), ("Rush", &renamed.entry.loadout));
        let mut paste = at(PASTE, PRIMARY, Id::NULL, Id::NULL);
        paste.entry.name = "Other".to_owned();
        paste.entry.loadout.gadget = optic;
        let pasted = paste.apply(&named).unwrap();
        assert_eq!((pasted.name.as_str(), pasted.loadout.gadget), ("Rush", optic));
    }
}
