//! Server-owned inventory and ammunition, replicated through native inventory actions.

use std::collections::HashSet;

use anyhow::{Context, ensure};

use crate::build::{Build, Codec, CombatBonus};
use crate::content::{self, Ammo, Loadout, LoadoutWeapon, Mechanic, ThrownImpact, WeaponGroup};
use crate::wire::{Id, IdTable, Writer};

use super::actions::{EquipRequest, ThrowRequest, WeaponAction};
use super::events;

/// Native inventory action kinds (outer action +64).
const ADD_ITEM: i32 = 4;
const EQUIP: i32 = 1;
const DESTROY: i32 = 3;
/// Weapon slots 0 and 2 are selectable; the native client gates slot 1.
const PRIMARY_SLOT: i32 = 0;
const SECONDARY_SLOT: i32 = 2;
/// Equip action flags (payload +184) as the client's own equip request (2b9d8c0) sets them.
const EQUIP_FLAGS: u32 = 2;
/// Type 1 directly selects weapons; type 0 uses the remote movement controller's transition.
/// Armor uses type 0; type 8 registers gadgets and skills without drawing them.
const EQUIP_ITEM: i32 = 0;
const EQUIP_WEAPON: i32 = 1;
const EQUIP_STOWED: i32 = 8;
const PUT_AWAY: i32 = 3;
/// Skill slots: SkillWeaponSlotLeft holds the chosen ability (skill index 1),
/// SkillWeaponSlotRight the faction's ultimate (index 0).
const ABILITY_SLOT: i32 = 3;
const ULTIMATE_SLOT: i32 = 4;
/// InventoryItemPouchType for skill weapons; pouch 0 rejects these items.
pub(super) const SKILL_POUCH: i32 = 5;
const GADGET_SLOT: i32 = 5;
/// Native `SignatureWeaponSlot` (6) where Ultimate sidearms like the Flash Shield 93R live.
const SIGNATURE_SLOT: i32 = 6;

/// Whether an item in this slot is an ability, ultimate or gadget rather than a weapon.
pub(super) fn skill_slot(slot: i32) -> bool {
    matches!(slot, ABILITY_SLOT | ULTIMATE_SLOT | GADGET_SLOT)
}

/// A loadout weapon with its attachment sockets and ammunition, before item instances exist.
#[derive(Debug)]
struct Fitted {
    item_type: Id,
    slot: i32,
    modifiers: Vec<(Id, i32)>,
    ammo: Ammo,
}

impl Fitted {
    fn new(weapon: &LoadoutWeapon, slot: i32) -> anyhow::Result<Self> {
        let mut used = HashSet::new();
        let mut magazine = 0i32;
        let mut modifiers = Vec::with_capacity(weapon.modifiers.len());
        for &modifier in &weapon.modifiers {
            let (socket, attachment) = content::get().socket(weapon.item_type, modifier)
                .with_context(|| format!("attachment {} has no unique socket on weapon {}", modifier.to_guid(), weapon.item_type.to_guid()))?;
            ensure!(used.insert(socket), "weapon {} has more than one attachment in socket {socket}", weapon.item_type.to_guid());
            magazine = magazine.checked_add(attachment.magazine).context("magazine bonus overflow")?;
            modifiers.push((modifier, socket));
        }
        for &modifier in content::get().default_modifiers(weapon.item_type) {
            let (socket, attachment) = content::get().socket(weapon.item_type, modifier).expect("validated default attachment");
            if used.insert(socket) {
                magazine = magazine.checked_add(attachment.magazine).context("magazine bonus overflow")?;
                modifiers.push((modifier, socket));
            }
        }
        let ammo = content::get().ammo(weapon.item_type)
            .with_context(|| format!("no ammunition data for weapon {}", weapon.item_type.to_guid()))?
            .with_magazine(magazine).context("invalid magazine capacity")?;
        Ok(Self { item_type: weapon.item_type, slot, modifiers, ammo })
    }
}

/// Allocates item instances and server action sequences for one session.
#[derive(Debug, Clone, PartialEq)]
pub struct Inventory {
    next_instance: u64,
    next_sequence: u32,
    weapons: [Option<Weapon>; 2],
    /// An ultimate that is itself a weapon, with its own ammunition.
    signature: Option<Weapon>,
    pub(super) selected_weapon: usize,
    gadget: Option<Item>,
    gadget_ammo: Option<Ammo>,
    /// The C4 (with its ammunition) while its detonator holds the gadget slot.
    stowed_c4: Option<(Item, Option<Ammo>)>,
    skills: Option<[Item; 2]>,
    ability_weapon: Option<Weapon>,
    /// Temporary ability sidearm active while an ultimate shield is deployed (e.g., Flash Shield 93R).
    sidearm: Option<Weapon>,
    /// Persistent signature-slot item granted so client ability scripts (e.g., Flash Shield) can equip it.
    granted_sidearm: Option<Item>,
    skill_modules: [Option<Modifier>; 2],
    /// The worn character outfit, separate from its faction-selection ID.
    outfit: Option<Item>,
}

impl Default for Inventory {
    fn default() -> Self {
        // Server actions use their own sequence range, clear of the client's action counter.
        Self { next_instance: 0x100, next_sequence: 100_000, weapons: [None, None], signature: None, selected_weapon: 0, gadget: None, gadget_ammo: None, stowed_c4: None,
            skills: None, ability_weapon: None, sidearm: None, granted_sidearm: None, skill_modules: [None; 2], outfit: None }
    }
}

impl Inventory {
    pub fn selected_weapon_item(&self) -> Option<Id> {
        self.weapons.get(self.selected_weapon).and_then(|w| w.as_ref()).map(|w| w.item.item_type)
            .or_else(|| self.weapons[0].as_ref().map(|w| w.item.item_type))
    }

    pub fn equipped_item(&self) -> Option<Id> {
        self.selected_weapon_item()
    }

    /// Each soldier owns the upper 32 bits of its item IDs; replacing equipment cannot enter
    /// the next soldier's range. Agent handles and action sequences are 32-bit in the client.
    pub fn for_agent(agent: Id) -> Self {
        Self::starting_at(agent.low << 32)
    }

    /// Item instances start at `first`, clear of another agent's items in the same client.
    pub fn starting_at(first: u64) -> Self {
        Self { next_instance: first, ..Self::default() }
    }
}

impl Inventory {
    pub(super) fn instance(&mut self) -> Id {
        let id = Id { low: self.next_instance, high: 0x0000_0001_0000_0000 };
        self.next_instance += 1;
        id
    }

    pub fn sequence(&mut self) -> u32 {
        let sequence = self.next_sequence;
        self.next_sequence += 1;
        sequence
    }

    /// Attach the existing weapons after a character rebuild, preserving instances and ammo.
    pub fn draw_weapons(&mut self, build: &Build, agent: Id, ids: &IdTable) -> Vec<u8> {
        let route = Route { codec: build.codec, delimiter: build.events.inventory_equip, agent };
        let mut frames = Vec::new();
        for index in [1 - self.selected_weapon, self.selected_weapon] {
            if let Some(weapon) = &self.weapons[index] {
                let frame = equip_item(route, self.next_sequence, &weapon.item, &weapon.modifiers, EQUIP_WEAPON, ids);
                self.next_sequence += 1;
                frames.extend(frame);
            }
        }
        frames
    }

    fn draw_selected(&mut self, build: &Build, agent: Id, ids: &IdTable) -> Vec<u8> {
        let Some(weapon) = &self.weapons[self.selected_weapon] else { return Vec::new() };
        let route = Route { codec: build.codec, delimiter: build.events.inventory_equip, agent };
        let frame = equip_item(route, self.next_sequence, &weapon.item, &weapon.modifiers, EQUIP_WEAPON, ids);
        self.next_sequence += 1;
        frame
    }

    /// Removes every item but the outfit, for a soldier that plays a cutscene. Each weapon-type item gets an
    /// animation layer, which in a cutscene reads the item's weapon state without checking that it is loaded: the
    /// client loads only the drawn weapon's, and that one too late when its streaming is behind. Season 2 keeps the
    /// primary weapon, the only one drawn; a soldier without any is untested there.
    pub fn drop_items(&mut self, build: &Build, agent: Id, ids: &IdTable) -> Vec<u8> {
        let first = usize::from(build.codec == Codec::Season2);
        let mut items = Vec::new();
        for weapon in self.weapons[first..].iter_mut().filter_map(Option::take) {
            items.extend(weapon.attachments().chain([weapon.item.instance]));
        }
        items.extend(self.skill_modules.iter_mut().filter_map(Option::take).map(|module| module.instance));
        items.extend(self.skills.take().into_iter().flatten().map(|item| item.instance));
        items.extend(self.gadget.take().map(|item| item.instance));
        self.ability_weapon = None;
        self.signature = None;
        self.selected_weapon = 0;
        let mut frames = Vec::new();
        for item in items {
            frames.extend(destroy_item(build.codec, build.events.inventory_destroy, agent, self.sequence(), item, ids));
        }
        frames
    }

    pub fn select_weapon(&mut self, request: &EquipRequest) {
        if let Some(index) = self.weapons.iter().position(|weapon| weapon.as_ref().is_some_and(|weapon| weapon.item.instance == request.item)) {
            self.selected_weapon = index;
        }
    }

    /// Grant the new loadout before removing old items; equip the primary last.
    pub fn grant(&mut self, build: &Build, agent: Id, loadout: &Loadout, ids: &mut IdTable) -> anyhow::Result<Vec<u8>> {
        self.grant_with_flags(build, agent, loadout, ItemFlags::default(), ids)
    }

    /// Grant the new loadout with per-item ownership/prestige bypass flags (e.g. preset loadouts).
    pub(super) fn grant_with_flags(&mut self, build: &Build, agent: Id, loadout: &Loadout, flags: ItemFlags, ids: &mut IdTable) -> anyhow::Result<Vec<u8>> {
        let events = &build.events;
        let (add, equip, destroy) = (events.inventory_add, events.inventory_equip, events.inventory_destroy);
        let add = Route { codec: build.codec, delimiter: add, agent };
        let equip = Route { codec: build.codec, delimiter: equip, agent };
        // Never grant a partial loadout: an unmeasured weapon would have zero reserve and an
        // unplaced attachment would silently be missing.
        let fitted = [Fitted::new(&loadout.primary, PRIMARY_SLOT)?, Fitted::new(&loadout.secondary, SECONDARY_SLOT)?];
        let [primary, secondary] = fitted.map(|fitted| (Item {
            instance: self.instance(), item_type: fitted.item_type, slot: fitted.slot, flags }, fitted));
        let attach = |inventory: &mut Self, fitted: &Fitted| -> Vec<Modifier> {
            fitted.modifiers.iter().map(|&(item_type, socket)|
                Modifier { instance: inventory.instance(), item_type, socket, pouch: 0, flags }).collect()
        };
        let primary_mods = attach(self, &primary.1);
        let secondary_mods = attach(self, &secondary.1);
        let gadget = loadout.gadget.map(|item_type| Item { instance: self.instance(), item_type, slot: GADGET_SLOT, flags });
        let mut wanted = vec![agent];
        for (item, mods) in [(&primary.0, &primary_mods), (&secondary.0, &secondary_mods)] {
            wanted.extend([item.item_type, item.instance]);
            wanted.extend(mods.iter().flat_map(|modifier| [modifier.item_type, modifier.instance]));
        }
        wanted.extend(gadget.iter().flat_map(|item| [item.item_type, item.instance]));
        let mut frames = events::announce(build, ids, &wanted);
        frames.extend(add_item(add, self.sequence(), &primary.0, &primary_mods, 1, ids));
        frames.extend(add_item(add, self.sequence(), &secondary.0, &secondary_mods, 2, ids));
        if let Some(gadget) = &gadget {
            let add_value = u16::try_from(GADGET_SLOT).expect("gadget slot");
            frames.extend(add_item(add, self.sequence(), gadget, &[], add_value, ids));
            frames.extend(equip_item(equip, self.sequence(), gadget, &[], EQUIP_STOWED, ids));
        }
        frames.extend(equip_item(equip, self.sequence(), &secondary.0, &secondary_mods, EQUIP_WEAPON, ids));
        frames.extend(equip_item(equip, self.sequence(), &primary.0, &primary_mods, EQUIP_WEAPON, ids));
        // The replaced weapons and gadget leave the inventory once the new ones hold their slots.
        let replaced = std::mem::take(&mut self.weapons);
        for weapon in replaced.iter().flatten() {
            for item in weapon.attachments().chain([weapon.item.instance]) {
                frames.extend(destroy_item(build.codec, destroy, agent, self.sequence(), item, ids));
            }
        }
        if let Some(old) = std::mem::replace(&mut self.gadget, gadget) {
            frames.extend(destroy_item(build.codec, destroy, agent, self.sequence(), old.instance, ids));
        }
        if let Some((old, _)) = self.stowed_c4.take() {
            frames.extend(destroy_item(build.codec, destroy, agent, self.sequence(), old.instance, ids));
        }
        self.gadget_ammo = gadget.and_then(|item| content::get().ammo(item.item_type));
        let mut initial_ammo = vec![(primary.0.instance, primary.1.ammo), (secondary.0.instance, secondary.1.ammo)];
        initial_ammo.extend(gadget.into_iter().filter_map(|item| content::get().ammo(item.item_type).map(|ammo| (item.instance, ammo))));
        frames.extend(ammo_snapshot(build, agent, &initial_ammo, ids));
        self.weapons = [Some(Weapon::new(build, primary.0, primary.1.ammo, primary_mods)),
            Some(Weapon::new(build, secondary.0, secondary.1.ammo, secondary_mods))];
        self.selected_weapon = 0;
        Ok(frames)
    }

