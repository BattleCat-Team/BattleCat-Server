//! Match weapon drops. The death throw covers the fall, and the loot state adds the
//! landed weapon interaction on clients that support swapping.

use std::time::{Duration, Instant};

use super::actions::ThrowRequest;
use super::skills::ballistic::distance;
use super::world::LOCAL_PLAYER;
use crate::build::Build;
use crate::content::{Ammo, LoadoutWeapon, WeaponGroup};
use crate::wire::{Id, IdTable, Reader, Writer};

const LIFETIME_AFTER_IMPACT: Duration = Duration::from_millis(5000);
const WEAPON_LOOT_LIFETIME: Duration = Duration::from_secs(30);
const PICKUP_RADIUS: f32 = 1.5;
/// `weaponPickupInteraction.myRadius` in the client interaction presets.
const SWAP_RADIUS: f32 = 3.;
const PICKUP_HEIGHT: f32 = 2.;
const MAX_HAND_DISTANCE: f32 = 4.;
const MAX_FALL: f32 = 10.;
const MAX_FLIGHT_MS: i64 = 3000;
const FIRST_LOOT_ID: u64 = 0xC_0000_0000;
const LOOT_STATE: u32 = 0x20;
/// Weapon pickup requires the pile's state group to equal the local match agent's group.
const MATCH_LOOT_GROUP: i32 = -2;

