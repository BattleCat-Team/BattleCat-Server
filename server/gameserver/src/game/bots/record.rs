//! A bot's input batch in the S3 client format (`input::decode_season3`): complete records with
//! the bot's movement, locomotion actions and weapon actions with their projectile contacts.

use crate::build::Build;
use crate::wire::{Id, Writer};

use super::super::world::LOCAL_PLAYER;
use super::super::inventory::Inventory;

/// Every field flag: a record whose delta is zero must carry all of them for an observer's validator.
const COMPLETE: u8 = 0xff;
/// The field after the pitch; a spawning client's first complete record holds this value.
const LOOK_FIELD: u16 = 1000;
/// The byte after the movement state; clients send 127.
const STATE_TAIL: u8 = 127;
/// Clients end a record with this tag; the relay replaces it with each receiver's playback byte.
const RECORD_TAG: u8 = 0x80;

/// Projectile contact flag bits (`read_projectile_season3`).
const HIT: u64 = 1;
const CHARACTER: u64 = 1 << 8;
const PART: u64 = 1 << 9;
const NO_ORIGIN: u64 = 1 << 10;
const NO_WEAPON: u64 = 1 << 12;

/// The surface material clients report for a soldier hit.
const SOLDIER_MATERIAL: Id = Id { low: 9_563_657_091_558_575_532, high: 9_513_187_796 };

/// S3 ammo transaction: firing reports the new clip, a finished reload the new clip and reserve.
pub const FIRE: i32 = 5;
pub const RELOAD: i32 = 3;

/// One input record of a bot, measured as a client measures it.
#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    pub sequence: i32,
    pub clock: u64,
    /// The movement stick: magnitude-scaled strafe and forward, then the normalized direction.
    pub stick: [i16; 4],
    /// Facing in radians, `atan2(dx, dz)`.
    pub heading: f32,
    /// Vertical look in units of π/32767.
    pub pitch: i16,
    /// Feet position as an offset from the input origin.
    pub offset: [f32; 3],
    pub state: u8,
    pub actions: Vec<Action>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Locomotion { sequence: u32, kind: i32 },
    Weapon(WeaponUse),
    WeaponWindup { sequence: u32, item: Id, item_type: Id, elapsed_ms: i32 },
    /// The held weapon's `QuickDeploy` step for an ability thrown from the body. Observers play the ability's
    /// draw from it, not from the equip.
    QuickDeploy { sequence: u32, item: Id, item_type: Id, thrown: bool },
    Navigation { sequence: u32, mantle: Option<Mantle> },
    Throw(BotThrow),
    Equip { item: Id, sequence: u32 },
    /// Puts a thrown ability away (equip action 3, idle slot 9).
    PutAway { item: Id, sequence: u32 },
    Impact(BotImpact),
}

#[derive(Debug, Clone, PartialEq)]
pub struct BotImpact {
    pub sequence: u32,
    pub entity: Id,
    pub position: [f32; 3],
    pub started_at: i64,
    pub elapsed_ms: i64,
}

/// A thrown gadget or ability (Frag, Flashbang, EMP, Smoke, Proximity Mine, Mag Barrier, El Remedio,
/// Biovida Boost, Firebomb, Incinerator Drone, Spiderbot, Intel Suit, Ghillie Suit, ADS, Shock Wire).
#[derive(Debug, Clone, PartialEq)]
pub struct BotThrow {
    pub sequence: u32,
    pub item: Id,
    pub object_ids: [Id; 2],
    pub origin: [f32; 3],
    pub direction: [f32; 3],
    pub landing: [f32; 3],
    pub landing_rotation: [f32; 3],
    pub normal: [f32; 3],
    pub started_at: i64,
    pub fuse_ms: i64,
    pub flight_ms: i64,
    pub variant: u8,
    pub counter: u8,
}

/// Navigation action types: a mantle starts, and the navigation it started ends.
const MANTLE_START: i32 = 14;
const NAVIGATION_END: i32 = 12;
/// The mantle path's type byte in every logged mantle.
const MANTLE_PATH: u8 = 14;
/// Clients name the navigation link they mantle; the server's baked navigation has no such IDs, and the
/// end action's empty path carries this value.
const NO_LINK: u32 = u32::MAX;
/// The client's distance from a mantle's foot edge to its grip on the top, the grip inset, and the hand offset it sends.
const GRIP_DISTANCE: f32 = 0.8;
const GRIP_INSET: f32 = 0.42;
const HAND_OFFSET: [f32; 3] = [0., -0.41, 0.];
/// The value after the facing in every logged navigation action.
const NAVIGATION_TAIL: i32 = 3;