    /// Add and equip new skills before removing the previous skill instances.
    pub fn grant_skills(&mut self, build: &Build, agent: Id, ability: Id, ultimate: Id, ids: &mut IdTable)
        -> Vec<u8> {
        let events = &build.events;
        let (add, equip, destroy) = (events.inventory_add, events.inventory_equip, events.inventory_destroy);
        let add = Route { codec: build.codec, delimiter: add, agent };
        let equip = Route { codec: build.codec, delimiter: equip, agent };
        let skills = [Item::new(self.instance(), ability, ABILITY_SLOT),
                      Item::new(self.instance(), ultimate, ULTIMATE_SLOT)];
        let modules = skills.map(|item| build.ability_equipment.get(&item.item_type).map(|equipment| equipment.module)
            .or_else(|| content::get().ability(item.item_type).and_then(|ability| ability.module)).map(|module| Modifier {
            instance: self.instance(), item_type: module.id, socket: module.socket, pouch: 4, flags: ItemFlags::default(),
        }));
        let wanted: Vec<Id> = skills.iter().flat_map(|item| [item.item_type, item.instance])
            .chain(modules.iter().flatten().flat_map(|module| [module.item_type, module.instance])).collect();
        let mut frames = events::announce(build, ids, &wanted);
        for (item, module) in skills.iter().zip(&modules) {
            let add_value = u16::try_from(item.slot).expect("skill slot");
            frames.extend(add_item(add, self.sequence(), item, module.as_slice(), add_value, ids));
        }
        for (item, module) in skills.iter().zip(&modules) {
            frames.extend(equip_item(equip, self.sequence(), item, module.as_slice(), EQUIP_STOWED, ids));
        }
        self.skill_modules = modules;
        self.signature = build.ability_equipment.get(&ultimate).map(|equipment| equipment.ammo)
            .or_else(|| content::get().ammo(ultimate)).map(|ammo| Weapon::new(build, skills[1], ammo, Vec::new()));
        self.ability_weapon = build.projectile_weapons.get(&ability).filter(|p| p.cooldown_ms.is_some()).map(|projectile| Weapon::new(build, skills[0], Ammo { clip: projectile.rounds as i32, reserve: 0 }, Vec::new()));
        self.sidearm = None;
        let new_sidearm = match content::get().ability(ultimate).and_then(|entry| entry.mechanic) {
            Some(Mechanic::FlashShield(shield)) => Some((shield.sidearm.item, shield.sidearm.ammo())),
            _ => None,
        };
        let old_sidearm = self.granted_sidearm.take();
        if let Some((item_type, ammo)) = new_sidearm {
            let sidearm = Item::new(self.instance(), item_type, SIGNATURE_SLOT);
            frames.extend(events::announce(build, ids, &[sidearm.item_type, sidearm.instance]));
            frames.extend(add_item(add, self.sequence(), &sidearm, &[], u16::try_from(SIGNATURE_SLOT).expect("signature slot"), ids));
            frames.extend(equip_item(equip, self.sequence(), &sidearm, &[], EQUIP_WEAPON, ids));
            frames.extend(ammo_snapshot(build, agent, &[(sidearm.instance, ammo)], ids));
            self.granted_sidearm = Some(sidearm);
        }
        // The player may hold the sidearm or a replaced skill's weapon (the M79), whose removal would empty their hands.
        if self.granted_sidearm.is_some() || self.skills.is_some() { frames.extend(self.draw_selected(build, agent, ids)); }
        if let Some(old) = old_sidearm {
            frames.extend(destroy_item(build.codec, destroy, agent, self.sequence(), old.instance, ids));
        }
        if let Some(weapon) = &self.ability_weapon {
            frames.extend(ammo_snapshot(build, agent, &[(weapon.item.instance, weapon.ammo)], ids));
        }
        for item in self.skills.replace(skills).into_iter().flatten() {
            frames.extend(destroy_item(build.codec, destroy, agent, self.sequence(), item.instance, ids));
        }
        frames
    }

    /// Grants and equips the selected outfit; faction selection alone does not create its model.
    /// The ArmorItem definition selects its Outfit equipment slot; -1 here is not a weapon slot.
    pub fn grant_outfit(&mut self, build: &Build, agent: Id, item_type: Id, ids: &mut IdTable) -> Vec<u8> {
        if self.outfit.is_some_and(|item| item.item_type == item_type) {
            return Vec::new();
        }
        let events = &build.events;
        let (add, equip, destroy) = (events.inventory_add, events.inventory_equip, events.inventory_destroy);
        let item = Item::new(self.instance(), item_type, -1);
        let mut frames = events::announce(build, ids, &[agent, item.item_type, item.instance]);
        frames.extend(add_item(Route { codec: build.codec, delimiter: add, agent }, self.sequence(), &item, &[], 1, ids));
        frames.extend(equip_item(Route { codec: build.codec, delimiter: equip, agent }, self.sequence(), &item, &[], EQUIP_ITEM, ids));
        // Replace the old outfit only after the new one holds its native equipment slot.
        if let Some(old) = self.outfit.replace(item) {
            frames.extend(destroy_item(build.codec, destroy, agent, self.sequence(), old.instance, ids));
        }
        frames
    }

    pub fn skill_items(&self) -> Option<[(Id, Id); 2]> {
        self.skills.map(|[ability, ultimate]| [(ultimate.instance, ultimate.item_type), (ability.instance, ability.item_type)])
    }

    pub fn ability(&self) -> Option<(Id, Id)> {
        self.skills.map(|[ability, _]| (ability.instance, ability.item_type))
    }

    pub fn gadget_item(&self) -> Option<(Id, Id, i32)> {
        self.gadget.map(|gadget| (gadget.instance, gadget.item_type, self.gadget_ammo.map_or(0, |ammo| ammo.clip)))
    }

    /// Slot 9 maps to native idle mode 10, clearing a remote soldier's requested skill draw.
    pub fn put_away_ability(&mut self, build: &Build, agent: Id, ids: &IdTable) -> Vec<u8> {
        let item = self.skills.expect("granted ability")[0];
        let sequence = self.sequence();
        equip_item(Route { codec: build.codec, delimiter: build.events.inventory_equip, agent }, sequence,
            &item, self.skill_modules[0].as_slice(), PUT_AWAY, ids)
    }

    pub fn skill_modules(&self) -> [Option<Modifier>; 2] {
        let [ability, ultimate] = self.skill_modules;
        [ultimate, ability]
    }

    /// Only select a weapon, gadget or skill in its server-granted slot.
    pub fn accepts(&self, request: &EquipRequest) -> bool {
        self.weapons.iter().flatten().map(|weapon| weapon.item).chain(self.gadget)
            .chain(self.skills.into_iter().flatten()).any(|item| item.instance == request.item
                && item.item_type == request.item_type && item.slot == request.slot)
            || self.sidearm.as_ref().is_some_and(|weapon| weapon.item.item_type == request.item_type
                && (weapon.item.instance == Id::NULL || weapon.item.instance == request.item))
    }

    /// A bot's equip request for a granted item; `put_away` writes the client's request that puts a thrown
    /// ability away (action 3 in the idle slot 9).
    pub(super) fn write_bot_equip(&self, w: &mut Writer, codec: Codec, instance: Id, sequence: u32, put_away: bool) {
        let (item, modifiers) = self.weapons.iter().flatten()
            .find(|weapon| weapon.item.instance == instance)
            .map(|weapon| (weapon.item, weapon.modifiers.as_slice()))
            .or_else(|| self.gadget.filter(|item| item.instance == instance).map(|item| (item, &[][..])))
            .or_else(|| self.skills.iter().flatten().zip(&self.skill_modules)
                .find(|(item, _)| item.instance == instance).map(|(item, module)| (*item, module.as_slice())))
            .expect("the bot equips a granted item");
        w.uint(sequence);
        w.int(EQUIP);
        w.int(if put_away { PUT_AWAY } else { EQUIP_ITEM });
        w.raw_id(super::world::LOCAL_PLAYER);
        if put_away {
            write_item_in_pouch(w, &Item { slot: 9, ..item }, modifiers, codec, SKILL_POUCH);
        } else {
            write_item(w, &item, modifiers, codec);
        }
        w.uint(1);
        w.uint(0);
        w.byte(sequence as u8);
    }

    /// The item in `other` that stands for `instance` here: the same item type at the same place
    /// among this inventory's items of that type.
    pub fn counterpart(&self, other: &Inventory, instance: Id) -> Option<Id> {
        let items = self.items();
        let position = items.iter().position(|&(item, _)| item == instance)?;
        let item_type = items[position].1;
        let rank = items[..position].iter().filter(|&&(_, other_type)| other_type == item_type).count();
        other.items().into_iter().filter(|&(_, other_type)| other_type == item_type).nth(rank).map(|(item, _)| item)
    }

    /// The type of the item `instance`, if this inventory holds it.
    pub fn item_type(&self, instance: Id) -> Option<Id> {
        self.items().into_iter().find(|&(item, _)| item == instance).map(|(_, item_type)| item_type)
    }

    /// Every item instance with its type: weapons with their attachments, gadget, skills,
    /// skill modules and outfit.
    fn items(&self) -> Vec<(Id, Id)> {
        let mut items = Vec::new();
        for weapon in self.weapons.iter().flatten() {
            items.push((weapon.item.instance, weapon.item.item_type));
            items.extend(weapon.modifiers.iter().map(|modifier| (modifier.instance, modifier.item_type)));
        }
        items.extend(self.gadget.iter().chain(self.skills.iter().flatten()).chain(&self.granted_sidearm).chain(&self.outfit).map(|item| (item.instance, item.item_type)));
        items.extend(self.skill_modules.iter().flatten().map(|modifier| (modifier.instance, modifier.item_type)));
        items.extend(self.stowed_c4.map(|(item, _)| (item.instance, item.item_type)));
        items
    }

    /// Only a granted grenade with remaining ammunition may create a thrown item; returns its
    /// item type and mechanic. Practice deduplicates the request before calling this.
    pub fn consume_throw(&mut self, request: &ThrowRequest) -> Option<(Id, ThrownImpact)> {
        let item = self.gadget.filter(|item| item.instance == request.item)?;
        let Some(Mechanic::ThrownImpact(grenade)) = content::get().ability(item.item_type)?.mechanic else { return None };
        if !request.matches_grenade(&grenade) { return None; }
        let ammo = self.gadget_ammo.as_mut().filter(|ammo| ammo.clip + ammo.reserve != 0)?;
        if ammo.clip != 0 { ammo.clip -= 1; } else { ammo.reserve -= 1; }
        Some((item.item_type, grenade))
    }

    /// The client's swap of a deployed C4 with its detonator in the gadget slot, and back. The detonator is a new
    /// item the server adds and equips like a granted gadget; the C4 returns by being equipped again. Returns the
    /// inventory frames when the swap applies.
    pub fn swap_c4(&mut self, build: &Build, agent: Id, request: &EquipRequest, ids: &mut IdTable) -> Option<Vec<u8>> {
        let (c4, detonator) = (content::C4, content::C4_DETONATOR);
        if !request.c4_swap || request.slot != GADGET_SLOT { return None; }
        let (add, equip, destroy) = (build.events.inventory_add, build.events.inventory_equip, build.events.inventory_destroy);
        let route = |delimiter| Route { codec: build.codec, delimiter, agent };
        if request.item_type == detonator && let Some(c4_item) = self.gadget.filter(|item| item.item_type == c4) {
            let instance = self.instance();
            let item = Item { instance, item_type: detonator, slot: GADGET_SLOT, flags: c4_item.flags };
            let ammo = content::get().ammo(detonator)?;
            let mut frames = events::announce(build, ids, &[detonator, item.instance]);
            frames.extend(add_item(route(add), self.sequence(), &item, &[], u16::try_from(GADGET_SLOT).expect("gadget slot"), ids));
            frames.extend(equip_item(route(equip), self.sequence(), &item, &[], EQUIP_STOWED, ids));
            frames.extend(ammo_snapshot(build, agent, &[(item.instance, ammo)], ids));
            self.stowed_c4 = Some((self.gadget.expect("a C4"), self.gadget_ammo));
            self.gadget = Some(item);
            self.gadget_ammo = Some(ammo);
            Some(frames)
        } else if request.item_type == c4 && self.gadget.is_some_and(|item| item.item_type == detonator)
            && let Some((item, ammo)) = self.stowed_c4.take() {
            let detonator_item = self.gadget.expect("a detonator");
            let mut frames = equip_item(route(equip), self.sequence(), &item, &[], EQUIP_STOWED, ids);
            frames.extend(destroy_item(build.codec, destroy, agent, self.sequence(), detonator_item.instance, ids));
            if let Some(ammo) = ammo { frames.extend(ammo_snapshot(build, agent, &[(item.instance, ammo)], ids)); }
            self.gadget = Some(item);
            self.gadget_ammo = ammo;
            Some(frames)
        } else {
            None
        }
    }

    pub fn is_c4_detonator(&self, item: Id) -> bool {
        self.gadget.is_some_and(|gadget| gadget.instance == item && gadget.item_type == content::C4_DETONATOR)
    }

    /// A picked-up gadget of `item_type` returns one charge to the equipped gadget, up to its authored capacity.
    /// None when the gadget slot holds another item.
    pub fn return_gadget(&mut self, build: &Build, agent: Id, item_type: Id, ids: &IdTable) -> Option<Vec<u8>> {
        let item = self.gadget.filter(|item| item.item_type == item_type)?;
        let full = content::get().ammo(item_type)?;
        let ammo = self.gadget_ammo.as_mut()?;
        if ammo.clip < full.clip { ammo.clip += 1; } else if ammo.reserve < full.reserve { ammo.reserve += 1; }
        Some(ammo_snapshot(build, agent, &[(item.instance, *ammo)], ids))
    }

    pub fn replenish_gadget(&mut self, build: &Build, agent: Id, ids: &IdTable) -> Vec<u8> {
        if let Some((item, ammo)) = &mut self.stowed_c4 {
            *ammo = content::get().ammo(item.item_type);
            return ammo_snapshot(build, agent, &[(item.instance, ammo.expect("C4 ammunition"))], ids);
        }
        let Some(item) = self.gadget else { return Vec::new() };
        let Some(ammo) = content::get().ammo(item.item_type) else { return Vec::new() };
        self.gadget_ammo = Some(ammo);
        ammo_snapshot(build, agent, &[(item.instance, ammo)], ids)
    }

    /// The caller deduplicates actions, and counts a fired action's rounds with `Ammo::spent`. None rejects ownership/ammo violations; Some(true) requests
    /// an ammo snapshot. Every reload end needs that snapshot to release the client's firing gate.
    pub fn on_weapon(&mut self, action: &WeaponAction) -> Option<bool> {
        let is_sidearm = self.is_sidearm(action.item);
        if is_sidearm && action.reload_state != 0 {
            return None;
        }
        let weapon = self.weapons.iter_mut().chain([&mut self.signature, &mut self.ability_weapon, &mut self.sidearm]).flatten().find(|weapon|
            weapon.item.instance == action.item && weapon.item.item_type == action.item_type)?;
        let mut next = weapon.clone();
        if let Some(operations) = &action.ammo_operations {
            // S3 reports the resulting clip/reserve in ammo transactions (281e950).
            // Apply the whole operation list before checking conservation: a reload may
            // report its increased clip before its decreased reserve.
            for operation in operations {
                if let Some(clip) = operation.clip { next.ammo.clip = clip; }
                if let Some(reserve) = operation.reserve { next.ammo.reserve = reserve; }
            }
            if !operations.is_empty() && operations.iter().all(|operation| operation.kind == AMMO_FIRE) {
                // Every fired action spends a round here, whatever clip it reports: a snapshot that was
                // in flight while the client fired puts older rounds back into the client's clip.
                if !(0..=weapon.capacity).contains(&next.ammo.clip) { return None; }
                next.ammo = weapon.ammo.fired(next.ammo.clip)?;
                *weapon = next;
                // The client predicted this round. A snapshot would arrive a round trip late and undo
                // the rounds fired since; the next reload confirms the count.
                return Some(false);
            }
            // A client that counts more rounds than the server still finishes its reload, with the
            // server's rounds. Refusing it would leave the client's firing gate closed.
            let total = weapon.ammo.clip + weapon.ammo.reserve;
            if !is_sidearm && (0..=weapon.capacity).contains(&next.ammo.clip) && next.ammo.reserve >= 0
                && i64::from(next.ammo.clip) + i64::from(next.ammo.reserve) > i64::from(total)
            {
                next.ammo.clip = next.ammo.clip.min(total);
                next.ammo.reserve = total - next.ammo.clip;
            }
            if !(0..=weapon.capacity).contains(&next.ammo.clip) || next.ammo.reserve < 0
                || (is_sidearm && next.ammo.reserve != 0)
                || i64::from(next.ammo.clip) + i64::from(next.ammo.reserve)
                    > i64::from(weapon.ammo.clip) + i64::from(weapon.ammo.reserve)
            {
                return None;
            }
            *weapon = next;
            // Even unchanged final transactions release the client's confirmation gate.
            return Some(!operations.is_empty());
        }
        if !(0..=weapon.capacity).contains(&action.clip_ammo) {
            return None;
        }
        match action.reload_state {
            0 | 1 | 3 => {
                // Firing and non-final reload steps cannot create rounds.
                if action.clip_ammo > weapon.ammo.clip { return None; }
                next.ammo.clip = action.clip_ammo;
                if action.reload_state == 1 { next.reloading = true; }
                if action.reload_state == 3 { next.reloading = false; }
            }
            4 => {
                if !weapon.reloading { return None; }
                let transferred = (weapon.capacity - weapon.ammo.clip).min(weapon.ammo.reserve);
                next.ammo.clip += transferred;
                next.ammo.reserve -= transferred;
                if action.clip_ammo != next.ammo.clip { return None; }
                next.reloading = false;
            }
            _ => return None,
        }
        let confirm = next.ammo != weapon.ammo || matches!(action.reload_state, 3 | 4);
        *weapon = next;
        Some(confirm)
    }