/// A dying soldier's throw of one of their loadout weapons, at `body` (their last position).
/// `variant` must match that weapon's `WeaponDrop` index in `myFireEvents`; the client's
/// `throwConfirmation` handler indexes `myFireEvents[variant]` without bounds checking.
pub fn plausible(request: &ThrowRequest, body: [f32; 3], variant: u8) -> bool {
    request.variant == variant
        && request.fuse_ms == -1 && request.object_ids[0] != crate::wire::Id::NULL
        && distance(request.origin, body) <= MAX_HAND_DISTANCE
        && distance(request.end.position, request.origin) <= MAX_FALL
        && (0..=MAX_FLIGHT_MS).contains(&request.end.elapsed_ms)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Weapon {
    pub loadout: LoadoutWeapon,
    pub group: WeaponGroup,
    pub ammo: Ammo,
    pub original_clip: i32,
}

impl Weapon {
    fn rounds(&self) -> i32 { self.ammo.clip.saturating_add(self.ammo.reserve) }

    /// Take reserve first so the dropped magazine stays loaded whenever possible.
    pub fn take_rounds(&mut self, limit: i32) -> i32 {
        let reserve = self.ammo.reserve.min(limit);
        let clip = self.ammo.clip.min(limit - reserve);
        self.ammo.reserve -= reserve;
        self.ammo.clip -= clip;
        reserve + clip
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Thrown {
    pub position: [f32; 3],
    pub flight: Duration,
    pub weapon: Weapon,
}

impl Thrown {
    pub fn new(request: &ThrowRequest, weapon: Weapon) -> Self {
        Self { position: request.end.position, flight: Duration::from_millis(request.end.elapsed_ms as u64), weapon }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Pickup {
    pub conn: usize,
    pub group: WeaponGroup,
    pub rounds: i32,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Loot {
    pub pile: Id,
    pub item: Id,
    pub item_type: Id,
    pub position: [f32; 3],
}

impl Loot {
    /// Season 3 LootState, full pile with one ItemInfo and two default world references.
    pub fn show(self, build: &Build, ids: &mut IdTable) -> Vec<u8> {
        let mut frames = super::events::announce(build, ids, &[Id::NULL, self.pile, self.item, self.item_type]);
        let mut w = Writer::with_ids(ids);
        w.int(MATCH_LOOT_GROUP);
        w.uint(LOOT_STATE);
        w.uint(1);
        w.id(self.pile);
        w.boolean(false); // Full pile.
        w.boolean(false);
        w.int(0); // Default pile kind.
        w.boolean(true); // World position follows.
        w.boolean(false);
        w.empty(); // No item sharing metadata.
        w.boolean(false);
        w.id(Id::NULL); // No bound entity.
        w.int(0);
        w.boolean(false); // Public weapon loot is not a traded pile.
        for _ in 0..2 {
            w.id(Id::NULL);
            w.empty(); // Empty world reference name.
            w.uint(0);
        }
        w.uint(1);
        w.id(self.item);
        w.id(self.item_type);
        super::inventory::write_item_properties(&mut w);
        w.boolean(false);
        w.empty(); // No preview attachments. The server equips the original attachments on pickup.
        w.id(self.item);
        w.int(0);
        w.int(1);
        w.int(0);
        for value in self.position { w.float(value); }
        w.id(Id::NULL); // Public loot.
        w.boolean(false);
        frames.extend(w.into_message(build.events.object_state));
        frames
    }
}

pub(super) fn remove_loot(build: &Build, ids: &IdTable, piles: &[Id]) -> Vec<u8> {
    let piles: Vec<_> = piles.iter().filter_map(|&id| ids.index(id)).collect();
    if piles.is_empty() { return Vec::new(); }
    let mut w = Writer::with_ids(ids);
    w.int(MATCH_LOOT_GROUP);
    w.uint(LOOT_STATE);
    w.uint(piles.len() as u32);
    for index in piles { w.uint(index); }
    w.boolean(false);
    w.into_message(build.events.object_removal)
}

#[derive(Clone, Copy)]
pub(super) struct SwapRequest {
    pub pile: Id,
    pub item: Id,
}

impl SwapRequest {
    pub fn read(body: &[u8]) -> anyhow::Result<Self> {
        let mut r = Reader::new(body);
        anyhow::ensure!(r.raw_id()? == LOCAL_PLAYER, "pickup request for another soldier");
        let request = Self { pile: r.raw_id()?, item: r.raw_id()? };
        anyhow::ensure!(r.int()? == 1, "unsupported loot request");
        r.finish()?;
        Ok(request)
    }

    pub fn response(self, build: &Build, ids: &IdTable, accepted: bool) -> Vec<u8> {
        let Some(delimiter) = build.events.weapon_pickup else { return Vec::new() };
        if ids.index(self.pile).is_none() || ids.index(self.item).is_none() { return Vec::new(); }
        let mut w = Writer::with_ids(ids);
        w.id(LOCAL_PLAYER);
        w.id(self.pile);
        w.id(self.item);
        w.int(if accepted { 2 } else { 3 });
        w.into_message(delimiter)
    }

    /// Detach the item from the pile before removing it. Whole-pile removal would
    /// otherwise destroy the item the local player's inventory just received.
    pub fn claim(self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let mut w = Writer::with_ids(ids);
        w.int(MATCH_LOOT_GROUP);
        w.uint(LOOT_STATE);
        w.uint(1);
        w.id(self.pile);
        w.boolean(true); // Update an existing pile.
        w.boolean(false);
        w.int(0); // Default pile kind.
        w.boolean(false); // Position is unchanged.
        w.boolean(false); // Item sharing is unchanged.
        w.boolean(false); // Bound entity is unchanged.
        w.uint(1); // One ItemRemovalInfo.
        w.id(self.item);
        w.id(LOCAL_PLAYER); // The client retains the item when the recipient is local.
        w.boolean(false);
        w.empty(); // No item source edits.
        w.id(Id::NULL); // Public loot.
        w.boolean(false);
        w.into_message(build.events.object_state)
    }
}

struct Dropped {
    position: [f32; 3],
    lands_at: Instant,
    expires_at: Instant,
    weapon: Weapon,
    loot: Option<Loot>,
    shown: bool,
}

#[derive(Default)]
pub(super) struct WeaponDrops {
    drops: Vec<Dropped>,
    next_id: u64,
}

impl WeaponDrops {
    pub fn add(&mut self, thrown: Thrown, now: Instant, swappable: bool) {
        if !swappable && thrown.weapon.rounds() == 0 { return; }
        let loot = swappable.then(|| {
            let pile = Id { low: FIRST_LOOT_ID + self.next_id, ..LOCAL_PLAYER };
            let item = Id { low: pile.low + 1, ..pile };
            self.next_id += 2;
            Loot { pile, item, item_type: thrown.weapon.loadout.item_type, position: thrown.position }
        });
        let lands_at = now + thrown.flight;
        let lifetime = if swappable { WEAPON_LOOT_LIFETIME } else { LIFETIME_AFTER_IMPACT };
        self.drops.push(Dropped { position: thrown.position, lands_at, expires_at: lands_at + lifetime,
            weapon: thrown.weapon, loot, shown: false });
    }

    pub fn tick(&mut self, now: Instant) -> (Vec<Loot>, Vec<Id>) {
        let mut expired = Vec::new();
        self.drops.retain(|drop| {
            if now < drop.expires_at { return true; }
            if let Some(loot) = drop.loot.filter(|_| drop.shown) { expired.push(loot.pile); }
            false
        });
        let landed = self.drops.iter_mut().filter_map(|drop| {
            let loot = drop.loot.filter(|_| !drop.shown && now >= drop.lands_at)?;
            drop.shown = true;
            Some(loot)
        }).collect();
        (landed, expired)
    }

    pub fn visible(&self, now: Instant) -> impl Iterator<Item = Loot> + '_ {
        self.drops.iter().filter_map(move |drop| drop.loot.filter(|_| drop.shown
            && now < drop.expires_at))
    }

    pub fn swap_target(&self, request: SwapRequest, ids: &IdTable, feet: [f32; 3], now: Instant)
        -> Option<&Weapon> {
        ids.index(request.pile)?;
        let drop = self.drops.iter().find(|drop| {
            drop.shown && now < drop.expires_at && distance(feet, drop.position) <= SWAP_RADIUS
                && drop.loot.is_some_and(|loot| loot.pile == request.pile && loot.item == request.item)
        })?;
        Some(&drop.weapon)
    }

    pub fn remove(&mut self, pile: Id) {
        self.drops.retain(|drop| drop.loot.is_none_or(|loot| loot.pile != pile));
    }

    /// Give each drop's rounds to the nearest soldier with reserve room. Swappable
    /// weapons keep the uncollected rounds and stay available after an ammo pickup.
    pub fn collect(&mut self, now: Instant, soldiers: &[(usize, [f32; 3])],
        reserve_room: impl Fn(usize, WeaponGroup) -> i32) -> Vec<Pickup> {
        let mut pickups: Vec<Pickup> = Vec::new();
        self.drops.retain_mut(|drop| {
            if now >= drop.expires_at { return drop.loot.is_some(); }
            if now < drop.lands_at || drop.weapon.rounds() == 0 { return true; }
            let group = drop.weapon.group;
            let collector = soldiers.iter()
                .filter(|&&(conn, feet)| reaches_ammo(feet, drop.position) && !pickups.iter().any(|pickup| pickup.conn == conn))
                .filter_map(|&(conn, feet)| {
                    let room = reserve_room(conn, group);
                    (room > 0).then_some((conn, feet, room))
                })
                .min_by(|a, b| horizontal(a.1, drop.position).total_cmp(&horizontal(b.1, drop.position)));
            let Some((conn, _, room)) = collector else { return true };
            let rounds = drop.weapon.take_rounds(room);
            pickups.push(Pickup { conn, group, rounds });
            drop.loot.is_some()
        });
        pickups
    }

    pub fn clear(&mut self) -> Vec<Id> {
        self.drops.drain(..).filter_map(|drop| drop.loot.filter(|_| drop.shown).map(|loot| loot.pile)).collect()
    }
}

fn horizontal(a: [f32; 3], b: [f32; 3]) -> f32 { ((a[0] - b[0]).powi(2) + (a[2] - b[2]).powi(2)).sqrt() }

fn reaches_ammo(feet: [f32; 3], weapon: [f32; 3]) -> bool {
    horizontal(feet, weapon) <= PICKUP_RADIUS && (feet[1] - weapon[1]).abs() <= PICKUP_HEIGHT
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loot_creation_and_removal_match_the_season3_client_codec() {
        let pile = Id { low: FIRST_LOOT_ID, ..LOCAL_PLAYER };
        let item = Id { low: pile.low + 1, ..pile };
        let item_type = Id { low: 0x11, high: 0x22 };
        let loot = Loot { pile, item, item_type, position: [1., 2., 3.] };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, pile, item, item_type, LOCAL_PLAYER]);
        let build = crate::build::season3();
        let frames = loot.show(build, &mut ids);
        let creation = crate::wire::Message::parse(&frames).unwrap();
        assert_eq!(creation.opcode, build.events.object_state);
        assert_eq!(creation.body, fixture!("season3-weapon-loot-create"));

        let request = SwapRequest { pile, item };
        let frames = request.response(build, &ids, true);
        let response = crate::wire::Message::parse(&frames).unwrap();
        assert_eq!(Some(response.opcode), build.events.weapon_pickup);
        assert_eq!(response.body, fixture!("season3-weapon-loot-accepted"));

        let frames = request.claim(build, &ids);
        let claim = crate::wire::Message::parse(&frames).unwrap();
        assert_eq!(claim.opcode, build.events.object_state);
        assert_eq!(claim.body, fixture!("season3-weapon-loot-claimed"));

        let frames = remove_loot(build, &ids, &[pile]);
        let removal = crate::wire::Message::parse(&frames).unwrap();
        assert_eq!(removal.opcode, build.events.object_removal);
        assert_eq!(removal.body, fixture!("season3-weapon-loot-remove"));
    }

    fn drop_at(position: [f32; 3]) -> Thrown {
        Thrown { position, flight: Duration::from_millis(400), weapon: Weapon {
            loadout: LoadoutWeapon { item_type: Id::NULL, modifiers: Vec::new() },
            group: WeaponGroup::AssaultRifle, ammo: Ammo { clip: 30, reserve: 60 }, original_clip: 30,
        } }
    }

    #[test]
    fn the_weapon_prompt_has_a_three_meter_swap_radius() {
        let now = Instant::now();
        let mut drops = WeaponDrops::default();
        drops.add(drop_at([0., 0., 0.]), now, true);
        let landed = now + Duration::from_millis(400);
        let loot = drops.tick(landed).0[0];
        let request = SwapRequest { pile: loot.pile, item: loot.item };
        let mut ids = IdTable::default();
        ids.add(&[loot.pile, loot.item]);
        assert!(drops.swap_target(request, &ids, [2.05, 0.06, 0.], landed).is_some());
        assert!(drops.swap_target(request, &ids, [3.01, 0., 0.], landed).is_none());
        assert!(drops.swap_target(request, &ids, [2.9, 1., 0.], landed).is_none());
    }
    fn anyone(_: usize, _: WeaponGroup) -> i32 { 90 }
    fn conns(pickups: Vec<Pickup>) -> Vec<usize> { pickups.into_iter().map(|pickup| pickup.conn).collect() }

    #[test]
    fn a_landed_weapon_goes_to_the_nearest_soldier_once() {
        let start = Instant::now();
        let mut drops = WeaponDrops::default();
        drops.add(drop_at([0., 0., 0.]), start, false);
        let soldiers = [(1, [1.2, 0., 0.]), (2, [0.5, 0.2, 0.])];
        assert!(drops.collect(start + Duration::from_millis(100), &soldiers, anyone).is_empty(), "still falling");
        assert_eq!(drops.collect(start + Duration::from_millis(500), &soldiers, anyone), [Pickup { conn: 2, group: WeaponGroup::AssaultRifle, rounds: 90 }]);
        assert!(drops.collect(start + Duration::from_millis(600), &soldiers, anyone).is_empty());
    }

    #[test]
    fn a_weapon_out_of_reach_or_expired_is_not_taken() {
        let start = Instant::now();
        let mut drops = WeaponDrops::default();
        drops.add(drop_at([0., 0., 0.]), start, false);
        drops.add(drop_at([10., 0., 0.]), start, false);
        let later = start + Duration::from_millis(500);
        assert!(drops.collect(later, &[(1, [0., 3., 0.]), (2, [2., 0., 0.])], anyone).is_empty());
        // One soldier takes one weapon per pass even when two lie at their feet.
        drops.add(drop_at([0.3, 0., 0.]), start, false);
        assert_eq!(conns(drops.collect(later, &[(1, [0., 0., 0.])], anyone)), [1]);
        assert_eq!(conns(drops.collect(later, &[(1, [0., 0., 0.])], anyone)), [1]);
        assert!(drops.collect(start + Duration::from_millis(5401), &[(1, [10., 0., 0.])], anyone).is_empty(), "the clients removed it");
    }

    #[test]
    fn only_a_soldier_who_takes_the_group_picks_it_up_and_empty_weapons_stay_out() {
        let start = Instant::now();
        let mut drops = WeaponDrops::default();
        let mut empty = drop_at([0., 0., 0.]);
        empty.weapon.ammo = Ammo { clip: 0, reserve: 0 };
        drops.add(empty, start, false);
        let mut shotgun = drop_at([0., 0., 0.]);
        shotgun.weapon.group = WeaponGroup::Shotgun;
        drops.add(shotgun, start, false);
        let later = start + Duration::from_millis(500);
        let soldiers = [(1, [0.2, 0., 0.]), (2, [1., 0., 0.])];
        let pickups = drops.collect(later, &soldiers, |conn, group| if conn == 2 && group == WeaponGroup::Shotgun { 90 } else { 0 });
        assert_eq!(pickups, [Pickup { conn: 2, group: WeaponGroup::Shotgun, rounds: 90 }], "the nearer soldier has no shotgun");
        assert!(drops.collect(later, &soldiers, anyone).is_empty(), "the empty weapon was never placed");
    }
}