/// A mantle's start as a client reports it: the wall's foot and top edge, where the soldier stands and faces.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mantle {
    pub foot: [[f32; 3]; 2],
    pub top: [[f32; 3]; 2],
    /// Horizontal unit direction from the foot over the wall.
    pub inward: [f32; 3],
    pub position: [f32; 3],
    pub facing: [f32; 3],
}

/// A weapon action: its ammo transaction and, when it fires, one contact per pellet.
#[derive(Debug, Clone, PartialEq)]
pub struct WeaponUse {
    pub sequence: u32,
    pub item: Id,
    pub item_type: Id,
    pub ammo: Ammo,
    pub pellets: Vec<Contact>,
    pub windup_ms: i32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ammo {
    pub kind: i32,
    pub counter: u8,
    pub clip: i32,
    pub reserve: i32,
}

/// Where one pellet ended, and the soldier it hit there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Contact {
    pub origin: [f32; 3],
    /// The projectile clock: twice the input clock.
    pub clock: u64,
    pub end: [f32; 3],
    pub counter: u8,
    pub tail: i32,
    pub hit: Option<SoldierHit>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SoldierHit {
    /// The soldier as the bot's world names it.
    pub entity: Id,
    pub part: Id,
    /// The hit point relative to the soldier's feet.
    pub local: [f32; 3],
}

/// Compact snapshot of the last emitted bot record, used to delta-compress subsequent records.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DeltaBase {
    pub sequence: i32,
    pub stick: [i16; 4],
    pub yaw: u16,
    pub pitch: i16,
    pub offset: [f32; 3],
    pub state: u8,
}

fn yaw_u16(heading: f32) -> u16 {
    (heading.rem_euclid(std::f32::consts::TAU) / std::f32::consts::TAU * 65536.) as u32 as u16
}

/// The batch body for `build.events.input_batch` (complete records, used by unit tests).
#[cfg(test)]
pub fn batch(build: &Build, records: &[Record], inventory: &Inventory) -> Vec<u8> {
    let mut none = None;
    batch_inner(build, records, inventory, &mut none, false)
}

/// Delta-compressed bot input batch: the first record (or any record after a teleport/reset) is written
/// complete (`0xff`, `delta = 0`), while subsequent records reference the previous record (`delta > 0`)
/// and omit unchanged fields (including the 12 zero bytes of `flags & 16` and constant `STATE_TAIL`).
pub fn batch_delta(build: &Build, records: &[Record], inventory: &Inventory, previous: &mut Option<DeltaBase>) -> Vec<u8> {
    batch_inner(build, records, inventory, previous, true)
}