    /// A signature weapon starts each use full (`myRefillClipAmmoOnUnEquip`, `myRefillReserveAmmoOnUnEquip`).
    pub fn refill_signature(&mut self, build: &Build, agent: Id, ids: &IdTable) -> Vec<u8> {
        let Some(weapon) = &mut self.signature else { return Vec::new() };
        weapon.ammo = Ammo { clip: weapon.capacity, reserve: weapon.starting_reserve };
        weapon.reloading = false;
        ammo_snapshot(build, agent, &[(weapon.item.instance, weapon.ammo)], ids)
    }

    pub fn ammunition(&self) -> Vec<(Id, Ammo)> {
        self.weapons.iter().chain([&self.signature, &self.ability_weapon, &self.sidearm]).flatten().map(|weapon| (weapon.item.instance, weapon.ammo)).collect()
    }

    /// Draws the granted shield sidearm: no client graph equips it, and the shield graph cancels
    /// itself when the held weapon is anything else.
    pub fn activate_sidearm(&mut self, build: &Build, agent: Id, item_type: Id, ammo: Ammo, ids: &IdTable) -> Vec<u8> {
        let item = self.granted_sidearm.unwrap_or(Item::new(Id::NULL, item_type, SIGNATURE_SLOT));
        self.sidearm = Some(Weapon::new(build, item, ammo, Vec::new()));
        if item.instance == Id::NULL { return Vec::new(); }
        let equip = Route { codec: build.codec, delimiter: build.events.inventory_equip, agent };
        let mut frames = ammo_snapshot(build, agent, &[(item.instance, ammo)], ids);
        frames.extend(equip_item(equip, self.sequence(), &item, &[], EQUIP_WEAPON, ids));
        frames
    }

    /// Ends the shield sidearm and draws the selected primary or secondary again.
    pub fn holster_sidearm(&mut self, build: &Build, agent: Id, ids: &IdTable) -> Vec<u8> {
        if self.sidearm.take().is_none() { return Vec::new(); }
        let Some(selected) = &self.weapons[self.selected_weapon] else { return Vec::new() };
        let (item, modifiers) = (selected.item, selected.modifiers.clone());
        let equip = Route { codec: build.codec, delimiter: build.events.inventory_equip, agent };
        equip_item(equip, self.sequence(), &item, &modifiers, EQUIP_WEAPON, ids)
    }

    pub fn bind_sidearm(&mut self, instance: Id, item_type: Id) -> bool {
        let Some(weapon) = &mut self.sidearm else { return false };
        if weapon.item.item_type != item_type || instance == Id::NULL {
            return false;
        }
        if weapon.item.instance == Id::NULL {
            weapon.item.instance = instance;
        }
        weapon.item.instance == instance
    }

    pub fn clear_sidearm(&mut self) -> Option<Id> {
        self.sidearm.take().map(|weapon| weapon.item.instance).filter(|&id| id != Id::NULL)
    }

    /// The shield sidearm once its item is granted, as a held weapon.
    pub fn sidearm_weapon(&self) -> Option<HeldWeapon> {
        let weapon = self.sidearm.as_ref().filter(|weapon| weapon.item.instance != Id::NULL)?;
        Some(HeldWeapon { item: weapon.item.instance, item_type: weapon.item.item_type, ammo: weapon.ammo, capacity: weapon.capacity })
    }

    #[cfg(test)]
    pub fn has_sidearm(&self) -> bool {
        self.sidearm.is_some()
    }

    pub fn is_sidearm(&self, item: Id) -> bool {
        self.sidearm.as_ref().is_some_and(|weapon| weapon.item.instance != Id::NULL && weapon.item.instance == item)
    }

    pub fn is_signature(&self, item: Id) -> bool {
        self.signature.as_ref().is_some_and(|weapon| weapon.item.instance == item)
    }

    pub fn is_skill_weapon(&self, item: Id) -> bool {
        self.is_signature(item) || self.ability_weapon.as_ref().is_some_and(|weapon| weapon.item.instance == item) || self.is_sidearm(item)
    }

    /// Whether the granted weapon `item` fires suppressed.
    pub fn suppressed(&self, item: Id) -> bool {
        self.weapons.iter().chain([&self.signature, &self.ability_weapon, &self.sidearm]).flatten()
            .find(|weapon| weapon.item.instance == item)
            .is_some_and(|weapon| content::get().suppressed(weapon.item.item_type, weapon.modifiers.iter().map(|modifier| modifier.item_type)))
    }

    /// The drawn primary or secondary weapon.
    pub fn held_weapon(&self) -> Option<HeldWeapon> {
        let weapon = self.weapons[self.selected_weapon].as_ref()?;
        Some(HeldWeapon { item: weapon.item.instance, item_type: weapon.item.item_type, ammo: weapon.ammo, capacity: weapon.capacity })
    }

    pub fn weapon(&self, item: Id) -> Option<(Ammo, CombatBonus)> {
        self.weapons.iter().chain([&self.signature, &self.ability_weapon, &self.sidearm]).flatten().find(|weapon| weapon.item.instance == item)
            .map(|weapon| (weapon.ammo, weapon.bonus))
    }

    /// Current authoritative counts, after all accepted actions in the batch.
    pub fn snapshot(&self, build: &Build, agent: Id, ids: &IdTable) -> Vec<u8> {
        ammo_snapshot(build, agent, &self.ammunition(), ids)
    }

    pub fn refill_ability_weapon(&mut self) {
        if let Some(weapon) = &mut self.ability_weapon {
            weapon.ammo = Ammo { clip: weapon.capacity, reserve: weapon.starting_reserve };
        }
    }

    /// Fills the magazines of weapons that are not reloading; a reload in progress ends
    /// with the client's own count, which a full magazine would contradict.
    pub fn refill_magazines(&mut self) {
        for weapon in self.weapons.iter_mut().flatten().filter(|weapon| !weapon.reloading) {
            weapon.ammo.clip = weapon.capacity;
        }
    }

    /// A loadout weapon's group and ammunition.
    pub fn loadout_weapon(&self, item: Id) -> Option<(WeaponGroup, Ammo)> {
        let weapon = self.weapons.iter().flatten().find(|weapon| weapon.item.instance == item)?;
        Some((content::get().weapon_group(weapon.item.item_type)?, weapon.ammo))
    }

    pub(super) fn dropped_weapon(&self, item: Id) -> Option<super::weapon_drops::Weapon> {
        let weapon = self.weapons.iter().flatten().find(|weapon| weapon.item.instance == item)?;
        weapon.dropped()
    }

    pub(super) fn swap_weapon(&mut self, build: &Build, instance: Id, incoming: &super::weapon_drops::Weapon,
        ids: &mut IdTable) -> anyhow::Result<Option<(super::weapon_drops::Weapon, Vec<u8>)>> {
        let Some(old) = self.weapons[self.selected_weapon].as_ref() else { return Ok(None) };
        let Some(mut dropped) = old.dropped() else { return Ok(None) };
        let fitted = Fitted::new(&incoming.loadout, old.item.slot)?;
        let agent = super::world::LOCAL_PLAYER;
        let borrowed = ItemFlags { preset: false, borrowed: true };
        let item = Item { instance, item_type: fitted.item_type, slot: fitted.slot, flags: borrowed };
        let modifiers: Vec<_> = fitted.modifiers.iter().map(|&(item_type, socket)|
            Modifier { instance: self.instance(), item_type, socket, pouch: 0, flags: borrowed }).collect();
        let wanted: Vec<_> = [agent, item.instance, item.item_type].into_iter()
            .chain(modifiers.iter().flat_map(|modifier| [modifier.instance, modifier.item_type])).collect();
        let mut frames = events::announce(build, ids, &wanted);
        let add = Route { codec: build.codec, delimiter: build.events.inventory_add, agent };
        let equip = Route { codec: build.codec, delimiter: build.events.inventory_equip, agent };
        frames.extend(add_item(add, self.sequence(), &item, &modifiers, (self.selected_weapon + 1) as u16, ids));
        frames.extend(equip_item(equip, self.sequence(), &item, &modifiers, EQUIP_WEAPON, ids));

        let mut replacement = Weapon::new(build, item, fitted.ammo, modifiers);
        replacement.ammo = incoming.ammo;
        if dropped.group == incoming.group {
            // Walk-over pickup may already have moved rounds from this magazine to the soldier.
            replacement.ammo.clip += dropped.take_rounds(incoming.original_clip - replacement.ammo.clip);
            replacement.ammo.reserve += dropped.take_rounds(replacement.starting_reserve - replacement.ammo.reserve);
        }
        dropped.original_clip = dropped.ammo.clip;
        let old = self.weapons[self.selected_weapon].replace(replacement).expect("selected weapon");
        for instance in old.attachments().chain([old.item.instance]) {
            frames.extend(destroy_item(build.codec, build.events.inventory_destroy, agent, self.sequence(), instance, ids));
        }
        frames.extend(self.snapshot(build, agent, ids));
        Ok(Some((dropped, frames)))
    }

    /// How many rounds the first eligible weapon of this group can take.
    pub fn reserve_room(&self, group: WeaponGroup) -> i32 {
        self.weapons.iter().flatten().find(|weapon| weapon.ammo.reserve < weapon.starting_reserve
            && content::get().weapon_group(weapon.item.item_type) == Some(group))
            .map_or(0, |weapon| weapon.starting_reserve - weapon.ammo.reserve)
    }

    /// Adds picked-up rounds to the reserve of the loadout weapon of `group`, up to its starting reserve.
    pub fn take_rounds(&mut self, group: WeaponGroup, rounds: i32) {
        if let Some(weapon) = self.weapons.iter_mut().flatten().find(|weapon| weapon.ammo.reserve < weapon.starting_reserve
            && content::get().weapon_group(weapon.item.item_type) == Some(group)) {
            weapon.ammo.reserve = weapon.ammo.reserve.saturating_add(rounds).min(weapon.starting_reserve);
        }
    }

    /// Practice replenishes reserve rounds without changing the magazine or reload state.
    pub fn replenish_reserves(&mut self) {
        for weapon in self.weapons.iter_mut().flatten() {
            weapon.ammo.reserve = weapon.starting_reserve;
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Weapon {
    item: Item,
    capacity: i32,
    starting_reserve: i32,
    ammo: Ammo,
    reloading: bool,
    modifiers: Vec<Modifier>,
    bonus: CombatBonus,
}

impl Weapon {
    fn new(build: &Build, item: Item, ammo: Ammo, modifiers: Vec<Modifier>) -> Self {
        let mut bonus = CombatBonus::default();
        for modifier in &modifiers {
            if let Some(&value) = build.combat.modifiers.get(&modifier.item_type) { bonus.add(value); }
        }
        Self { item, capacity: ammo.clip, starting_reserve: ammo.reserve, ammo, reloading: false, modifiers, bonus }
    }

    fn attachments(&self) -> impl Iterator<Item = Id> + '_ {
        self.modifiers.iter().map(|modifier| modifier.instance)
    }

    fn dropped(&self) -> Option<super::weapon_drops::Weapon> {
        let group = content::get().weapon_group(self.item.item_type)?;
        let loadout = LoadoutWeapon { item_type: self.item.item_type,
            modifiers: self.modifiers.iter().map(|modifier| modifier.item_type).collect() };
        Some(super::weapon_drops::Weapon { loadout, group, ammo: self.ammo, original_clip: self.ammo.clip })
    }
}

/// Grants and equips an NPC's primary weapon item (e.g. Scrap Turret's `npc_weapon_player_turret_ballistic`)
/// so the client binds the AI weapon usage and renders firing visuals/tracers.
pub(super) fn grant_npc_weapon(build: &Build, agent: Id, instance: Id, item_type: Id, ids: &IdTable) -> Vec<u8> {
    let add = Route { codec: build.codec, delimiter: build.events.inventory_add, agent };
    let equip = Route { codec: build.codec, delimiter: build.events.inventory_equip, agent };
    let item = Item::new(instance, item_type, PRIMARY_SLOT);
    let mut frames = add_item(add, 1, &item, &[], 0, ids);
    frames.extend(equip_item(equip, 2, &item, &[], EQUIP_WEAPON, ids));
    frames
}

/// The S3 ammo operation of a fired round (`AmmoOperation::kind`).
const AMMO_FIRE: i32 = 5;

impl Ammo {
    /// The ammunition after a fired action that reports `clip` rounds left: at least one round less.
    /// None without a round to fire.
    fn fired(self, clip: i32) -> Option<Self> {
        if self.clip > 0 { return Some(Self { clip: clip.min(self.clip - 1), ..self }); }
        // The client still had a round in its clip; it comes out of the reserve.
        (self.reserve > 0).then(|| Self { reserve: self.reserve - 1, ..self })
    }

    /// Rounds a fired action took, from this ammunition to `after`.
    pub fn spent(self, after: Self) -> i32 {
        if self.clip == 0 && after.clip == 0 { self.reserve - after.reserve } else { self.clip - after.clip }
    }
}

/// Agent snapshot (flag 2) with mask 0x400000: maps of clip and reserve rounds per
/// weapon instance (16af440 at +1912 and +1928, applied through the ammo component's virtual
/// +104 and +112), then the per-item list at +1944, left empty.
pub fn ammo_snapshot(build: &Build, agent: Id, weapons: &[(Id, Ammo)], ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    w.id(agent);
    w.byte(2); // Snapshot flag.
    w.u64(0x40_0000); // Field mask.
    for reserve in [false, true] {
        w.uint(u32::try_from(weapons.len()).expect("weapon count"));
        for (instance, ammo) in weapons {
            w.id(*instance);
            w.int(if reserve { ammo.reserve } else { ammo.clip });
        }
    }
    w.uint(0);
    w.into_message(build.events.health_snapshot)
}

/// A drawn weapon: its item, item type, ammunition and clip capacity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeldWeapon {
    pub item: Id,
    pub item_type: Id,
    pub ammo: Ammo,
    pub capacity: i32,
}

/// Native `ItemProperties` trailing flags copied into `item + 0xC0`:
/// - `preset` (`props + 34` -> bit `0x10`): preset/temporary loadout item
/// - `borrowed` (`props + 35` -> bit `0x08`): picked-up/dropped weapon
/// The client bypasses store ownership, Prestige, and level gates when either bit is set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct ItemFlags {
    pub preset: bool,
    pub borrowed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Item {
    instance: Id,
    item_type: Id,
    slot: i32,
    flags: ItemFlags,
}

impl Item {
    fn new(instance: Id, item_type: Id, slot: i32) -> Self {
        Self { instance, item_type, slot, flags: ItemFlags::default() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Modifier {
    instance: Id,
    item_type: Id,
    socket: i32,
    pouch: i32,
    flags: ItemFlags,
}

/// Item base: IDs, native default properties (17deff0), then the signed inventory pouch.
fn write_item_base(w: &mut Writer, instance: Id, item_type: Id, pouch: i32, flags: ItemFlags) {
    w.id(instance);
    w.id(item_type);
    write_item_properties_with_flags(w, flags);
    w.int(pouch); // +40 InventoryItemPouchType.
}

pub(super) fn write_item_properties(w: &mut Writer) {
    write_item_properties_with_flags(w, ItemFlags::default());
}

fn write_item_properties_with_flags(w: &mut Writer, flags: ItemFlags) {
    // Properties 18ba460: four raw bytes, +16 = 1, +20, +24 = -1, two bytes, +28 = 17, two flags.
    w.raw(&[0; 4]);
    w.uint(1);
    w.int(0);
    w.int(-1);
    w.byte(0);
    w.byte(0);
    w.int(17);
    w.boolean(flags.preset);
    w.boolean(flags.borrowed);
}

/// Item 168da40 with its attachments (modifier items 168d960: base, socket +88, nested list).
fn write_item(w: &mut Writer, item: &Item, modifiers: &[Modifier], codec: Codec) {
    let pouch = if matches!(item.slot, ABILITY_SLOT | ULTIMATE_SLOT) { SKILL_POUCH } else { 0 };
    write_item_in_pouch(w, item, modifiers, codec, pouch);
}

pub(super) fn write_skill_selection(w: &mut Writer, instance: Id, item_type: Id, module: Option<Modifier>, codec: Codec) {
    let item = Item::new(instance, item_type, -1);
    let pouch = if instance == Id::NULL { 0 } else { SKILL_POUCH };
    write_item_in_pouch(w, &item, module.as_slice(), codec, pouch);
}

fn write_item_in_pouch(w: &mut Writer, item: &Item, modifiers: &[Modifier], codec: Codec, pouch: i32) {
    write_item_base(w, item.instance, item.item_type, pouch, item.flags);
    w.int(0); // +88 category flags
    w.int(item.slot); // +92
    w.uint(u32::try_from(modifiers.len()).expect("modifier count")); // +96
    for modifier in modifiers {
        write_item_base(w, modifier.instance, modifier.item_type, modifier.pouch, modifier.flags);
        w.int(modifier.socket);
        w.uint(0); // Nested modifiers.
    }
    w.uint(0); // +112 ID list
    if codec == Codec::Season2 {
        w.uint(0); // +128 customization: value,
        w.uint(0); //   entries
    }
}

/// Outer inventory action: agent, clock, sequence, kind.
fn action(w: &mut Writer, agent: Id, sequence: u32, kind: i32, codec: Codec) {
    w.id(agent);
    if codec == Codec::Season2 { w.i64(0); }
    w.uint(sequence);
    w.int(kind);
}

/// Where an inventory action goes: the build's codecs, its event and the acting agent.
#[derive(Debug, Clone, Copy)]
struct Route {
    codec: Codec,
    delimiter: u16,
    agent: Id,
}

fn add_item(route: Route, sequence: u32, item: &Item, modifiers: &[Modifier], add_value: u16, ids: &IdTable) -> Vec<u8> {
    let Route { codec, delimiter, agent } = route;
    let mut w = Writer::with_ids(ids);
    action(&mut w, agent, sequence, ADD_ITEM, codec);
    w.id(agent); // Recipient.
    w.id(Id::NULL); // Second recipient.
    w.byte(0); // Destination.
    w.u16(add_value); // Preserve the successful Add values; this field is not item +92.
    write_item(&mut w, item, modifiers, codec);
    w.into_message(delimiter)
}

/// DestroyItem: owner, item, delete flag and a second flag. (true, false) also deletes attachments.
fn destroy_item(codec: Codec, delimiter: u16, agent: Id, sequence: u32, item: Id, ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    action(&mut w, agent, sequence, DESTROY, codec);
    w.id(agent);
    w.id(item);
    w.boolean(true);
    w.boolean(false);
    w.into_message(delimiter)
}

fn equip_item(route: Route, sequence: u32, item: &Item, modifiers: &[Modifier], equip_action: i32, ids: &IdTable)
    -> Vec<u8> {
    let Route { codec, delimiter, agent } = route;
    let mut w = Writer::with_ids(ids);
    action(&mut w, agent, sequence, EQUIP, codec);
    w.int(equip_action);
    w.id(agent);
    if equip_action == PUT_AWAY {
        write_item_in_pouch(&mut w, &Item { slot: 9, ..*item }, modifiers, codec, SKILL_POUCH);
    } else {
        write_item(&mut w, item, modifiers, codec);
    }
    if codec == Codec::Season2 { w.uint(EQUIP_FLAGS); } else { w.byte(EQUIP_FLAGS as u8); }
    w.uint(0); // ID list.
    w.byte(0xff); // +208, native default -1.
    w.into_message(delimiter)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{season2, season3};
    use crate::game::world::LOCAL_PLAYER;
    use crate::wire::{Message, hex};

    const ASSAULT: &str = "EC556D615F737E2800030008DA78AECE";

    fn table() -> IdTable {
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, Id { low: 42, high: 0 }, LOCAL_PLAYER, Id { low: 3, high: 0 }, Id { low: 4, high: 0 },
            Id { low: 5, high: 0 }]);
        ids
    }

    fn preset(guid: &str) -> &'static Loadout {
        content::get().loadout(Id::from_guid(guid).unwrap()).unwrap()
    }

    fn instance(low: u64) -> Id {
        Id { low, high: 0x1_0000_0000 }
    }