fn batch_inner(build: &Build, records: &[Record], inventory: &Inventory, previous: &mut Option<DeltaBase>, compress: bool) -> Vec<u8> {
    let base = records.first().expect("a batch holds a record").clock;
    let mut w = Writer::default();
    w.i64(base as i64);
    w.byte(u8::try_from(records.len()).expect("a batch holds few records"));
    for record in records {
        let yaw = yaw_u16(record.heading);
        let delta = if compress {
            previous
                .filter(|prev| record.sequence > prev.sequence && (record.sequence - prev.sequence) <= 64)
                .map(|prev| (record.sequence - prev.sequence) as u64)
        } else {
            None
        };
        let flags = match (delta, *previous) {
            (Some(_), Some(prev)) => {
                let mut f = 0u8;
                if record.stick != prev.stick { f |= 1; }
                if yaw != prev.yaw || record.pitch != prev.pitch { f |= 2; }
                if record.offset != prev.offset { f |= 4; }
                if record.state != prev.state { f |= 8; }
                if !record.actions.is_empty() { f |= 64; }
                f
            }
            _ => COMPLETE,
        };
        w.byte(flags);
        w.uint((record.sequence as u32) << 1 | 1);
        w.uint(delta.unwrap_or(0) as u32);
        w.int(i32::try_from(record.clock - base).expect("a batch spans little time"));
        if flags & 1 != 0 {
            for value in record.stick { w.int(value.into()); }
        }
        if flags & 2 != 0 {
            w.raw(&yaw.to_le_bytes());
            w.int(record.pitch.into());
            w.u16(LOOK_FIELD);
        }
        if flags & 4 != 0 {
            for value in record.offset { w.float(value); }
        }
        if flags & 16 != 0 {
            for _ in 0..3 { w.float(0.); }
        }
        if flags & 128 != 0 {
            w.int(0); // Health: the relay writes the server's.
        }
        if flags & 8 != 0 {
            w.byte(record.state);
        }
        if flags & 32 != 0 {
            w.byte(STATE_TAIL);
        }
        if flags & 64 != 0 {
            w.byte(u8::try_from(record.actions.len()).expect("a record holds few actions"));
            for action in &record.actions {
                match action {
                    Action::Locomotion { sequence, kind } => {
                        w.u16(build.actions.basic);
                        w.uint(*sequence);
                        w.int(*kind);
                    }
                    Action::Weapon(weapon) => {
                        w.u16(build.actions.weapon);
                        write_weapon(&mut w, weapon);
                    }
                    Action::WeaponWindup { sequence, item, item_type, elapsed_ms } => {
                        w.u16(build.actions.weapon);
                        write_weapon_header(&mut w, *sequence, *item, *item_type);
                        w.uint(0);
                        w.uint(0);
                        write_weapon_tail(&mut w, *elapsed_ms);
                    }
                    Action::QuickDeploy { sequence, item, item_type, thrown } => {
                        w.u16(build.actions.weapon);
                        write_weapon_header(&mut w, *sequence, *item, *item_type);
                        w.uint(0); // No ammunition change and no projectiles.
                        w.uint(0);
                        w.boolean(true);
                        w.int(10);
                        w.int(if *thrown { 10 } else { 3 });
                        w.boolean(false);
                        w.int(0);
                    }
                    Action::Navigation { sequence, mantle } => {
                        w.u16(build.actions.navigation);
                        write_navigation(&mut w, *sequence, mantle.as_ref());
                    }
                    Action::Throw(throw) => {
                        w.u16(build.actions.throw);
                        write_throw(&mut w, throw);
                    }
                    Action::Equip { item, sequence } => {
                        w.u16(build.actions.equip);
                        inventory.write_bot_equip(&mut w, build.codec, *item, *sequence, false);
                    }
                    Action::PutAway { item, sequence } => {
                        w.u16(build.actions.equip);
                        inventory.write_bot_equip(&mut w, build.codec, *item, *sequence, true);
                    }
                    Action::Impact(impact) => {
                        w.u16(build.actions.impact);
                        w.uint(impact.sequence);
                        for id in [LOCAL_PLAYER, impact.entity, Id::NULL] { w.raw_id(id); }
                        for axis in impact.position { w.float(axis); }
                        for _ in 0..9 { w.float(0.); }
                        w.i64(impact.started_at);
                        w.i64(impact.started_at + impact.elapsed_ms);
                        w.byte(0);
                        for _ in 0..4 { w.boolean(false); }
                        w.byte(0);
                    }
                }
            }
        }
        w.byte(RECORD_TAG);
        *previous = Some(DeltaBase { sequence: record.sequence, stick: record.stick, yaw, pitch: record.pitch,
            offset: record.offset, state: record.state });
    }
    w.into_bytes()
}

fn write_weapon_header(w: &mut Writer, sequence: u32, item: Id, item_type: Id) {
    w.uint(sequence);
    w.raw_id(LOCAL_PLAYER);
    w.raw_id(item);
    w.raw_id(item_type);
    w.int(0);
}

fn write_weapon(w: &mut Writer, weapon: &WeaponUse) {
    write_weapon_header(w, weapon.sequence, weapon.item, weapon.item_type);
    w.uint(1);
    let Ammo { kind, counter, clip, reserve } = weapon.ammo;
    w.int(kind);
    w.byte(counter);
    w.int(clip);
    if kind == RELOAD { w.int(reserve); }
    w.uint(u32::try_from(weapon.pellets.len()).expect("a round has few pellets"));
    for (index, contact) in weapon.pellets.iter().enumerate() {
        // Only a round's first pellet carries the muzzle and clock.
        let weapon_type = (index == 0 && weapon.windup_ms > 0).then_some(weapon.item_type);
        write_contact(w, contact, index == 0, weapon_type);
    }
    write_weapon_tail(w, weapon.windup_ms);
}

fn write_weapon_tail(w: &mut Writer, windup_ms: i32) {
    w.boolean(false);
    w.boolean(false);
    w.int(windup_ms);
}

/// NavigationAction (see `actions::NavigationAction::read`): a mantle start carries its path, the end an empty one.
fn write_navigation(w: &mut Writer, sequence: u32, mantle: Option<&Mantle>) {
    let vec3 = |w: &mut Writer, value: [f32; 3]| for axis in value { w.float(axis); };
    w.uint(sequence);
    w.int(if mantle.is_some() { MANTLE_START } else { NAVIGATION_END });
    vec3(w, [0.; 3]);
    w.int(if mantle.is_some() { 0 } else { -1 });
    w.boolean(true);
    match mantle {
        Some(mantle) => {
            w.byte(MANTLE_PATH);
            w.raw_id(Id::NULL);
            w.uint(NO_LINK);
            for point in mantle.foot.into_iter().chain(mantle.top) { vec3(w, point); }
            w.uint(1);
            // The grip: inset from the top edge along the wall lip, slightly below its surface, and the direction over the wall.
            for point in mantle.top {
                vec3(w, [point[0] - mantle.inward[0] * GRIP_INSET, point[1] - 0.09, point[2] - mantle.inward[2] * GRIP_INSET]);
            }
            vec3(w, mantle.inward);
            w.float(GRIP_DISTANCE);
            w.float(GRIP_INSET);
            w.byte(0);
            vec3(w, HAND_OFFSET);
            vec3(w, mantle.position);
            vec3(w, mantle.facing);
        }
        None => {
            w.byte(0);
            w.raw_id(Id::NULL);
            w.uint(NO_LINK);
            for _ in 0..4 { vec3(w, [0.; 3]); }
            w.uint(0);
            w.float(0.);
            w.float(0.);
            w.byte(0);
            for _ in 0..3 { vec3(w, [0.; 3]); }
        }
    }
    w.float(0.);
    w.int(NAVIGATION_TAIL);
}

/// Season 3 `ThrowRequest` (`actions::thrown::ThrowRequest::read`).
fn write_throw(w: &mut Writer, throw: &BotThrow) {
    let vec3 = |w: &mut Writer, value: [f32; 3]| for axis in value { w.float(axis); };
    w.uint(throw.sequence);
    w.raw_id(LOCAL_PLAYER);
    w.raw_id(throw.item);
    w.raw_id(throw.object_ids[0]);
    w.raw_id(throw.object_ids[1]);
    vec3(w, throw.origin);
    vec3(w, throw.direction);
    // Laid out as a client's throw of a deployable: the trajectory's last point is its impact (flags 2, hit), and
    // other players' clients finish the flying object there. Without it they keep it beside the server's device.
    w.i64(throw.started_at);
    w.i64(throw.fuse_ms);
    w.i64(-1);
    w.byte(throw.variant);
    w.byte(throw.counter);
    w.boolean(true);
    w.uint(2);
    let seconds = (throw.flight_ms.max(1) as f32) / 1000.;
    let speed = (0..3).map(|axis| (throw.landing[axis] - throw.origin[axis]).powi(2)).sum::<f32>().sqrt() / seconds;
    for (position, elapsed_ms, normal, impact) in [
        (throw.origin, 0, [0., 1., 0.], false),
        (throw.landing, throw.flight_ms.max(0), throw.normal, true),
    ] {
        vec3(w, position);
        vec3(w, throw.direction);
        w.i64(elapsed_ms);
        w.float(speed);
        w.boolean(false);
        w.uint(if impact { 2 } else { 0 });
        w.raw_id(Id::NULL);
        w.raw_id(Id::NULL);
        w.boolean(impact);
        w.boolean(false);
        vec3(w, normal);
    }
    vec3(w, throw.landing_rotation);
    vec3(w, [0., 1., 0.]);
    vec3(w, [0.; 3]);
}