    #[test]
    fn c4_swaps_preserve_spent_ammo_and_only_the_owned_detonator_can_trigger() {
        let build = season3();
        let mut inventory = Inventory::default();
        let mut ids = table();
        let mut loadout = preset(ASSAULT).clone();
        loadout.gadget = Some(content::C4);
        inventory.grant(build, LOCAL_PLAYER, &loadout, &mut ids).unwrap();
        let c4 = inventory.gadget.unwrap();
        let frame = Message::parse(&fixture!("season3-c4-throw-input")).unwrap();
        let mut request = crate::game::input::decode(build, &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        request.item = c4.instance;
        assert!(inventory.consume_throw(&request).is_some());
        let remaining = inventory.gadget_ammo;
        let frame = Message::parse(&fixture!("season3-c4-swap-input")).unwrap();
        let batch = crate::game::input::decode(build, &frame.body, LOCAL_PLAYER, None).unwrap();
        let swap = batch.equip_requests.iter().find(|request| request.c4_swap).unwrap();
        assert!(inventory.swap_c4(build, LOCAL_PLAYER, swap, &mut ids).is_some());
        let detonator = inventory.gadget.unwrap();
        assert_ne!(detonator.instance, swap.item);
        assert!(inventory.is_c4_detonator(detonator.instance));
        assert!(!inventory.is_c4_detonator(swap.item));
        assert!(inventory.swap_c4(build, LOCAL_PLAYER, swap, &mut ids).is_none());
        let frame = Message::parse(&fixture!("season3-c4-swap-back-input")).unwrap();
        let batch = crate::game::input::decode(build, &frame.body, LOCAL_PLAYER, None).unwrap();
        let swap = batch.equip_requests.iter().find(|request| request.c4_swap).unwrap();
        assert!(inventory.swap_c4(build, LOCAL_PLAYER, swap, &mut ids).is_some());
        assert_eq!(inventory.gadget, Some(c4));
        assert_eq!(inventory.gadget_ammo, remaining);
        assert!(!inventory.is_c4_detonator(detonator.instance));
    }

    #[test]
    fn c4_quick_detonation_uses_an_owned_listener_and_preserves_the_spare_charge() {
        use crate::game::{remote_player::Shown, skills::NodeFinished};
        let build = season3();
        let mut inventory = Inventory::default();
        let mut ids = table();
        let mut loadout = preset(ASSAULT).clone();
        loadout.gadget = Some(content::C4);
        inventory.grant(build, LOCAL_PLAYER, &loadout, &mut ids).unwrap();
        let frame = Message::parse(&fixture!("season3-c4-throw-input")).unwrap();
        let mut request = crate::game::input::decode(build, &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        request.item = inventory.gadget.unwrap().instance;
        let mut abilities = crate::game::abilities::Abilities::new(None);
        abilities.on_throws(build, &mut inventory, &[request.clone()], &mut ids, 1000,
            request.input_clock as u64, request.origin);
        abilities.tick(build, &mut inventory, &mut ids, 5000, 5000);
        let impact = abilities.take_shown().into_iter().find_map(|shown| match shown {
            Shown::Grenade { instance, .. } => Some(instance), _ => None,
        }).unwrap();
        let spare = inventory.gadget_ammo.unwrap();
        assert_eq!(spare.clip + spare.reserve, 1);
        let captured = Message::parse(&fixture!("season3-c4-quick-trigger-input")).unwrap();
        assert_eq!(captured.opcode, build.events.skill_node_finished.unwrap());
        let captured = NodeFinished::parse(&captured.body, LOCAL_PLAYER).unwrap();
        assert_eq!(captured.node, 8633);
        assert!(abilities.on_node_finished(build, captured, &ids, 6000, false).is_empty(), "another graph cannot trigger our charges");
        let quick = NodeFinished { instance: impact, ..captured };
        assert!(abilities.on_node_finished(build, NodeFinished { node: 8632, ..quick }, &ids, 6000, false).is_empty(),
            "only the verified quick-trigger listener authorizes detonation");
        assert!(!abilities.on_node_finished(build, quick, &ids, 6000, false).is_empty());
        assert!(abilities.on_node_finished(build, quick, &ids, 6001, false).is_empty(), "retransmissions cannot repeat a blast");
        assert_eq!(inventory.gadget_ammo, Some(spare));
        assert_eq!(inventory.gadget.unwrap().item_type, content::C4, "no detonator swap spends the spare charge");
        abilities.tick(build, &mut inventory, &mut ids, 6100, 6100);
        assert_eq!(abilities.take_detonated().len(), 1);
        request.echo.sequence += 1;
        for object in &mut request.object_ids { object.low += 100; }
        assert!(!abilities.on_throws(build, &mut inventory, &[request.clone()], &mut ids, 7000,
            request.input_clock as u64, request.origin).is_empty(), "the spare charge is still throwable");
        assert!(abilities.on_node_finished(build, quick, &ids, 7001, false).is_empty(), "an old listener cannot detonate a later throw");
        assert!(abilities.take_detonated().is_empty());
    }

    #[test]
    fn a_shot_c4_explodes_alone_as_the_shooters_and_leaves_the_other_charges_down() {
        use crate::game::remote_player::Shown;
        let build = season3();
        let mut inventory = Inventory::default();
        let mut ids = table();
        let mut loadout = preset(ASSAULT).clone();
        loadout.gadget = Some(content::C4);
        inventory.grant(build, LOCAL_PLAYER, &loadout, &mut ids).unwrap();
        let frame = Message::parse(&fixture!("season3-c4-throw-input")).unwrap();
        let mut request = crate::game::input::decode(build, &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        request.item = inventory.gadget.unwrap().instance;
        let mut abilities = crate::game::abilities::Abilities::new(None);
        abilities.on_throws(build, &mut inventory, &[request.clone()], &mut ids, 1000, request.input_clock as u64, request.origin);
        abilities.tick(build, &mut inventory, &mut ids, 5000, 5000);
        request.echo.sequence += 1;
        for object in &mut request.object_ids { object.low += 100; }
        abilities.on_throws(build, &mut inventory, &[request.clone()], &mut ids, 6000, request.input_clock as u64, request.origin);
        abilities.tick(build, &mut inventory, &mut ids, 10_000, 10_000);
        abilities.take_shown();
        let placed = abilities.placed_c4();
        assert_eq!(placed.len(), 2);
        let (shot, kept) = (placed[0].0, placed[1].0);
        let frames = abilities.shoot_c4(build, shot, 7, &ids, 11_000);
        let mut expected = crate::game::skills::sync_bool(build, LOCAL_PLAYER, shot, 1, true, &ids);
        expected.extend(crate::game::events::wait_for_source(build, LOCAL_PLAYER, shot, 9826, &ids));
        assert_eq!(frames, expected, "no trajectory answer: the owner's HasDetonated would set off every charge");
        assert!(matches!(abilities.take_shown().as_slice(), [Shown::C4Detonated { instance, variable: 1, node: 9826 }] if *instance == shot));
        assert!(abilities.shoot_c4(build, shot, 7, &ids, 11_001).is_empty(), "a detonating charge cannot be shot again");
        abilities.tick(build, &mut inventory, &mut ids, 11_100, 11_100);
        let blasts = abilities.take_detonated();
        assert_eq!(blasts.len(), 1);
        assert_eq!(blasts[0].shot_by, Some(7));
        assert_eq!(abilities.placed_c4().into_iter().map(|(instance, _)| instance).collect::<Vec<_>>(), vec![kept]);
    }

    #[test]
    fn c4_blast_falls_off_as_its_impact_graph_scales_it() {
        let blast = season3().blasts[&content::C4];
        assert_eq!(blast.damage(1.), 150.);
        assert!((blast.damage(7.) - 45.).abs() < 1e-3, "0.3 x GadgetDamageC4 at GadgetRadiusC4");
        assert!(blast.damage(5.) < 100., "a thrower at the throw's usual landing distance survives");
        assert_eq!(blast.damage(7.1), 0.);
    }

    #[test]
    fn c4_waits_for_manual_detonation_and_clears_on_owner_death() {
        let build = season3();
        let mut inventory = Inventory::default();
        let mut ids = table();
        let mut loadout = preset(ASSAULT).clone();
        loadout.gadget = Some(content::C4);
        inventory.grant(build, LOCAL_PLAYER, &loadout, &mut ids).unwrap();
        let frame = Message::parse(&fixture!("season3-c4-throw-input")).unwrap();
        let mut request = crate::game::input::decode(build, &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        request.item = inventory.gadget.unwrap().instance;
        let mut abilities = crate::game::abilities::Abilities::new(None);
        assert!(!abilities.on_throws(build, &mut inventory, &[request.clone()], &mut ids, 1000,
            request.input_clock as u64, request.origin).is_empty());
        assert!(abilities.on_throws(build, &mut inventory, &[request.clone()], &mut ids, 1001,
            request.input_clock as u64, request.origin).is_empty());
        abilities.tick(build, &mut inventory, &mut ids, 5000, 5000);
        assert!(abilities.armed_mines(86_400_000).is_empty());
        assert!(abilities.take_detonated().is_empty());
        let mut dead_owner = abilities.clone();
        let cleanup = dead_owner.clear_mines(build, &ids);
        assert!(!cleanup.is_empty());
        let impact = abilities.take_shown().into_iter().find_map(|shown| match shown {
            crate::game::remote_player::Shown::Grenade { instance, .. } => Some(instance), _ => None,
        }).unwrap();
        let explosion = events::wait_for_source(build, LOCAL_PLAYER, impact, 9826, &ids);
        assert!(!cleanup.windows(explosion.len()).any(|frame| frame == explosion),
            "owner death must not authorize the explosion gate");
        dead_owner.tick(build, &mut inventory, &mut ids, 6000, 6000);
        assert!(dead_owner.grenades.is_empty() && dead_owner.take_detonated().is_empty());
        let trigger = abilities.detonate_c4(build, &mut inventory, &mut ids, 6000);
        assert!(trigger.windows(explosion.len()).any(|frame| frame == explosion),
            "detonation must answer the impact graph before removing its charge");
        abilities.tick(build, &mut inventory, &mut ids, 6099, 6099);
        assert!(abilities.take_detonated().is_empty());
        abilities.tick(build, &mut inventory, &mut ids, 6100, 6100);
        let blasts = abilities.take_detonated();
        assert_eq!(blasts.len(), 1);
        assert_eq!(blasts[0].weapon(), content::C4);
        assert!(abilities.grenades.is_empty());
        assert!(abilities.detonate_c4(build, &mut inventory, &mut ids, 6001).is_empty());
        assert!(abilities.take_detonated().is_empty());
    }

    #[test]
    fn a_placed_mine_is_picked_up_by_its_owner_or_stopped_when_equipment_is_replaced() {
        const MINE: Id = Id { low: 0x5C42_1F5C_5FCD_F9AD, high: 0x0002_D8B4_7065_9181 };
        let build = season3();
        let mut inventory = Inventory::default();
        let mut ids = table();
        let mut loadout = preset(ASSAULT).clone();
        loadout.gadget = Some(MINE);
        inventory.grant(build, LOCAL_PLAYER, &loadout, &mut ids).unwrap();
        let full = content::get().ammo(MINE).unwrap();
        let frame = Message::parse(&fixture!("season3-c4-throw-input")).unwrap();
        let mut request = crate::game::input::decode(build, &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        request.item = inventory.gadget.unwrap().instance;
        let mut abilities = crate::game::abilities::Abilities::new(None);
        let throw = |abilities: &mut crate::game::abilities::Abilities, inventory: &mut Inventory, ids: &mut IdTable, at: u64| {
            let mut request = request.clone();
            request.echo.sequence += at as u32;
            request.object_ids = [instance(at), instance(at + 1)];
            assert!(!abilities.on_throws(build, inventory, &[request.clone()], ids, at, request.input_clock as u64, request.origin).is_empty());
            abilities.tick(build, inventory, ids, at + 4000, at + 4000);
            abilities.placed_mines()[0]
        };
        let (placed, position) = throw(&mut abilities, &mut inventory, &mut ids, 1000);
        assert_eq!(inventory.gadget_ammo.unwrap().clip + inventory.gadget_ammo.unwrap().reserve, full.clip + full.reserve - 1);
        let pickup = |state| crate::game::skills::Interaction { instance: placed, node: 9192, agent: LOCAL_PLAYER, state };
        let far = [position[0] + 4., position[1], position[2]];
        assert!(abilities.pick_up_mine(build, &mut inventory, &pickup(0), far, &ids).is_none(), "out of reach");
        assert!(abilities.pick_up_mine(build, &mut inventory, &pickup(2), position, &ids).is_none(), "an ended interaction");
        let frames = abilities.pick_up_mine(build, &mut inventory, &pickup(0), position, &ids).unwrap();
        assert!(abilities.placed_mines().is_empty());
        assert_eq!(inventory.gadget_ammo, Some(full));
        let ammo_answer = events::wait_for_source(build, LOCAL_PLAYER, placed, 9900, &ids);
        assert!(frames.windows(ammo_answer.len()).any(|frame| frame == ammo_answer));

        let (placed, _) = throw(&mut abilities, &mut inventory, &mut ids, 20_000);
        let frames = abilities.discard_placed(build, &ids);
        let stop = crate::game::skills::stop(build, LOCAL_PLAYER, placed, &ids);
        assert!(frames.windows(stop.len()).any(|frame| frame == stop), "a living owner's mine graph does not remove itself");
        assert!(abilities.placed_mines().is_empty());
    }

    #[test]
    fn repeated_remote_loadout_changes_cannot_reuse_another_soldiers_items() {
        let mut first = Inventory::for_agent(instance(0x30000));
        let mut second = Inventory::for_agent(instance(0x30001));
        let second_items: HashSet<_> = (0..1024).map(|_| second.instance()).collect();
        for _ in 0..1024 { assert!(!second_items.contains(&first.instance())); }
    }

    #[test]
    fn actions_match_the_native_verified_m4a1_test() {
        // Bodies that the original S2 codecs (168a5f0 / 168a950) round-tripped and that the
        // client applied live: agent index 2, M4A1 type index 6, instance index 7.
        let mut ids = table();
        let m4a1 = Id::from_guid("6ACD23B05EDFC6A500033109DC46488C").unwrap();
        let instance = Id::from_guid("00000000000000020000000100000000").unwrap();
        ids.add(&[m4a1, instance]);
        let item = Item::new(instance, m4a1, 1); // Original one-shot fixture, before the HUD correction.
        let add = Message::parse(&add_item(Route { codec: Codec::Season2, delimiter: 533, agent: LOCAL_PLAYER }, 100_000, &item, &[], 1, &ids)).unwrap();
        assert_eq!(hex::encode(&add.body), "0200a08d0608020000010706000000000100010000220000000200000000");
        let equip = Message::parse(&equip_item(Route { codec: Codec::Season2, delimiter: 536, agent: LOCAL_PLAYER }, 100_001, &item, &[], EQUIP_ITEM, &ids)).unwrap();
        assert_eq!(hex::encode(&equip.body), "0200a18d0602000207060000000001000100002200000002000000000200ff");
    }

    #[test]
    fn initial_weapon_selection_matches_both_native_codecs() {
        let mut ids = table();
        let item = Item::new(instance(2),
            Id::from_guid("6ACD23B05EDFC6A500033109DC46488C").unwrap(), PRIMARY_SLOT);
        ids.add(&[item.item_type, item.instance]);
        for (build, expected) in [
            (season2(), fixture!("season2-initial-weapon-equip-raw")),
            (season3(), fixture!("season3-initial-weapon-equip-raw")),
        ] {
            let route = Route { codec: build.codec, delimiter: build.events.inventory_equip, agent: LOCAL_PLAYER };
            let message = Message::parse(&equip_item(route, 100_000, &item, &[], EQUIP_WEAPON, &ids)).unwrap();
            assert_eq!(message.body, expected);
        }
    }

    #[test]
    fn gadget_registration_matches_both_native_codecs_without_drawing_it() {
        let mut ids = table();
        let item = Item::new(instance(2), preset(ASSAULT).gadget.unwrap(), GADGET_SLOT);
        ids.add(&[item.item_type, item.instance]);
        for (build, expected) in [
            (season2(), fixture!("season2-gadget-equip-raw")),
            (season3(), fixture!("season3-gadget-equip-raw")),
        ] {
            let route = Route { codec: build.codec, delimiter: build.events.inventory_equip, agent: LOCAL_PLAYER };
            let message = Message::parse(&equip_item(route, 100_000, &item, &[], EQUIP_STOWED, &ids)).unwrap();
            assert_eq!(message.body, expected);
        }
    }

    #[test]
    fn initial_and_rebound_weapons_select_directly_and_preserve_the_current_loadout() {
        use crate::wire::{FrameReader, Reader};
        for build in [season2(), season3()] {
            for agent in [LOCAL_PLAYER, instance(0x30000)] {
                let selections = |frames: &[u8]| {
                    let mut reader = FrameReader::default();
                    reader.push(frames);
                    let mut selected = Vec::new();
                    while let Some(frame) = reader.next_frame().unwrap() {
                        let message = Message::parse(&frame).unwrap();
                        if message.opcode != build.events.inventory_equip { continue; }
                        let mut body = Reader::new(&message.body);
                        body.uint().unwrap(); // actor
                        if build.codec == Codec::Season2 { body.i64().unwrap(); }
                        body.uint().unwrap(); // sequence
                        assert_eq!(body.int().unwrap(), 1);
                        let action = body.int().unwrap();
                        body.uint().unwrap(); // recipient
                        selected.push((action, body.uint().unwrap()));
                    }
                    selected
                };
                let mut ids = table();
                let mut inventory = Inventory::for_agent(agent);
                let initial = inventory.grant(build, agent, preset(ASSAULT), &mut ids).unwrap();
                let primary = inventory.weapons[0].as_ref().unwrap().item.instance;
                let secondary = inventory.weapons[1].as_ref().unwrap().item.instance;
                let gadget = inventory.gadget.unwrap().instance;
                assert_eq!(selections(&initial), [(8, ids.index(gadget).unwrap()),
                    (1, ids.index(secondary).unwrap()), (1, ids.index(primary).unwrap())]);
                inventory.selected_weapon = 1;
                inventory.weapons[1].as_mut().unwrap().ammo.clip -= 3;
                let before = inventory.clone();
                let rebound = inventory.draw_weapons(build, agent, &ids);
                assert_eq!(selections(&rebound), [(1, ids.index(primary).unwrap()), (1, ids.index(secondary).unwrap())]);
                assert_eq!(inventory.weapons, before.weapons);
                assert_eq!(inventory.next_instance, before.next_instance);
                assert_eq!(inventory.selected_weapon, 1);
                assert_eq!(inventory.next_sequence, before.next_sequence + 2);
            }
        }
    }

    #[test]
    fn outfit_grant_matches_both_original_codecs() {
        let outfit = Id::from_guid("75CD3A246164C60A0002FE07D651E680").unwrap();
        for (build, expected) in [
            (season2(), fixture!("season2-outfit-inventory")),
            (season3(), fixture!("season3-outfit-inventory")),
        ] {
            let mut ids = table();
            ids.add(&[outfit, instance(0x100)]);
            let frames = Inventory::default().grant_outfit(build, LOCAL_PLAYER, outfit, &mut ids);
            assert_eq!(frames, expected);
        }
    }

    #[test]
    fn counterparts_pair_items_by_type_and_place() {
        let mut ids = table();
        let (mut own, mut soldier) = (Inventory::default(), Inventory::starting_at(0x5_0000));
        for inventory in [&mut own, &mut soldier] {
            inventory.grant(season3(), LOCAL_PLAYER, preset(ASSAULT), &mut ids).unwrap();
        }
        let pairs: Vec<_> = own.items().into_iter().zip(soldier.items()).collect();
        assert!(pairs.len() > 2, "weapons with attachments");
        for ((item, item_type), (counterpart, counterpart_type)) in pairs {
            assert_eq!(item_type, counterpart_type);
            assert_eq!(own.counterpart(&soldier, item), Some(counterpart));
        }
        assert_eq!(own.counterpart(&soldier, Id { low: 0x1_0000, ..LOCAL_PLAYER }), None);
    }

    #[test]
    fn outfit_replacement_preserves_weapons_skills_and_ammunition() {
        for build in [season2(), season3()] {
            let mut inventory = Inventory::default();
            let mut ids = table();
            inventory.grant(build, LOCAL_PLAYER, preset(ASSAULT), &mut ids).unwrap();
            let drone = Id::from_guid("2736EF8C5DA75D6200032CAD1A5EE460").unwrap();
            let ultimate = Id::from_guid("EBE060C25ED6282300033CB8C360A908").unwrap();
            inventory.grant_skills(build, LOCAL_PLAYER, drone, ultimate, &mut ids);
            let original = inventory.clone();
            let first = Id::from_guid("75CD3A246164C60A0002FE07D651E680").unwrap();
            let second = Id::from_guid("C520FEC0621CE69D000351367CDF8F8D").unwrap();
            inventory.grant_outfit(build, LOCAL_PLAYER, first, &mut ids);
            let old = inventory.outfit.unwrap();
            let before = inventory.clone();
            let before_ids = ids.next_index();
            assert!(inventory.grant_outfit(build, LOCAL_PLAYER, first, &mut ids).is_empty());
            assert_eq!(inventory, before, "repeated confirmation must not allocate another item");
            assert_eq!(ids.next_index(), before_ids);
            let frames = inventory.grant_outfit(build, LOCAL_PLAYER, second, &mut ids);
            let mut reader = crate::wire::FrameReader::default();
            reader.push(&frames);
            let mut messages = Vec::new();
            while let Some(frame) = reader.next_frame().unwrap() {
                messages.push(Message::parse(&frame).unwrap());
            }
            assert_eq!(messages.iter().map(|message| message.opcode).collect::<Vec<_>>(), [build.events.id_table, build.events.inventory_add, build.events.inventory_equip, build.events.inventory_destroy]);
            let mut destroyed = crate::wire::Reader::new(&messages[3].body);
            for _ in 0..4 + usize::from(build.codec == Codec::Season2) { destroyed.varint().unwrap(); } // header and owner
            assert_eq!(destroyed.varint().unwrap(), u64::from(ids.index(old.instance).unwrap()));
            assert_eq!(inventory.outfit.unwrap().item_type, second);
            assert_ne!(inventory.outfit.unwrap().instance, old.instance);
            assert_eq!((inventory.weapons, inventory.gadget, inventory.skills),
                       (original.weapons, original.gadget, original.skills));
        }
    }

    #[test]
    fn attachments_match_the_live_applied_equip() {
        // The diagnostic equip whose five attachments the client showed: agent index 2, M4A1
        // type index 6, instance 10, attachment types 11..15 with instances 16..20 in sockets
        // 0..4. Their bools share the item's bool byte.
        let mut ids = table();
        ids.add(&(6..21).map(|low| Id { low, high: 0x77 }).collect::<Vec<_>>());
        let at = |index: u64| Id { low: index, high: 0x77 };
        let item = Item::new(at(10), at(6), 2);
        let modifiers: Vec<_> = (0..5).map(|socket| Modifier {
            instance: at(16 + socket as u64), item_type: at(11 + socket as u64), socket, pouch: 0, flags: ItemFlags::default() }).collect();
        let equip = Message::parse(&equip_item(Route { codec: Codec::Season2, delimiter: 536, agent: LOCAL_PLAYER }, 100_014, &item, &modifiers, EQUIP_ITEM, &ids)).unwrap();
        assert_eq!(hex::encode(&equip.body), concat!("0200ae8d060200020a06000000000100010000220000000405100b0000",
            "0000010001000022000000110c00000000010001000022000200120d00000000010001000022000400130e000000000100",
            "0100002200000600140f000000000100010000220008000000000200ff"));
    }

    #[test]
    fn skill_grants_use_the_native_skill_pouch() {
        let mut ids = table();
        ids.add(&(6..26).map(|low| Id { low, high: 0x77 }).collect::<Vec<_>>());
        let [ability, ultimate] = ["2736EF8C5DA75D6200032CAD1A5EE460", "EBE060C25ED6282300033CB8C360A908"]
            .map(|guid| Id::from_guid(guid).unwrap());
        ids.add(&[ability, ultimate, instance(0xA100), instance(0xA101)]);
        let skills = [Item::new(instance(0xA100), ability, ABILITY_SLOT),
                      Item::new(instance(0xA101), ultimate, ULTIMATE_SLOT)];
        // Independently encoded and decoded by both original clients: pouch 5 is ZigZag 0x0a.
        for (build, expected) in [(season2(), fixture!("season2-skill-inventory")),
                                  (season3(), fixture!("season3-skill-inventory"))] {
            let add = Route { codec: build.codec, delimiter: build.events.inventory_add, agent: LOCAL_PLAYER };
            let equip = Route { codec: build.codec, delimiter: build.events.inventory_equip, agent: LOCAL_PLAYER };
            let mut frames = add_item(add, 400_300, &skills[0], &[], 3, &ids);
            frames.extend(add_item(add, 400_301, &skills[1], &[], 4, &ids));
            frames.extend(equip_item(equip, 400_302, &skills[0], &[], EQUIP_STOWED, &ids));
            frames.extend(equip_item(equip, 400_303, &skills[1], &[], EQUIP_STOWED, &ids));
            assert_eq!(frames, expected, "{}", build.name);
        }
    }

    #[test]
    fn skill_modules_match_both_native_codecs_and_selection() {
        let ability = Id::from_guid("2736EF8C5E72F0C50003224BF99271FD").unwrap();
        let module_type = Id::from_guid("2736EF8C5E72F0EF00032251AC422885").unwrap();
        let mut ids = table();
        ids.add(&[ability, instance(0x10e), module_type, instance(0x10f)]);
        let item = Item::new(instance(0x10e), ability, ABILITY_SLOT);
        let module = Modifier { instance: instance(0x10f), item_type: module_type, socket: 0, pouch: 4, flags: ItemFlags::default() };
        for (build, inventory, selection) in [
            (season2(), fixture!("season2-skill-module-inventory"), fixture!("season2-skill-module-selection")),
            (season3(), fixture!("season3-skill-module-inventory"), fixture!("season3-skill-module-selection")),
        ] {
            let add = Route { codec: build.codec, delimiter: build.events.inventory_add, agent: LOCAL_PLAYER };
            let equip = Route { codec: build.codec, delimiter: build.events.inventory_equip, agent: LOCAL_PLAYER };
            let mut frames = add_item(add, 100_018, &item, &[module], 3, &ids);
            frames.extend(equip_item(equip, 100_019, &item, &[module], EQUIP_STOWED, &ids));
            assert_eq!(frames, inventory, "{} inventory", build.name);
            let mut writer = Writer::with_ids(&ids);
            write_skill_selection(&mut writer, item.instance, ability, Some(module), build.codec);
            assert_eq!(writer.into_bytes(), selection, "{} selection", build.name);
        }
    }

    #[test]
    fn changed_skills_replace_the_granted_ones() {
        let mut ids = table();
        let mut inventory = Inventory::default();
        let [drone, flamethrower, barrier, tankshield] = ["2736EF8C5DA75D6200032CAD1A5EE460",
            "EBE060C25ED6282300033CB8C360A908", "2736EF8C5E72F0C50003224BF99271FD", "D68B02A45F6B22DD0002F702AE7FDD86"]
            .map(|guid| Id::from_guid(guid).unwrap());
        let first = inventory.grant_skills(season2(), LOCAL_PLAYER, drone, flamethrower, &mut ids);
        let messages = |frames: &[u8]| {
            let mut reader = crate::wire::FrameReader::default();
            reader.push(frames);
            let mut result = Vec::new();
            while let Some(frame) = reader.next_frame().unwrap() {
                result.push(Message::parse(&frame).unwrap());
            }
            result
        };
        let opcodes = |frames: &[u8]| messages(frames).iter().map(|m| m.opcode).collect::<Vec<_>>();
        assert_eq!(opcodes(&first), [23, 533, 533, 536, 536]);
        let [(ultimate_item, ultimate_type), (ability_item, ability_type)] = inventory.skill_items().unwrap();
        assert_eq!((ultimate_type, ability_type), (flamethrower, drone));
        let second = inventory.grant_skills(season2(), LOCAL_PLAYER, barrier, tankshield, &mut ids);
        assert_eq!(opcodes(&second), [23, 533, 533, 536, 536, 534, 534]);
        let destroyed: Vec<u64> = messages(&second).iter().filter(|m| m.opcode == 534).map(|m| {
            let mut r = crate::wire::Reader::new(&m.body);
            for _ in 0..4 { r.varint().unwrap(); } // agent, clock, sequence, kind
            r.varint().unwrap(); // owner
            r.varint().unwrap()
        }).collect();
        assert_eq!(destroyed, [ability_item, ultimate_item].map(|item| u64::from(ids.index(item).unwrap())));
        assert!(!inventory.grant_skills(season3(), LOCAL_PLAYER, drone, flamethrower, &mut ids).is_empty());

        // A weapon the player holds meanwhile may be the replaced skill (M79), so the selected weapon is drawn before
        // the old skills go.
        inventory.grant(season3(), LOCAL_PLAYER, &preset(ASSAULT), &mut ids).unwrap();
        let events = &season3().events;
        let changed = opcodes(&inventory.grant_skills(season3(), LOCAL_PLAYER, barrier, tankshield, &mut ids));
        let first_removal = changed.iter().position(|&opcode| opcode == events.inventory_destroy).unwrap();
        assert_eq!(changed[..first_removal].iter().filter(|&&opcode| opcode == events.inventory_equip).count(), 3);
    }

    #[test]
    fn ammo_snapshot_matches_the_live_applied_reserve() {
        // Applied live: M4A1 instance (index 7) clip 30 / reserve 120, M9 (index 9) 15 / 60.
        let mut ids = table();
        let ammo = [(instance(0x10), Ammo { clip: 30, reserve: 120 }), (instance(0x11), Ammo { clip: 15, reserve: 60 })];
        ids.add(&[Id::from_guid("6ACD23B05EDFC6A500033109DC46488C").unwrap(), ammo[0].0,
                  Id::from_guid("694566366196C7620002DF68CCF14EE3").unwrap(), ammo[1].0]);
        let event = Message::parse(&ammo_snapshot(season2(), LOCAL_PLAYER, &ammo, &ids)).unwrap();
        assert_eq!(event.opcode, 14);
        assert_eq!(hex::encode(&event.body), "02028080800202073c091e0207f001097800");
    }

    #[test]
    fn presets_resolve_their_weapons() {
        let loadout = preset(ASSAULT);
        assert_eq!(loadout.primary.item_type, Id::from_guid("6ACD23B05EDFC6A500033109DC46488C").unwrap());
        assert_eq!(loadout.secondary.item_type, Id::from_guid("694566366196C7620002DF68CCF14EE3").unwrap());
        assert_eq!((loadout.primary.modifiers.len(), loadout.secondary.modifiers.len()), (5, 3));
        assert_eq!(content::get().loadouts.len(), 6);
        assert_eq!(content::get().ammo(loadout.primary.item_type), Some(Ammo { clip: 30, reserve: 120 }));
        assert_eq!(content::get().ammo(loadout.secondary.item_type), Some(Ammo { clip: 15, reserve: 60 }));
        assert!(content::get().loadout(Id::NULL).is_none());
    }

    #[test]
    fn every_preset_fits_its_attachments_into_the_live_sockets() {
        for loadout in &content::get().loadouts {
            for weapon in [&loadout.primary, &loadout.secondary] {
                let fitted = Fitted::new(weapon, PRIMARY_SLOT).unwrap_or_else(|error| panic!("{error:#}"));
                assert_eq!(fitted.modifiers.len(), weapon.modifiers.len());
            }
        }
        // Live: reflex, Quick Mag, barrel, forward rail and stock in M4A1 sockets 0, 1, 4, 2, 5;
        // the client dropped the last three when they were sent for sockets 2, 3, 4.
        let assault = preset(ASSAULT);
        let sockets = |weapon| -> Vec<i32> {
            Fitted::new(weapon, PRIMARY_SLOT).unwrap().modifiers.iter().map(|(_, socket)| *socket).collect()
        };
        assert_eq!(sockets(&assault.primary), [0, 1, 4, 2, 5]);
        assert_eq!(sockets(&assault.secondary), [6, 3, 1]);
    }

    #[test]
    fn magazine_attachments_change_clip_and_reserve() {
        let assault = preset(ASSAULT);
        // Quick Mag: +5 rounds, as the client reloads; the reserve keeps four clips.
        assert_eq!(Fitted::new(&assault.primary, PRIMARY_SLOT).unwrap().ammo, Ammo { clip: 35, reserve: 140 });
        assert_eq!(Fitted::new(&assault.secondary, SECONDARY_SLOT).unwrap().ammo, Ammo { clip: 15, reserve: 60 });
        // M249 Quick Mag (-40) and the M9 Extended Mag (+15).
        let lmg = preset("EC556D615F737E3C00030057331C07C1");
        assert_eq!(Fitted::new(&lmg.primary, PRIMARY_SLOT).unwrap().ammo, Ammo { clip: 60, reserve: 120 });
        assert_eq!(Fitted::new(&lmg.secondary, SECONDARY_SLOT).unwrap().ammo, Ammo { clip: 30, reserve: 120 });
        assert_eq!(Ammo { clip: 30, reserve: 120 }.with_magazine(-30), None);
        assert_eq!(Ammo { clip: 30, reserve: 100 }.with_magazine(5), None, "no whole number of reserve clips");
    }

    #[test]
    fn the_season3_diceros_revolver_is_measured() {
        // player_weapon_bc_pistol_05_item: offered by the S3 loadout menu without a store item.
        let diceros = Id::from_guid("F0F399BA62BCA1B20002BD8E3AFC5D1C").unwrap();
        let weapon = LoadoutWeapon { item_type: diceros, modifiers: Vec::new() };
        assert_eq!(Fitted::new(&weapon, SECONDARY_SLOT).unwrap().ammo, Ammo { clip: 6, reserve: 24 });
        assert_eq!(crate::build::season3().combat.weapons[&diceros].damage, [40., 35., 30.]);
        // Pistol optic, pistol muzzle and a skin each fit exactly one of its live S3 sockets.
        let modifiers = ["6ACD23B05ED6C69A0005AB816708A5BF", "6945663664B021970006601FCDC3C9C8", "F0F399BA62EACCA40002BDA22BD5DD77"]
            .map(|guid| Id::from_guid(guid).unwrap()).to_vec();
        let fitted = Fitted::new(&LoadoutWeapon { item_type: diceros, modifiers }, SECONDARY_SLOT).unwrap();
        assert_eq!(fitted.modifiers.iter().map(|(_, socket)| *socket).collect::<Vec<_>>(), [1, 3, 4]);
    }

    #[test]
    fn the_season3_srs_and_m1a_take_their_live_sockets() {
        // player_weapon_bc_sniper_004_item: offered without a store item, like the Diceros.
        let srs = Id::from_guid("694566366467DE6E0002BFA90B1954CB").unwrap();
        let weapon = LoadoutWeapon { item_type: srs, modifiers: Vec::new() };
        assert_eq!(Fitted::new(&weapon, PRIMARY_SLOT).unwrap().ammo, Ammo { clip: 5, reserve: 20 });
        assert_eq!(crate::build::season3().combat.weapons[&srs].damage, [80., 80., 80.]);
        // player_weapon_bc_mrk_003_item ("M1A") with fast magazine, suppressor, scope, heavy barrel and stock.
        let m1a = Id::from_guid("1D0A189864A6F5170008BFA9F472FFC8").unwrap();
        let modifiers = ["1D0A189864D3C9BB00049E2608F4E356", "69456636618EF45F00097986F120577B", "6ACD23B05FB8147800031EC5F857E9E3",
            "69456636615627830002CBA235232666", "1D0A189864D3A79800049DEAEC1FC560"].map(|guid| Id::from_guid(guid).unwrap()).to_vec();
        let fitted = Fitted::new(&LoadoutWeapon { item_type: m1a, modifiers }, PRIMARY_SLOT).unwrap();
        assert_eq!(fitted.modifiers.len(), 5);
    }

    #[test]
    fn stock_snipers_receive_their_native_preattached_scope_and_explicit_optics_replace_it() {
        let alternative = Id::from_guid("6ACD23B05FCE7E600003214CE43473BA").unwrap();
        for (weapon, scope) in [
            ("6ACD23B05EDFFC8A000331EA89FF2EC6", "694566366154EFB200070C46D9EE394A"),
            ("694566366467DE6E0002BFA90B1954CB", "6945663665C14A3D000307C40E386059"),
        ] {
            let item_type = Id::from_guid(weapon).unwrap();
            let scope = Id::from_guid(scope).unwrap();
            let stock = Fitted::new(&LoadoutWeapon { item_type, modifiers: Vec::new() }, PRIMARY_SLOT).unwrap();
            assert_eq!(stock.modifiers, [(scope, 0)]);
            let fitted = Fitted::new(&LoadoutWeapon { item_type, modifiers: vec![alternative] }, PRIMARY_SLOT).unwrap();
            assert_eq!(fitted.modifiers, [(alternative, 0)]);
            let fitted = Fitted::new(&LoadoutWeapon { item_type, modifiers: vec![scope] }, PRIMARY_SLOT).unwrap();
            assert_eq!(fitted.modifiers, [(scope, 0)], "an explicit standard scope must not be duplicated");
            assert_eq!(stock.ammo, fitted.ammo);
        }
    }

    #[test]
    fn season3_g36k_grips_fit_its_grip_socket() {
        let g36k = Id::from_guid("6945663662559D1C0002BC94AE29C372").unwrap();
        let grip = Id::from_guid("1D0A189865A008B70004A17174E04DD5").unwrap();
        let fitted = Fitted::new(&LoadoutWeapon { item_type: g36k, modifiers: vec![grip] }, PRIMARY_SLOT).unwrap();
        assert_eq!(fitted.modifiers, [(grip, 6)]);
    }

    #[test]
    fn attachments_need_one_free_fitting_socket() {
        let assault = preset(ASSAULT);
        let reflex = assault.primary.modifiers[0];
        let pistol_optic = Id::from_guid("6ACD23B05ED6C69A0005AB816708A5BF").unwrap();
        for modifiers in [vec![Id::NULL], vec![pistol_optic], vec![reflex, reflex]] {
            let weapon = LoadoutWeapon { modifiers, ..assault.primary.clone() };
            assert!(Fitted::new(&weapon, PRIMARY_SLOT).is_err());
        }
    }

    #[test]
    fn unresolved_weapons_cannot_partially_grant_a_loadout() {
        let assault = preset(ASSAULT);
        let pistol_optic = Id::from_guid("6ACD23B05ED6C69A0005AB816708A5BF").unwrap();
        let unmapped = Loadout { primary: LoadoutWeapon { item_type: Id::NULL, modifiers: Vec::new() }, ..assault.clone() };
        let mut misfit = assault.clone();
        misfit.secondary.modifiers.push(pistol_optic);
        misfit.secondary.modifiers.push(pistol_optic);
        for loadout in [unmapped, misfit] {
            let mut inventory = Inventory::default();
            let before = inventory.clone();
            let mut ids = table();
            let previous = ids.clone();
            assert!(inventory.grant(season2(), LOCAL_PLAYER, &loadout, &mut ids).is_err());
            assert_eq!(inventory, before);
            assert_eq!(ids.next_index(), previous.next_index());
        }
    }

    #[test]
    fn equip_confirmations_are_bound_to_granted_weapons_and_slots() {
        use crate::game::input;
        let assault = preset(ASSAULT);
        let mut inventory = Inventory::default();
        inventory.grant(season2(), LOCAL_PLAYER, assault, &mut table()).unwrap();
        let frame = Message::parse(&fixture!("season2-equip-input-m9")).unwrap();
        let mut request = input::decode(season2(), &frame.body, LOCAL_PLAYER, None).unwrap().equip_requests.remove(0);
        // Captured from an older server's session, whose M9 request names slot 0.
        assert_eq!((request.item, request.item_type, request.slot), (instance(0x101), assault.secondary.item_type, 0));
        assert!(!inventory.accepts(&request));
        request.slot = SECONDARY_SLOT;
        assert!(inventory.accepts(&request));
        request.item_type = assault.primary.item_type;
        assert!(!inventory.accepts(&request));
        request.item_type = assault.secondary.item_type;
        request.item = Id::NULL;
        assert!(!inventory.accepts(&request));
    }

    fn armed() -> Inventory {
        let mut inventory = Inventory::default();
        inventory.grant(season2(), LOCAL_PLAYER, preset(ASSAULT), &mut table()).unwrap();
        inventory
    }

    fn shot() -> WeaponAction {
        let frame = Message::parse(&fixture!("season2-m4a1-shot-input")).unwrap();
        crate::game::input::decode(season2(), &frame.body, LOCAL_PLAYER, None).unwrap().weapon_actions.remove(0)
    }

    #[test]
    fn practice_resupply_keeps_reload_and_magazine_state_for_both_seasons() {
        for build in [season2(), season3()] {
            let mut inventory = Inventory::default();
            inventory.grant(build, LOCAL_PLAYER, preset(ASSAULT), &mut table()).unwrap();
            let mut action = shot();
            for step in 0..12 {
                let counter = 254u8.wrapping_add(step * 2);
                action.reload_state = 0;
                action.clip_ammo = 7;
                action.ammo_operations = (build.codec == Codec::Season3).then(|| vec![
                    super::super::actions::AmmoOperation { kind: 5, counter, clip: Some(7), reserve: None },
                ]);
                assert_eq!(inventory.on_weapon(&action), Some(build.codec == Codec::Season2));
                action.reload_state = 1;
                action.ammo_operations = (build.codec == Codec::Season3).then(Vec::new);
                assert_eq!(inventory.on_weapon(&action), Some(false));
                let before = inventory.weapons[0].clone().unwrap();
                inventory.replenish_reserves();
                let after = inventory.weapons[0].clone().unwrap();
                assert_eq!((after.ammo.clip, after.reloading), (7, before.reloading));
                action.reload_state = 4;
                action.clip_ammo = 35;
                action.ammo_operations = (build.codec == Codec::Season3).then(|| vec![
                    super::super::actions::AmmoOperation { kind: 7, counter: counter.wrapping_add(1), clip: Some(35), reserve: Some(112) },
                ]);
                assert_eq!(inventory.on_weapon(&action), Some(true));
                inventory.replenish_reserves();
                assert_eq!(inventory.weapons[0].clone().unwrap().ammo, Ammo { clip: 35, reserve: 140 });
                assert_eq!(inventory.weapons[1].clone().unwrap().ammo, Ammo { clip: 15, reserve: 60 });
            }
        }
    }

    #[test]
    fn thrown_items_need_owned_supported_gadgets_and_remaining_uses() {
        let frame = Message::parse(&fixture!("season3-frag-throw-input")).unwrap();
        let mut request = crate::game::input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let mut inventory = armed();
        request.item = inventory.gadget.unwrap().instance;
        let original = request.clone();
        for changed in [0, 1] {
            request = original.clone();
            match changed {
                0 => request.item = Id::NULL,
                1 => request.variant = 1,
                _ => unreachable!(),
            }
            let before = inventory.clone();
            assert!(inventory.consume_throw(&request).is_none());
            assert_eq!(inventory, before);
        }
        assert!(inventory.consume_throw(&original).is_some());
        assert!(inventory.consume_throw(&original).is_none(), "one Frag per life");
        let mut ids = table();
        ids.add(&[original.item]);
        inventory.replenish_gadget(season3(), LOCAL_PLAYER, &ids);
        assert!(inventory.consume_throw(&original).is_some());
        assert!(inventory.consume_throw(&original).is_none(), "refill restores exactly one Frag");
    }

    #[test]
    fn recorded_s2_target_shots_consume_ammunition_and_damage_targets() {
        use super::super::{input, practice_targets::Targets};
        let build = season2();
        let saved: super::super::loadout::CustomLoadout = serde_json::from_str(include_str!("../../test/fixtures/season2-loadout-acr.json")).unwrap();
        let mut inventory = Inventory { next_instance: 0x111, ..Inventory::default() };
        let mut ids = table();
        ids.add(&content::get().practice_zone.stations.iter().map(|station| station.owner).collect::<Vec<_>>());
        inventory.grant(build, LOCAL_PLAYER, &saved.inventory().unwrap(), &mut ids).unwrap();
        let mut targets = Targets::default();
        targets.initialize(build, &mut ids);
        let mut latest = None;
        let mut sequence = None;
        let mut rounds = 0;
        let mut hits = 0;
        for hex in include_str!("../../test/fixtures/season2-practice-magazine-input.hex").lines() {
            let frame = Message::parse(&crate::wire::hex::decode(hex).unwrap()).unwrap();
            let batch = input::decode(build, &frame.body, LOCAL_PLAYER, latest).unwrap();
            latest = batch.newest(latest).or(latest);
            let now = latest.unwrap().clock as u64;
            targets.tick(build, &ids, now, now as i64);
            for action in batch.weapon_actions {
                if sequence.is_some_and(|seen| action.echo.sequence <= seen) { continue; }
                let (before, bonus) = inventory.weapon(action.item).unwrap();
                assert!(inventory.on_weapon(&action).is_some(), "{action:?}");
                let consumed = before.clip - inventory.weapon(action.item).unwrap().0.clip;
                if consumed > 0 && action.reload_state == 0 {
                    rounds += consumed;
                    let frames = targets.on_shot(build, &action, consumed, bonus, true, &mut super::super::score_feedback::Popup::default(), &mut ids, now, now as i64);
                    let mut stream = crate::wire::FrameReader::default();
                    stream.push(&frames);
                    while let Some(frame) = stream.next_frame().unwrap() {
                        if Message::parse(&frame).unwrap().opcode == build.events.damage_feedback { hits += 1; }
                    }
                }
                inventory.replenish_reserves();
                sequence = Some(action.echo.sequence);
            }
        }
        assert_eq!(rounds, 30);
        assert_eq!(hits, 9);
    }

    #[test]
    fn recorded_s3_firing_and_reloads_accept_increasing_transaction_counters() {
        use super::super::{input, practice_targets::Targets};
        let build = season3();
        let saved: super::super::loadout::CustomLoadout = serde_json::from_str(include_str!("../../test/fixtures/season3-loadout-acr.json")).unwrap();
        let mut inventory = Inventory { next_instance: 0x111, ..Inventory::default() };
        let mut ids = table();
        ids.add(&content::get().practice_zone.stations.iter().map(|station| station.owner).collect::<Vec<_>>());
        inventory.grant(build, LOCAL_PLAYER, &saved.inventory().unwrap(), &mut ids).unwrap();
        let mut targets = Targets::default();
        targets.initialize(build, &mut ids);
        let mut latest = None;
        let mut sequence = None;
        let mut accepted = 0;
        let mut total_rounds = 0;
        let mut total_hits = 0;
        for hex in include_str!("../../test/fixtures/season3-practice-five-targets-shot-input.hex").lines() {
            let frame = Message::parse(&crate::wire::hex::decode(hex).unwrap()).unwrap();
            let batch = input::decode(build, &frame.body, LOCAL_PLAYER, latest).unwrap();
            latest = batch.newest(latest).or(latest);
            let now = latest.unwrap().clock as u64;
            targets.tick(build, &ids, now, now as i64);
            for action in batch.weapon_actions {
                if sequence.is_some_and(|seen| action.echo.sequence <= seen) { continue; }
                let (before, bonus) = inventory.weapon(action.item).unwrap();
                assert!(inventory.on_weapon(&action).is_some(), "sequence {} {:?}", action.echo.sequence, action.ammo_operations);
                let after = inventory.weapon(action.item).unwrap().0;
                let rounds = before.clip - after.clip;
                if rounds > 0 {
                    total_rounds += rounds;
                    let frames = targets.on_shot(build, &action, rounds, bonus, true, &mut super::super::score_feedback::Popup::default(), &mut ids, now, now as i64);
                    let mut stream = crate::wire::FrameReader::default();
                    stream.push(&frames);
                    while let Some(frame) = stream.next_frame().unwrap() {
                        if Message::parse(&frame).unwrap().opcode == build.events.damage_feedback { total_hits += 1; }
                    }
                }
                inventory.replenish_reserves();
                sequence = Some(action.echo.sequence);
                accepted += 1;
            }
        }
        assert_eq!(accepted, 115);
        let state = targets.state();
        assert_eq!(total_rounds, 107);
        assert_eq!(total_hits, 38);
        assert_eq!(state["bulletsToKill"], 4);
        assert!(state["targets"].as_array().unwrap().iter().all(|target| target["health"].as_f64() == target["maxHealth"].as_f64()));
    }

    #[test]
    fn s3_transaction_counters_do_not_authorize_foreign_weapons_or_created_ammunition() {
        use super::super::actions::AmmoOperation;
        let mut inventory = armed();
        let mut action = shot();
        for (item, item_type, clip, reserve) in [
            (Id::NULL, action.item_type, 34, 140),
            (action.item, Id::NULL, 34, 140),
            (action.item, action.item_type, -1, 140),
            (action.item, action.item_type, 36, 139),
            (action.item, action.item_type, 34, -1),
        ] {
            let invalid = WeaponAction { item, item_type,
                ammo_operations: Some(vec![AmmoOperation { kind: 7, counter: 255, clip: Some(clip), reserve: Some(reserve) }]),
                ..action.clone() };
            let before = inventory.clone();
            assert_eq!(inventory.on_weapon(&invalid), None);
            assert_eq!(inventory, before);
        }
        // A reload that claims more rounds than exist ends with the server's.
        let before = inventory.clone();
        action.ammo_operations = Some(vec![AmmoOperation { kind: 7, counter: 254, clip: Some(35), reserve: Some(141) }]);
        assert_eq!(inventory.on_weapon(&action), Some(true));
        assert_eq!(inventory, before);
        action.ammo_operations = Some(vec![AmmoOperation { kind: 5, counter: 255, clip: Some(34), reserve: None }]);
        assert_eq!(inventory.on_weapon(&action), Some(false));
        action.ammo_operations = Some(vec![AmmoOperation { kind: 5, counter: 0, clip: Some(33), reserve: None }]);
        assert_eq!(inventory.on_weapon(&action), Some(false));
    }

    #[test]
    fn a_fired_round_counts_when_a_late_snapshot_refilled_the_clients_clip() {
        use super::super::actions::AmmoOperation;
        let mut inventory = armed();
        let mut action = shot();
        let start = inventory.weapon(action.item).unwrap().0;
        // The clips an M4A1 reported at 160 ms.
        let reported = [33, 32, 33, 32, 31, 31, 30, 30, 30, 29, 28, 29];
        for (counter, clip) in reported.into_iter().enumerate() {
            let before = inventory.weapon(action.item).unwrap().0;
            action.ammo_operations = Some(vec![AmmoOperation { kind: 5, counter: counter as u8, clip: Some(clip), reserve: None }]);
            assert_eq!(inventory.on_weapon(&action), Some(false), "no snapshot while firing");
            let after = inventory.weapon(action.item).unwrap().0;
            assert_eq!(before.spent(after), if counter == 0 { start.clip - 33 } else { 1 }, "round {counter}");
        }
        assert_eq!(inventory.weapon(action.item).unwrap().0, Ammo { clip: 22, ..start });
        // The client counts 29 + 140; its reload still ends, with the rounds that are really left.
        action.ammo_operations = Some(vec![AmmoOperation { kind: 4, counter: 12, clip: Some(35), reserve: Some(134) }]);
        assert_eq!(inventory.on_weapon(&action), Some(true));
        assert_eq!(inventory.weapon(action.item).unwrap().0, Ammo { clip: 35, reserve: 22 + 140 - 35 });
        // Rounds never outlast the ammunition.
        action.ammo_operations = Some(vec![AmmoOperation { kind: 5, counter: 13, clip: Some(34), reserve: None }]);
        let fired = std::iter::from_fn(|| inventory.on_weapon(&action)).take(1000).count();
        assert_eq!(fired, 22 + 140);
        assert_eq!(inventory.weapon(action.item).unwrap().0, Ammo { clip: 0, reserve: 0 });
    }

    #[test]
    fn firing_then_reload_transfers_only_the_missing_rounds() {
        let mut inventory = armed();
        let mut action = shot();
        action.clip_ammo = 15;
        assert_eq!(inventory.on_weapon(&action), Some(true));
        let primary = inventory.weapons[0].clone().unwrap();
        assert_eq!(primary.ammo, Ammo { clip: 15, reserve: 140 });
        action.reload_state = 1;
        assert_eq!(inventory.on_weapon(&action), Some(false));
        // Native 32a22d0: state 3 interrupts, state 4 completes a reload. Both end the reload
        // and need the authoritative ammunition, even when nothing changed.
        action.reload_state = 3;
        assert_eq!(inventory.on_weapon(&action), Some(true));
        assert_eq!(inventory.weapons[0].clone().unwrap().ammo, primary.ammo);
        // A cancelled start cannot authorize a later completion.
        action.reload_state = 4;
        action.clip_ammo = 35;
        let cancelled = inventory.clone();
        assert_eq!(inventory.on_weapon(&action), None);
        assert_eq!(inventory, cancelled);
        action.reload_state = 1;
        action.clip_ammo = 15;
        inventory.on_weapon(&action).unwrap();
        action.reload_state = 4;
        // The Quick Mag clip is 35: a completion at the bare M4A1's 30 is impossible.
        action.clip_ammo = 30;
        assert_eq!(inventory.on_weapon(&action), None);
        action.clip_ammo = 35;
        assert_eq!(inventory.on_weapon(&action), Some(true));
        assert_eq!(inventory.weapons[0].clone().unwrap().ammo, Ammo { clip: 35, reserve: 120 });
        // Completion cannot transfer reserve again without a new reload start.
        let before = inventory.clone();
        assert_eq!(inventory.on_weapon(&action), None);
        assert_eq!(inventory, before);
        assert_eq!(inventory.weapons[1].clone().unwrap().ammo, Ammo { clip: 15, reserve: 60 });
    }

    #[test]
    fn reload_is_limited_by_reserve_and_depletion_cannot_create_rounds() {
        let mut inventory = armed();
        let weapon = inventory.weapons[0].as_mut().unwrap();
        weapon.ammo = Ammo { clip: 3, reserve: 5 };
        let mut action = shot();
        action.reload_state = 1;
        action.clip_ammo = 3;
        inventory.on_weapon(&action).unwrap();
        action.reload_state = 4;
        action.clip_ammo = 8;
        assert_eq!(inventory.on_weapon(&action), Some(true));
        assert_eq!(inventory.weapons[0].clone().unwrap().ammo, Ammo { clip: 8, reserve: 0 });
        action.reload_state = 1;
        assert_eq!(inventory.on_weapon(&action), Some(false));
        action.reload_state = 4;
        assert_eq!(inventory.on_weapon(&action), Some(true));
        assert_eq!(inventory.weapons[0].clone().unwrap().ammo, Ammo { clip: 8, reserve: 0 });
    }

    #[test]
    fn projectile_count_is_not_a_round_count() {
        let mut inventory = armed();
        let mut action = shot();
        action.clip_ammo = 10;
        action.projectiles = 2;
        inventory.on_weapon(&action).unwrap();
        assert_eq!(inventory.weapons[0].clone().unwrap().ammo, Ammo { clip: 10, reserve: 140 });
    }

    #[test]
    fn invalid_weapon_and_ammo_requests_do_not_change_inventory() {
        let mut inventory = armed();
        let original = shot();
        for (id, item_type, clip, state) in [
            (Id::NULL, original.item_type, 29, 0),
            (original.item, Id::NULL, 29, 0),
            (original.item, original.item_type, -1, 0),
            (original.item, original.item_type, 36, 0),
            (original.item, original.item_type, 35, 4),
            (original.item, original.item_type, 29, 255),
        ] {
            let action = WeaponAction { item: id, item_type, clip_ammo: clip, reload_state: state, ..original.clone() };
            let before = inventory.clone();
            assert_eq!(inventory.on_weapon(&action), None);
            assert_eq!(inventory, before);
        }
        let mut action = original;
        action.clip_ammo = 5;
        inventory.on_weapon(&action).unwrap();
        action.clip_ammo = 29;
        let before = inventory.clone();
        assert_eq!(inventory.on_weapon(&action), None);
        assert_eq!(inventory, before);
    }

    #[test]
    fn grants_add_both_armed_weapons_and_hold_the_primary() {
        let assault = preset(ASSAULT);
        let mut ids = table();
        let mut inventory = Inventory::default();
        let frames = inventory.grant(season2(), LOCAL_PLAYER, assault, &mut ids).unwrap();
        let mut reader = crate::wire::FrameReader::default();
        reader.push(&frames);
        let mut opcodes = Vec::new();
        while let Some(frame) = reader.next_frame().unwrap() {
            opcodes.push(Message::parse(&frame).unwrap().opcode);
        }
        assert_eq!(opcodes, [23, 533, 533, 533, 536, 536, 536, 14]);
        // Weapon instances first, then attachments and the stowed gadget; select the
        // sidearm before the primary, so the client draws the primary last.
        let primary = Item::new(instance(0x100), assault.primary.item_type, 0);
        let secondary = Item::new(instance(0x101), assault.secondary.item_type, 2);
        let attached = |weapon: &LoadoutWeapon, first: u64, sockets: &[i32]| -> Vec<Modifier> {
            weapon.modifiers.iter().zip(sockets).zip(first..)
                .map(|((&item_type, &socket), low)| Modifier { instance: instance(low), item_type, socket, pouch: 0, flags: ItemFlags::default() }).collect()
        };
        let primary_mods = attached(&assault.primary, 0x102, &[0, 1, 4, 2, 5]);
        let secondary_mods = attached(&assault.secondary, 0x107, &[6, 3, 1]);
        let gadget = Item::new(instance(0x10a), assault.gadget.unwrap(), GADGET_SLOT);
        let mut expected = add_item(Route { codec: Codec::Season2, delimiter: 533, agent: LOCAL_PLAYER }, 100_000, &primary, &primary_mods, 1, &ids);
        expected.extend(add_item(Route { codec: Codec::Season2, delimiter: 533, agent: LOCAL_PLAYER }, 100_001, &secondary, &secondary_mods, 2, &ids));
        expected.extend(add_item(Route { codec: Codec::Season2, delimiter: 533, agent: LOCAL_PLAYER }, 100_002, &gadget, &[], 5, &ids));
        expected.extend(equip_item(Route { codec: Codec::Season2, delimiter: 536, agent: LOCAL_PLAYER }, 100_003, &gadget, &[], EQUIP_STOWED, &ids));
        expected.extend(equip_item(Route { codec: Codec::Season2, delimiter: 536, agent: LOCAL_PLAYER }, 100_004, &secondary, &secondary_mods, EQUIP_WEAPON, &ids));
        expected.extend(equip_item(Route { codec: Codec::Season2, delimiter: 536, agent: LOCAL_PLAYER }, 100_005, &primary, &primary_mods, EQUIP_WEAPON, &ids));
        expected.extend(ammo_snapshot(season2(), LOCAL_PLAYER, &[(primary.instance, Ammo { clip: 35, reserve: 140 }),
            (secondary.instance, Ammo { clip: 15, reserve: 60 }), (gadget.instance, Ammo { clip: 1, reserve: 0 })], &ids));
        assert!(frames.ends_with(&expected));
        let before = ids.clone();
        inventory.grant(season2(), LOCAL_PLAYER, assault, &mut ids).unwrap();
        assert_ne!(format!("{before:?}"), format!("{ids:?}"));
        assert!(inventory.grant(season3(), LOCAL_PLAYER, assault, &mut ids).is_ok());
    }

    #[test]
    fn a_new_grant_destroys_the_replaced_weapons_and_their_attachments() {
        let mut ids = table();
        let mut inventory = Inventory::default();
        inventory.grant(season2(), LOCAL_PLAYER, preset(ASSAULT), &mut ids).unwrap();
        let smg = preset("EC556D615F737E320003002F9517F25E");
        let frames = inventory.grant(season2(), LOCAL_PLAYER, smg, &mut ids).unwrap();
        let mut reader = crate::wire::FrameReader::default();
        reader.push(&frames);
        let mut messages = Vec::new();
        while let Some(frame) = reader.next_frame().unwrap() {
            messages.push(Message::parse(&frame).unwrap());
        }
        let opcodes: Vec<u16> = messages.iter().map(|message| message.opcode).collect();
        assert_eq!(opcodes, [[23, 533, 533, 533, 536, 536, 536].as_slice(), &[534; 11], &[14]].concat());
        // The Assault weapons and their attachments, children first, then its gadget;
        // sequences continue after the new grant's six actions.
        let replaced = (0x102..=0x106).chain([0x100]).chain(0x107..=0x109).chain([0x101, 0x10a]);
        for ((message, low), sequence) in messages[7..18].iter().zip(replaced).zip(100_012..) {
            let expected = Message::parse(&destroy_item(Codec::Season2, 534, LOCAL_PLAYER, sequence, instance(low), &ids)).unwrap();
            assert_eq!(message.body, expected.body);
        }
        // Agent index 2, clock 0, sequence 100012, kind 3; owner, the reflex sight (index 9),
        // then the delete flag and a clear second flag in one bool byte (layout applied live).
        assert_eq!(hex::encode(&messages[7].body), "0200ac8d0606020901");
        assert!(inventory.weapons.iter().flatten().all(|weapon| weapon.item.instance.low >= 0x10a));
    }
    #[test]
    fn season3_inventory_matches_the_original_encoder_and_decoder() {
        // Original S3 2247210/22472d0, 2177510/1457a40, 1bf550 and 25c5e20:
        // implicit clock and no S2 customization; flags are a single byte.
        let mut ids = table();
        let m4a1 = Id::from_guid("6ACD23B05EDFC6A500033109DC46488C").unwrap();
        let instance = Id::from_guid("00000000000000020000000100000000").unwrap();
        ids.add(&[m4a1, instance]);
        let item = Item::new(instance, m4a1, 2);
        let add = Message::parse(&add_item(Route { codec: Codec::Season3, delimiter: 538, agent: LOCAL_PLAYER }, 100_001, &item, &[], 1, &ids)).unwrap();
        assert_eq!(hex::encode(&add.body), "02a18d060802000001070600000000010001000022000000040000");
        let equip = Message::parse(&equip_item(Route { codec: Codec::Season3, delimiter: 541, agent: LOCAL_PLAYER }, 100_001, &item, &[], EQUIP_ITEM, &ids)).unwrap();
        assert_eq!(hex::encode(&equip.body), "02a18d060200020706000000000100010000220000000400000200ff");
    }

    #[test]
    fn sidearm_enforces_zero_reserve_and_rejects_reloads() {
        let mut inventory = Inventory::default();
        let sidearm_type = Id::from_guid("5C421F5C6229DCDF0002D1944C456948").unwrap();
        let sidearm_id = Id { low: 0x9999, high: 1 };
        let build = season3();
        inventory.activate_sidearm(build, LOCAL_PLAYER, sidearm_type, Ammo { clip: 30, reserve: 0 }, &IdTable::default());
        assert!(inventory.has_sidearm());
        assert!(!inventory.is_sidearm(sidearm_id));

        assert!(inventory.bind_sidearm(sidearm_id, sidearm_type));
        assert!(inventory.is_sidearm(sidearm_id));
        assert!(inventory.is_skill_weapon(sidearm_id));
        assert_eq!(inventory.weapon(sidearm_id).unwrap().0, Ammo { clip: 30, reserve: 0 });

        let mut action = WeaponAction {
            item: sidearm_id,
            item_type: sidearm_type,
            reload_state: 0,
            clip_ammo: 29,
            ammo_operations: Some(vec![super::super::actions::AmmoOperation {
                kind: 0,
                counter: 1,
                clip: Some(29),
                reserve: Some(0),
            }]),
            ..shot()
        };
        assert_eq!(inventory.on_weapon(&action), Some(true));
        assert_eq!(inventory.weapon(sidearm_id).unwrap().0, Ammo { clip: 29, reserve: 0 });

        // Starting or completing a reload on the Flash Shield sidearm is rejected.
        action.reload_state = 1;
        assert_eq!(inventory.on_weapon(&action), None);
        action.reload_state = 4;
        action.ammo_operations = Some(vec![super::super::actions::AmmoOperation {
            kind: 7,
            counter: 2,
            clip: Some(30),
            reserve: Some(0),
        }]);
        assert_eq!(inventory.on_weapon(&action), None);

        // Even with reload_state == 0, non-zero reserve is rejected.
        action.reload_state = 0;
        action.ammo_operations = Some(vec![super::super::actions::AmmoOperation {
            kind: 7,
            counter: 3,
            clip: Some(29),
            reserve: Some(30),
        }]);
        assert_eq!(inventory.on_weapon(&action), None);

        assert_eq!(inventory.clear_sidearm(), Some(sidearm_id));
        assert!(!inventory.has_sidearm());
    }

    #[test]
    fn picked_up_rounds_fill_only_the_same_group_up_to_the_starting_reserve() {
        let mut inventory = Inventory::default();
        inventory.grant(season3(), LOCAL_PLAYER, &content::get().loadouts[0], &mut table()).unwrap();
        let primary = inventory.held_weapon().unwrap();
        let group = content::get().weapon_group(primary.item_type).unwrap();
        assert_eq!(inventory.loadout_weapon(primary.item).unwrap().0, group);
        let start = primary.ammo.reserve;
        assert!(inventory.reserve_room(group) == 0, "a full reserve has no room");
        for weapon in inventory.weapons.iter_mut().flatten() { weapon.ammo.reserve -= 1; }
        inventory.weapons[0].as_mut().unwrap().ammo.reserve = start - 60;
        let groups = [WeaponGroup::AssaultRifle, WeaponGroup::SubMachinegun, WeaponGroup::LightMachinegun, WeaponGroup::Rifle,
            WeaponGroup::SniperRifle, WeaponGroup::Shotgun, WeaponGroup::Pistol];
        let absent = groups.into_iter().find(|&other| inventory.reserve_room(other) == 0).unwrap();
        inventory.take_rounds(absent, 50);
        assert_eq!(inventory.held_weapon().unwrap().ammo.reserve, start - 60, "another group's rounds do not fit");
        inventory.take_rounds(group, 50);
        assert_eq!(inventory.held_weapon().unwrap().ammo.reserve, start - 10);
        inventory.take_rounds(group, 10_000);
        assert_eq!(inventory.held_weapon().unwrap().ammo.reserve, start);
    }

    #[test]
    fn preset_loadout_sets_item_properties_bypass_flag_without_affecting_custom() {
        let assault = preset(ASSAULT);
        let mut custom_ids = table();
        let mut custom_inv = Inventory::default();
        let custom_frames = custom_inv.grant(season3(), LOCAL_PLAYER, assault, &mut custom_ids).unwrap();

        let mut preset_ids = table();
        let mut preset_inv = Inventory::default();
        let preset_flags = ItemFlags { preset: true, borrowed: false };
        let preset_frames = preset_inv.grant_with_flags(season3(), LOCAL_PLAYER, assault, preset_flags, &mut preset_ids).unwrap();

        assert_ne!(custom_frames, preset_frames, "preset grant must set the native ItemProperties bypass flag");
        assert!(preset_inv.weapons.iter().flatten().all(|w| w.item.flags == preset_flags
            && w.modifiers.iter().all(|m| m.flags == preset_flags)));
        assert_eq!(preset_inv.gadget.unwrap().flags, preset_flags);
        assert!(custom_inv.weapons.iter().flatten().all(|w| w.item.flags == ItemFlags::default()));
        assert_eq!(custom_inv.gadget.unwrap().flags, ItemFlags::default());

        // Verify the exact bit layout in write_item_properties_with_flags:
        // trailing two booleans pack into one bit-packed byte (bit 0 = preset, bit 1 = borrowed).
        let encode = |flags| {
            let mut w = Writer::with_ids(&preset_ids);
            write_item_properties_with_flags(&mut w, flags);
            Message::parse(&w.into_message(1)).unwrap().body
        };
        let default_bytes = encode(ItemFlags::default());
        let preset_bytes = encode(ItemFlags { preset: true, borrowed: false });
        let borrowed_bytes = encode(ItemFlags { preset: false, borrowed: true });
        assert_eq!(default_bytes.last(), Some(&0x00));
        assert_eq!(preset_bytes.last(), Some(&0x01));
        assert_eq!(borrowed_bytes.last(), Some(&0x02));
    }
}