/// Client `skillStart` request body (`skills::StartRequest::parse`) with raw IDs.
/// A graph listener's network-synced report (`skills::NodeFinished::parse`), such as Flash Shield's `ShootPressed`.
pub fn node_finished(instance: Id, node: i32) -> Vec<u8> {
    let mut w = Writer::default();
    w.int(1);
    w.raw_id(LOCAL_PLAYER);
    w.raw_id(instance);
    w.int(node);
    w.boolean(false);
    w.uint(0);
    w.into_bytes()
}

pub fn skill_start(scripts: [Id; 3], instance: Id, flags: u8) -> Vec<u8> {
    skill_start_with_args(scripts, instance, flags, Vec::new())
}

pub fn skill_start_with_args(scripts: [Id; 3], instance: Id, flags: u8,
    arguments: Vec<super::super::skills::Argument>) -> Vec<u8> {
    let mut w = Writer::default();
    super::super::skills::StartRequest { actor: LOCAL_PLAYER, scripts, instance, arguments, flags,
        reused_instance: false }.write(&mut w);
    w.into_bytes()
}

/// Season 3 `continuousFire` request body (`skills::fire::FireRequest::parse`) for Purifier.
pub fn continuous_fire(weapon: Id, firing: bool, direction: [f32; 3]) -> Vec<u8> {
    let mut w = Writer::default();
    w.raw_id(LOCAL_PLAYER);
    w.raw_id(weapon);
    w.boolean(firing);
    w.int(0);
    for axis in direction { w.float(axis); }
    w.into_bytes()
}

/// Client `validateTargets` request body (`skills::hijack::ValidateTargets::parse`) for DedSec Hijack.
pub fn validate_targets(instance: Id, node: i32, entity: Id, position: [f32; 3], camera: [f32; 3]) -> Vec<u8> {
    let mut w = Writer::default();
    w.int(1);
    w.raw_id(LOCAL_PLAYER);
    w.raw_id(instance);
    w.int(node);
    w.boolean(false);
    w.boolean(false);
    w.uint(1);
    w.raw_id(entity);
    w.uint(1);
    for axis in position { w.float(axis); }
    for axis in camera { w.float(axis); }
    w.into_bytes()
}

fn write_contact(w: &mut Writer, contact: &Contact, first: bool, weapon_type: Option<Id>) {
    let mut flags = if weapon_type.is_none() { NO_WEAPON } else { 0 };
    if !first { flags |= NO_ORIGIN; }
    if contact.hit.is_some() { flags |= HIT | CHARACTER | PART; }
    w.u64(flags);
    if first {
        for value in contact.origin { w.float(value); }
        w.u64(contact.clock);
    }
    for value in contact.end { w.float(value); }
    w.uint(0); // No additions to the action's ID table: the hit names its IDs directly.
    w.byte(contact.counter);
    if let Some(weapon_type) = weapon_type {
        w.raw_id(weapon_type);
        w.int(0);
        w.int(0);
    }
    if let Some(hit) = contact.hit {
        let [x, y, z] = hit.local;
        let distance = (x * x + y * y + z * z).sqrt();
        let (yaw, pitch) = (x.atan2(z), (y / distance.max(1e-6)).clamp(-1., 1.).asin());
        let angle = |radians: f32| (radians / std::f32::consts::PI * 32767.).round() as i32;
        w.int(angle(yaw));
        w.int(angle(pitch));
        w.int((distance * 1024.).round().min(f32::from(i16::MAX)) as i32);
        w.raw_id(hit.entity);
        w.int(0);
        w.int(0);
        w.raw_id(SOLDIER_MATERIAL);
        w.raw_id(hit.part);
    }
    w.byte(0);
    w.int(0);
    w.int(contact.tail);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::input;

    fn hit_round(build: &Build) -> Record {
        let contact = Contact { origin: [1., 1.5, 2.], clock: 2000, end: [1., 1.2, 12.], counter: 7, tail: 3,
            hit: Some(SoldierHit { entity: Id { low: 0x3_0002, ..LOCAL_PLAYER }, part: Id { low: 1, high: 2 }, local: [0., 1.2, -0.3] }) };
        let miss = Contact { hit: None, end: [1.5, 1.2, 12.], counter: 8, ..contact };
        let item = Id { low: 0x105, high: 0x0000_0001_0000_0000 };
        let weapon = WeaponUse { sequence: 4, item, item_type: Id { low: 9, high: 10 },
            ammo: Ammo { kind: FIRE, counter: 2, clip: 29, reserve: 0 }, pellets: vec![contact, miss], windup_ms: 0 };
        let _ = build;
        Record { sequence: 12, clock: 1000, stick: [0, 3157, 0, 32767], heading: 1., pitch: -2000, offset: [0.5, 0., -1.],
            state: 2, actions: vec![Action::Locomotion { sequence: 3, kind: 7 }, Action::Weapon(weapon)] }
    }

    #[test]
    fn bot_batches_decode_as_client_input() {
        let build = crate::build::season3();
        let first = hit_round(build);
        let second = Record { sequence: 13, clock: 1016, actions: Vec::new(), offset: [0.6, 0., -1.], ..first.clone() };
        let body = batch(build, &[first, second], &Inventory::default());
        let batch = input::decode(build, &body, LOCAL_PLAYER, None).unwrap();
        assert_eq!(batch.received_sequences, [12, 13]);
        assert_eq!(batch.newest(None), Some(input::Checkpoint { sequence: 13, clock: 1016 }));
        assert_eq!(batch.positions, [(12, [0.5, 0., -1.]), (13, [0.6, 0., -1.])]);
        assert!((batch.headings[1].1 - 1.).abs() < 1e-3);
        assert_eq!(batch.actions[0].kind, 7);
        let weapon = &batch.weapon_actions[0];
        assert_eq!((weapon.item, weapon.clip_ammo, weapon.projectiles), (Id { low: 0x105, high: 0x0000_0001_0000_0000 }, 29, 2));
        assert_eq!(weapon.rays.len(), 2);
        let ray = &weapon.rays[0];
        assert_eq!((ray.origin, ray.shot, ray.end), (Some([1., 1.5, 2.]), Some((2000, 7)), [1., 1.2, 12.]));
        let hit = ray.hits[0];
        assert_eq!((hit.entity, hit.part, hit.impact), (Id { low: 0x3_0002, ..LOCAL_PLAYER }, Some(Id { low: 1, high: 2 }), [1., 1.2, 12.]));
        assert!((hit.position[1] - 1.2).abs() < 0.01 && (hit.position[2] + 0.3).abs() < 0.01);
        assert!(weapon.rays[1].hits.is_empty() && weapon.rays[1].origin == Some([1., 1.5, 2.]));
    }

    #[test]
    fn bot_mantles_decode_as_client_navigation_actions() {
        let build = crate::build::season3();
        let mantle = Mantle { foot: [[0., 0., 0.], [0., 0., 1.]], top: [[0.8, 1.9, 0.], [0.8, 1.9, 1.]], inward: [1., 0., 0.],
            position: [-0.5, 0., 0.5], facing: [1., 0., 0.] };
        let record = |sequence, clock, navigation| Record { sequence, clock, stick: [0; 4], heading: 0., pitch: 0, offset: [0.; 3],
            state: 2, actions: vec![navigation] };
        let body = batch(build, &[record(1, 1000, Action::Navigation { sequence: 1, mantle: Some(mantle) }),
            record(2, 1016, Action::Navigation { sequence: 2, mantle: None })], &Inventory::default());
        let decoded = input::decode(build, &body, LOCAL_PLAYER, None).unwrap();
        assert_eq!(decoded.navigation_actions.iter().map(|action| (action.kind, action.echo.sequence)).collect::<Vec<_>>(),
            [(MANTLE_START, 1), (NAVIGATION_END, 2)]);
        let mut relayed = None;
        assert!(input::relay(build, &body, LOCAL_PLAYER, None, 100, &mut relayed, input::RelayOrigin::sender([0.; 3])).unwrap().is_some());
    }

    #[test]
    fn a_bots_put_away_after_a_thrown_device_matches_the_clients_and_reaches_observers() {
        let build = crate::build::season3();
        let mut inventory = Inventory::default();
        let mut ids = crate::wire::IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        let faction = crate::content::get().faction(7).unwrap();
        let el_remedio = Id::from_guid("2736EF8C5E3874D00004E7BEEE0A72DB").unwrap();
        inventory.grant_skills(build, LOCAL_PLAYER, el_remedio, faction.ultimate, &mut ids);
        let (item, _) = inventory.ability().unwrap();
        let record = Record { sequence: 1, clock: 1000, stick: [0; 4], heading: 0., pitch: 0, offset: [0.; 3], state: 2,
            actions: vec![Action::PutAway { item, sequence: 4 }] };
        let body = batch(build, std::slice::from_ref(&record), &inventory);
        let request = &input::decode(build, &body, LOCAL_PLAYER, None).unwrap().equip_requests[0];
        assert_eq!((request.action, request.item, request.item_type, request.slot), (3, item, el_remedio, 9),
            "as the client's request after a Mag Barrier throw");
        assert!(input::relay(build, &body, LOCAL_PLAYER, None, 100, &mut None, input::RelayOrigin::sender([0.; 3])).unwrap().is_some());
    }

    #[test]
    fn a_bots_quick_deploy_matches_a_players() {
        let build = crate::build::season3();
        let player = crate::wire::Message::parse(&fixture!("season3-biovida-draw-input")).unwrap();
        let player = &input::decode(build, &player.body, LOCAL_PLAYER, Some(input::Checkpoint { sequence: 2870, clock: 0 })).unwrap().weapon_actions[0];
        let record = Record { actions: vec![Action::QuickDeploy { sequence: 60, item: player.item, item_type: player.item_type, thrown: false }],
            ..hit_round(build) };
        let bot = &input::decode(build, &batch(build, &[record], &Inventory::default()), LOCAL_PLAYER, None).unwrap().weapon_actions[0];
        assert_eq!(bot.presentation, player.presentation);
    }

    #[test]
    fn bot_batches_relay_to_observers() {
        let build = crate::build::season3();
        let body = batch(build, &[hit_round(build)], &Inventory::default());
        let mut relayed = None;
        let out = input::relay(build, &body, LOCAL_PLAYER, None, 100, &mut relayed, input::RelayOrigin::sender([10., 0., 10.]))
            .unwrap().unwrap();
        assert_eq!(relayed, Some(12));
        assert!(out.play(&mut input::Playback::after(0)).is_some());
    }

    #[test]
    fn bot_throws_skill_starts_and_fire_switches_decode_as_client_requests() {
        let build = crate::build::season3();
        let throw = BotThrow {
            sequence: 7,
            item: Id { low: 0x105, high: 0x0000_0001_0000_0000 },
            object_ids: [Id { low: 1, high: 0xB070_0000_0000_0001 }, Id { low: 2, high: 0xB070_0000_0000_0001 }],
            origin: [1., 1.5, 2.],
            direction: [0., 0., 1.],
            landing: [1., 0., 12.],
            landing_rotation: [-1., 0.2, 0.3],
            normal: [0., 1., 0.],
            started_at: 2000,
            fuse_ms: 2500,
            flight_ms: 600,
            variant: 0,
            counter: 1,
        };
        let rec = Record { sequence: 1, clock: 1000, stick: [0; 4], heading: 0., pitch: 0, offset: [0.; 3],
            state: 2, actions: vec![Action::Throw(throw)] };
        let body = batch(build, &[rec], &Inventory::default());
        let decoded = input::decode(build, &body, LOCAL_PLAYER, None).unwrap();
        assert_eq!(decoded.throws.len(), 1);
        let parsed = &decoded.throws[0];
        assert_eq!((parsed.echo.sequence, parsed.fuse_ms, parsed.end.elapsed_ms, parsed.end.position), (7, 2500, 600, [1., 0., 12.]));
        assert_eq!(parsed.landing_rotation, [-1., 0.2, 0.3]);
        let mut relayed = None;
        assert!(input::relay(build, &body, LOCAL_PLAYER, None, 100, &mut relayed, input::RelayOrigin::sender([0.; 3])).unwrap().is_some());

        let s0 = Id { low: 11, high: 22 };
        let s1 = Id { low: 33, high: 44 };
        let inst = Id { low: 55, high: 0xB070_0000_0000_0001 };
        let start_body = skill_start([s0, s1, s1], inst, 3);
        let start = crate::game::skills::StartRequest::parse(&start_body, LOCAL_PLAYER).unwrap();
        assert_eq!((start.scripts, start.instance, start.flags, start.reused_instance), ([s0, s1, s1], inst, 3, false));

        let fire_body = continuous_fire(s0, true, [0., 0., 1.]);
        let fire = crate::game::skills::fire::FireRequest::parse(&fire_body, LOCAL_PLAYER, build.codec).unwrap();
        assert_eq!((fire.weapon, fire.firing, fire.direction), (s0, true, Some([0., 0., 1.])));
    }

    #[test]
    fn a_dead_match_players_weapon_throw_is_relayed_once_per_life() {
        use crate::game::{gameplay::Gameplay, remote_player::Shown};
        use crate::wire::{FrameReader, IdTable, Message};
        let build = crate::build::season3();
        let plan = crate::game::match_world::test_plan(build, 1, 0, 0, 2);
        let mut game = Gameplay::for_match(plan, std::collections::HashMap::new());
        game.player.phase = crate::game::player::Phase::Playing;
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        game.player.inventory.grant(build, LOCAL_PLAYER, &crate::content::get().loadouts[0], &mut ids).unwrap();
        let held = game.player.inventory.held_weapon().unwrap();
        let weapon = held.item;
        let variant = crate::content::get().drop_variant(held.item_type).expect("loadout weapon drop variant");
        let wrong_variant = variant ^ 3;
        let feet = game.player.position.position;
        let hands = [feet[0], feet[1] + 1.5, feet[2]];
        let input = |game: &Gameplay, sequence: u32, item: Id, origin: [f32; 3], variant: u8| {
            let client = |low| Id { low, high: 0xB070_0000_0000_0001 };
            let throw = BotThrow { sequence, item, object_ids: [client(u64::from(sequence)), client(u64::from(sequence) + 100)], origin, direction: [0., -1., 0.],
                landing: feet, landing_rotation: [0.; 3], normal: [0., 1., 0.], started_at: 2000, fuse_ms: -1, flight_ms: 390, variant,
                counter: sequence as u8 };
            batch(build, &[Record { sequence: sequence as i32, clock: 1000 + u64::from(sequence), stick: [0; 4], heading: 0., pitch: 0,
                offset: [0.; 3], state: 2, actions: vec![Action::Throw(throw)] }], &game.player.inventory)
        };
        let confirmed = |reply: Option<Vec<u8>>| {
            let mut reader = FrameReader::default();
            reader.push(&reply.unwrap_or_default());
            let mut found = false;
            while let Some(frame) = reader.next_frame().unwrap() {
                found |= Message::parse(&frame).unwrap().opcode == build.events.throw_confirmation;
            }
            found
        };

        let body = input(&game, 1, weapon, hands, variant);
        assert!(!confirmed(game.on_input(build, &body, &mut ids, 100).unwrap()));
        assert!(game.take_weapon_drop().is_none(), "a living soldier keeps their weapon");

        game.player.take_damage(build, 10_000., 200);
        let body = input(&game, 2, weapon, [feet[0] + 20., feet[1], feet[2]], variant);
        game.on_input(build, &body, &mut ids, 300).unwrap();
        assert!(game.take_weapon_drop().is_none(), "dropped far from the body");
        let body = input(&game, 3, Id { low: 0x9999, high: weapon.high }, hands, variant);
        game.on_input(build, &body, &mut ids, 400).unwrap();
        assert!(game.take_weapon_drop().is_none(), "not a loadout weapon");
        let body = input(&game, 4, weapon, hands, wrong_variant);
        assert!(!confirmed(game.on_input(build, &body, &mut ids, 450).unwrap()));
        assert!(game.take_weapon_drop().is_none(), "wrong throwable variant must not be relayed");

        let body = input(&game, 5, weapon, hands, variant);
        assert!(confirmed(game.on_input(build, &body, &mut ids, 500).unwrap()));
        assert_eq!(game.take_weapon_drop().expect("the dying soldier's weapon drops").position, feet);
        assert_eq!(game.player.abilities.take_shown().iter().filter(|shown| matches!(shown, Shown::Thrown { .. })).count(), 1);
        let body = input(&game, 6, weapon, hands, variant);
        game.on_input(build, &body, &mut ids, 600).unwrap();
        assert!(game.take_weapon_drop().is_none(), "one drop per life");
    }
}
