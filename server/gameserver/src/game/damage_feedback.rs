//! Native damage notifications feed the client's existing CombatFeedback HUD and audio;
//! death records feed the kill feed.

use crate::{build::{Build, Codec}, content::TargetPart, wire::{Id, IdTable, Reader, Writer}};

use super::team::{self, Team};

pub const COMBAT_SOURCE_INVALID: i32 = 0;
pub const COMBAT_SOURCE_SKILLSCRIPT: i32 = 1;
pub const COMBAT_SOURCE_WEAPON: i32 = 2;
pub const COMBAT_SOURCE_ENVIRONMENT: i32 = 3;
pub const COMBAT_SOURCE_MELEE: i32 = 4;

pub const DAMAGE_TYPE_PHYSICAL: i32 = 0;
pub const DAMAGE_TYPE_BURN: i32 = 3;
pub const DAMAGE_TYPE_FALL: i32 = 11;
pub const DAMAGE_TYPE_INVALID: i32 = 14;

/// Bit 6 of the packed hit-flag byte (`sub_7FF72D1C9480` -> `sub_7FF72C336500` -> `sub_7FF72C326F70`):
/// marks non-directional damage (such as burn ticks) so the HUD skips the directional damage indicator.
const HIT_FLAG_SUPPRESS_DIRECTION: u8 = 0x40;

pub struct Hit {
    pub source: Id,
    pub target: Id,
    pub weapon: Id,
    pub origin: [f32; 3],
    pub position: [f32; 3],
    pub part: TargetPart,
    pub damage: f32,
    pub health_lost: i32,
    pub killed: bool,
}

impl Hit {
    pub fn message(&self, build: &Build, ids: &mut IdTable) -> Vec<u8> {
        self.message_with_options(build, ids, self.combat_source(build), DAMAGE_TYPE_PHYSICAL, false)
    }

    /// The combat source of a hit that is neither melee nor a burn: a gun the client traces itself, or a skill.
    pub fn combat_source(&self, build: &Build) -> i32 {
        if build.combat.weapons.contains_key(&self.weapon) { COMBAT_SOURCE_WEAPON } else { COMBAT_SOURCE_SKILLSCRIPT }
    }

    /// Encodes hit feedback with an explicit combat source, damage type and directional-indicator suppression flag.
    pub fn message_with_options(&self, build: &Build, ids: &mut IdTable, combat_source: i32, damage_type: i32, suppress_direction: bool) -> Vec<u8> {
        let part = body_part(self.part);
        let mut frames = super::events::announce(build, ids, &[self.weapon, part]);
        let mut w = Writer::with_ids(ids);
        self.write_with(build.codec, &mut w, part, combat_source, damage_type, suppress_direction);
        frames.extend(w.into_message(build.events.damage_feedback));
        frames
    }

    #[cfg(test)]
    fn write(&self, codec: Codec, w: &mut Writer<'_>, part: Id, combat_source: i32) {
        self.write_with(codec, w, part, combat_source, DAMAGE_TYPE_PHYSICAL, false);
    }

    fn write_with(&self, codec: Codec, w: &mut Writer<'_>, part: Id, combat_source: i32, damage_type: i32, suppress_direction: bool) {
        w.id(self.source);
        for value in self.origin { w.float(value); }
        // Native packed hit flags: bit 1 is a hit, bits 3..5 hold the combat source, bit 6 suppresses the direction marker.
        // The client plays a gun's hit sound itself when its shot hits, and a second one here for a skill or melee
        // source (S3 `117c0b0`). It tells headshots by `part`.
        let flags = 2 | (combat_source as u8) << 3 | if suppress_direction { HIT_FLAG_SUPPRESS_DIRECTION } else { 0 };
        w.byte(flags);
        // S2's original serializer writes the first hit flag byte twice.
        if codec == Codec::Season2 { w.byte(flags); }
        w.id(self.weapon);
        for value in self.position { w.float(value); }
        w.id(part);
        w.id(Id::NULL);
        w.id(self.target);
        w.byte(if self.killed { match codec { Codec::Season2 => 32, Codec::Season3 => 4 } } else { 0 });
        // The client negates these damage amounts into health deltas itself.
        w.int(self.health_lost);
        w.uint(1);
        w.int(damage_type);
        w.int(0); // HEALTH_ONLY resource.
        w.float(self.damage);
        if codec == Codec::Season2 {
            w.id(Id::NULL);
            for _ in 0..3 { w.float(0.); }
        }
        w.float(0.);
        w.float(8.); // Original notification reset value.
        if codec == Codec::Season2 { w.boolean(false); }
    }
}

/// Damage to a skill object such as the Aegis dome (S3 event 149, serializer `2432940`), in the recipient's IDs. The
/// client's health component takes the damage off, and the object's graph hears it in its
/// `SkillScriptObjectOnDamageListenerNode`. [`Hit`] is for agents only: a skill object as its target crashes the client.
pub struct ObjectHit {
    pub attacker: Id,
    pub object: Id,
    pub weapon: Id,
    pub position: [f32; 3],
    pub damage: f32,
}

impl ObjectHit {
    /// Nothing in builds without the event.
    pub fn message(&self, build: &Build, ids: &mut IdTable) -> Vec<u8> {
        let Some(opcode) = build.events.object_damage else { return Vec::new() };
        let mut frames = super::events::announce(build, ids, &[self.attacker, self.object, self.weapon]);
        let mut w = Writer::with_ids(ids);
        self.write(&mut w);
        frames.extend(w.into_message(opcode));
        frames
    }

    fn write(&self, w: &mut Writer<'_>) {
        w.uint(1);
        w.id(self.attacker);
        w.id(self.object);
        w.id(self.weapon);
        for value in self.position { w.float(value); }
        w.uint(1);
        w.int(DAMAGE_TYPE_PHYSICAL);
        w.int(0); // HEALTH_ONLY resource.
        w.float(self.damage);
    }
}

/// A player's death (S2 event 31, S3 34). Agents and the weapon are in the recipient's IDs; the
/// weapon is its item type, which the client resolves in its item catalog.
pub struct Death<'a> {
    pub record: Id,
    pub attacker: Id,
    pub victim: Id,
    pub attacker_profile: &'a str,
    pub victim_profile: &'a str,
    pub attacker_team: Option<Team>,
    pub victim_team: Option<Team>,
    pub skill: Id,
    pub weapon: Id,
    pub position: [f32; 3],
    pub combat_source: i32,
    pub damage_type: i32,
    pub melee: bool,
    pub headshot: bool,
}

/// A victim's emoji reaction to their death. The S3 handler (17fc530 → 1b70df0) sets the emoji on
/// the kill feed entry with this record unless it already has one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reaction {
    pub emoji: Id,
    pub record: Id,
    pub victim: Id,
}

impl Reaction {
    /// The victim's request names its own agent with raw IDs.
    pub fn read(body: &[u8]) -> anyhow::Result<Self> {
        let mut r = Reader::new(body);
        let reaction = Self { emoji: r.raw_id()?, record: r.raw_id()?, victim: r.raw_id()? };
        r.finish()?;
        Ok(reaction)
    }

    pub fn message(&self, build: &Build, ids: &mut IdTable) -> Vec<u8> {
        let delimiter = build.events.kill_reaction.expect("reactions are read only where the build has them");
        let mut frames = super::events::announce(build, ids, &[self.emoji, self.record, self.victim]);
        let mut w = Writer::with_ids(ids);
        for id in [self.emoji, self.record, self.victim] { w.id(id); }
        frames.extend(w.into_message(delimiter));
        frames
    }
}

impl Death<'_> {
    pub fn message(&self, build: &Build, ids: &mut IdTable) -> Vec<u8> {
        let mut frames = super::events::announce(build, ids, &[self.record, self.attacker, self.victim, self.skill, self.weapon]);
        let mut w = Writer::with_ids(ids);
        self.write(build.codec, &mut w);
        frames.extend(w.into_message(build.events.death_info));
        frames
    }

    fn write(&self, codec: Codec, w: &mut Writer<'_>) {
        w.id(self.record);
        for profile in [self.attacker_profile, self.victim_profile] {
            w.byte(2); // Account identity as text.
            w.string(profile);
        }
        for value in self.position { w.float(value); }
        // Killfeed colors use the teams at death, independently of the agents' current teams.
        w.int(team::native(self.attacker_team));
        w.int(team::native(self.victim_team));
        w.id(self.attacker);
        w.id(self.victim);
        w.id(self.skill);
        w.id(self.weapon);
        if codec == Codec::Season3 { w.id(Id::NULL); } // Source object.
        w.uint(0); // Attachments.
        // S3's SOURCE_MELEE (+296) carries an extra byte; the death screen and kill feed name it. S2's
        // serializer (`1b21040`) has no such field.
        let source = if self.melee { COMBAT_SOURCE_MELEE } else { self.combat_source };
        w.int(source);
        if source == COMBAT_SOURCE_MELEE && codec == Codec::Season3 { w.byte(0); }
        w.int(self.damage_type);
        w.int(0);
        // S3 +312 marks the kill feed entry (`1804070`, flag bit 0) and the death screen's IsHeadshot (DeathInfo
        // +640). The two extra kill feed flags are clear.
        w.boolean(self.headshot);
        w.boolean(false);
        w.boolean(false);
        if codec == Codec::Season3 { w.uint(0); } // Assists.
    }
}

/// The victim's agent snapshot with zero health and the death-info group (mask 0x4), which makes the
/// recipient's client post its agent-killed event with the killer; skill scripts such as Revved Reload
/// listen to that event. Field order follows the native snapshot reader (`agent_state`).
pub struct KillSync {
    pub victim: Id,
    pub attacker: Id,
    pub weapon: Id,
    pub clock: i64,
    pub position: [f32; 3],
}

impl KillSync {
    pub fn message(&self, build: &Build, ids: &mut IdTable) -> Vec<u8> {
        let mut frames = super::events::announce(build, ids, &[self.victim, self.attacker, self.weapon]);
        let mut w = Writer::with_ids(ids);
        w.id(self.victim);
        w.byte(2);
        w.u64(0x14);
        w.i64(self.clock);
        // The slots' meanings are not all known; an ID in the wrong kind of slot resolves to nothing.
        for id in [self.attacker, self.attacker, self.attacker, self.weapon, self.weapon] { w.id(id); }
        w.boolean(false);
        w.int(0);
        w.int(0);
        w.id(self.weapon);
        w.id(self.weapon);
        for _ in 0..2 { for value in self.position { w.float(value); } }
        w.byte(0);
        w.int(0); // Health.
        w.int(0);
        frames.extend(w.into_message(build.events.health_snapshot));
        frames
    }
}

/// The body part a client reports for a character hit; None for other UIDs.
pub fn part_of(id: Id) -> Option<TargetPart> {
    use TargetPart::*;
    [Head, Body, Legs, UpperBody, MiddleBody, LowerBody, UpperArms, LowerArms, UpperLegs, LowerLegs,
        LeftFoot, RightFoot, LeftHand, RightHand, RightLeg].into_iter().find(|&part| body_part(part) == id)
}

pub(super) fn body_part(part: TargetPart) -> Id {
    match part {
        TargetPart::Head => Id { low: 0x84B8EF74504F4CAB, high: 0x00000002FC88BF3E },
        TargetPart::Body => Id { low: 0x84B8EF74504F4CAB, high: 0x0000000312743AFF },
        TargetPart::Legs => Id { low: 0x84B8EF74504F4CAB, high: 0x0000000656A3B7DC },
        TargetPart::UpperBody => Id { low: 0x4F12F96F5E5D4C6E, high: 0x000309333C05E887 },
        TargetPart::MiddleBody => Id { low: 0x4F12F96F5E5D4C6E, high: 0x000309340E9B0F55 },
        TargetPart::LowerBody => Id { low: 0x4F12F96F5E5D4C6E, high: 0x000309353697C83E },
        TargetPart::UpperArms => Id { low: 0x4F12F96F5E5D4C6E, high: 0x00030936C8BBB72E },
        TargetPart::LowerArms => Id { low: 0x4F12F96F5E5D4C6E, high: 0x00030937DBE93F6E },
        TargetPart::UpperLegs => Id { low: 0x4F12F96F5E5D4C6E, high: 0x000309380DDE62E1 },
        TargetPart::LowerLegs => Id { low: 0x4F12F96F5E5D4C6E, high: 0x0003093985808D5C },
        TargetPart::LeftFoot => Id { low: 0x61A7569650B62D56, high: 0x0000000AF062A6CA },
        TargetPart::RightFoot => Id { low: 0x61A7569650B62D56, high: 0x0000000B4AB75311 },
        TargetPart::LeftHand => Id { low: 0x84B8EF74504F4CAB, high: 0x000000042DCE494F },
        TargetPart::RightHand => Id { low: 0x84B8EF74504F4CAB, high: 0x0000000505B13C96 },
        TargetPart::RightLeg => Id { low: 0x84B8EF74504F4CAB, high: 0x0000000701873472 },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kill_snapshot_has_the_native_death_info_layout() {
        use crate::{build::{season2, season3}, game::world::LOCAL_PLAYER, wire::Message};
        let (victim, weapon) = (Id { low: 0x20001, ..LOCAL_PLAYER }, Id { low: 7, high: 9 });
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, victim, LOCAL_PLAYER, weapon]);
        let kill = KillSync { victim, attacker: LOCAL_PLAYER, weapon, clock: 52105, position: [1., 2., 3.] };
        let older = Message::parse(&kill.message(season2(), &mut ids)).unwrap();
        let message = Message::parse(&kill.message(season3(), &mut ids)).unwrap();
        assert_eq!((older.opcode, &older.body), (season2().events.health_snapshot, &message.body), "both native codecs read this body");
        assert_eq!(message.opcode, season3().events.health_snapshot);
        let index = |id| u64::from(ids.index(id).unwrap());
        let mut r = Reader::new(&message.body);
        assert_eq!(u64::from(r.uint().unwrap()), index(victim));
        assert_eq!((r.byte().unwrap(), r.u64().unwrap(), r.i64().unwrap()), (2, 0x14, 52105));
        let agents: Vec<_> = (0..5).map(|_| u64::from(r.uint().unwrap())).collect();
        assert_eq!(agents, [index(LOCAL_PLAYER), index(LOCAL_PLAYER), index(LOCAL_PLAYER), index(weapon), index(weapon)]);
        assert!(!r.boolean().unwrap());
        assert_eq!((r.int().unwrap(), r.int().unwrap()), (0, 0));
        assert_eq!((u64::from(r.uint().unwrap()), u64::from(r.uint().unwrap())), (index(weapon), index(weapon)));
        for _ in 0..2 { assert_eq!(r.finite_vec3().unwrap(), [1., 2., 3.]); }
        assert_eq!(r.byte().unwrap(), 0);
        assert_eq!((r.int().unwrap(), r.int().unwrap()), (0, 0));
        r.finish().unwrap();
    }

    #[test]
    fn a_captured_reaction_names_the_emoji_the_death_record_and_the_victim() {
        // Captured from a Season 3 victim reacting to death record 0x6_0000_003c.
        let frame = crate::wire::hex::decode("46dc03cee3d2cac4d9be01a0c2aa91d6c2bce5778080808010bc80808060808080801001").unwrap();
        let message = crate::wire::Message::parse(&frame).unwrap();
        let build = crate::build::season3();
        assert_eq!(Some(message.opcode), build.events.kill_reaction);
        let reaction = Reaction::read(&message.body).unwrap();
        let local = super::super::world::LOCAL_PLAYER;
        assert_eq!((reaction.record, reaction.victim), (Id { low: 0x6_0000_003c, ..local }, local));
        assert_ne!(reaction.emoji.high, local.high);
        let remote = Id { low: 0x30001, ..local };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, remote]);
        let mut frames = crate::wire::FrameReader::default();
        frames.push(&Reaction { victim: remote, ..reaction }.message(build, &mut ids));
        let sent = std::iter::from_fn(|| frames.next_frame().unwrap()).last().unwrap();
        let sent = crate::wire::Message::parse(&sent).unwrap();
        assert_eq!(sent.opcode, 476);
        let mut r = Reader::new(&sent.body);
        let index = |id| ids.index(id).unwrap();
        assert_eq!([r.uint().unwrap(), r.uint().unwrap(), r.uint().unwrap()], [index(reaction.emoji), index(reaction.record), index(remote)]);
        assert!(Reaction::read(&message.body[..message.body.len() - 1]).is_err());
    }

    #[test]
    fn object_damage_matches_the_original_encoder_and_decoder() {
        use crate::{build::{season2, season3}, game::world::LOCAL_PLAYER, wire::Message};
        let hit = ObjectHit { attacker: LOCAL_PLAYER, object: Id { low: 0x330, ..LOCAL_PLAYER },
            weapon: Id::from_guid("6ACD23B05EDFC45A000330FD32B42D10").unwrap(), position: [1., 2., 3.], damage: 18. };
        let mut w = Writer::default();
        hit.write(&mut w);
        assert_eq!(w.into_bytes(), fixture!("season3-object-damage-raw"));
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, hit.object, hit.weapon]);
        assert!(hit.message(season2(), &mut ids).is_empty());
        assert_eq!(Message::parse(&hit.message(season3(), &mut ids)).unwrap().opcode, 149);
    }

    #[test]
    fn accepted_head_hit_matches_the_original_encoder_decoder_and_validator() {
        let hit = Hit {
            source: super::super::world::LOCAL_PLAYER,
            target: Id { low: 0x10000, high: 0x100000000 },
            weapon: Id::from_guid("6ACD23B05EDFC45A000330FD32B42D10").unwrap(),
            origin: [-779.84, 26.55, 278.03], position: [-784.48, 26.65, 279.48],
            part: TargetPart::Head, damage: 29.4, health_lost: 29, killed: false,
        };
        for (codec, normal, killed) in [
            (Codec::Season2, fixture!("season2-target-damage-raw"), fixture!("season2-target-kill-raw")),
            (Codec::Season3, fixture!("season3-target-damage-raw"), fixture!("season3-target-kill-raw")),
        ] {
            let mut w = Writer::default();
            hit.write(codec, &mut w, body_part(hit.part), COMBAT_SOURCE_WEAPON);
            assert_eq!(w.into_bytes(), normal);
            let mut w = Writer::default();
            Hit { killed: true, ..hit }.write(codec, &mut w, body_part(hit.part), COMBAT_SOURCE_WEAPON);
            assert_eq!(w.into_bytes(), killed);
        }
    }

    #[test]
    fn a_hit_names_what_dealt_it_whatever_part_it_hits() {
        let gun = Id::from_guid("6ACD23B05EDFC45A000330FD32B42D10").unwrap();
        let firebomb = Id::from_guid("2736EF8C61FC79A20002BA8DDD6A19EA").unwrap();
        for build in crate::build::all() {
            for (weapon, expected) in [(gun, COMBAT_SOURCE_WEAPON), (firebomb, COMBAT_SOURCE_SKILLSCRIPT)] {
                for part in [TargetPart::Head, TargetPart::UpperBody, TargetPart::Body] {
                    let hit = Hit { source: super::super::world::LOCAL_PLAYER, target: Id { low: 0x10000, high: 0x100000000 }, weapon,
                        origin: [0.; 3], position: [1.; 3], part, damage: 20., health_lost: 20, killed: false };
                    let mut ids = IdTable::default();
                    ids.add(&[Id::NULL, hit.source, hit.target]);
                    let mut frames = crate::wire::FrameReader::default();
                    frames.push(&hit.message(build, &mut ids));
                    let body = std::iter::from_fn(|| frames.next_frame().unwrap()).map(|frame| crate::wire::Message::parse(&frame).unwrap())
                        .find(|message| message.opcode == build.events.damage_feedback).unwrap().body;
                    let mut r = Reader::new(&body);
                    r.uint().unwrap();
                    r.finite_vec3().unwrap();
                    assert_eq!(i32::from(r.byte().unwrap() >> 3 & 7), expected, "{} {part:?}", build.name);
                }
            }
        }
    }

    #[test]
    fn a_player_death_matches_the_original_decoders_and_validators() {
        let attacker = Id { low: 0x3_0001, high: 0x1_0000_0000 };
        let record = Id { low: 0x6_0010_0001, high: 0x1_0000_0000 };
        let weapon = Id::from_guid("6ACD23B05EDFC6A500033109DC46488C").unwrap();
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, super::super::world::LOCAL_PLAYER, record, attacker, weapon]);
        let death = Death { record, attacker, victim: super::super::world::LOCAL_PLAYER,
            attacker_profile: "12345678-1234-5678-9012-345678901234", victim_profile: "87654321-4321-8765-2109-876543210987",
            attacker_team: Some(Team::Bravo), victim_team: Some(Team::Alpha),
            skill: Id::NULL, weapon, position: [-779.84, 26.55, 278.03],
            combat_source: COMBAT_SOURCE_INVALID, damage_type: DAMAGE_TYPE_INVALID,
            melee: false, headshot: false };
        for (codec, original, alpha_kill) in [
            (Codec::Season2, fixture!("season2-player-death-raw"), fixture!("season2-player-death-alpha-raw")),
            (Codec::Season3, fixture!("season3-player-death-raw"), fixture!("season3-player-death-alpha-raw")),
        ] {
            for (attacker_team, victim_team, expected) in [
                (Team::Bravo, Team::Alpha, original),
                (Team::Alpha, Team::Bravo, alpha_kill),
            ] {
                let mut w = Writer::with_ids(&ids);
                Death { attacker_team: Some(attacker_team), victim_team: Some(victim_team), ..death }.write(codec, &mut w);
                assert_eq!(w.into_bytes(), expected);
            }
            let (mut plain, mut headshot) = (Writer::with_ids(&ids), Writer::with_ids(&ids));
            death.write(codec, &mut plain);
            Death { headshot: true, ..death }.write(codec, &mut headshot);
            // The three flags share one bit-packed byte, followed in S3 by the empty assist list.
            let mut expected = plain.into_bytes();
            let flags = expected.len() - if codec == Codec::Season3 { 2 } else { 1 };
            expected[flags] |= 1;
            assert_eq!(headshot.into_bytes(), expected, "the first flag marks the headshot");
            let mut melee = Writer::with_ids(&ids);
            Death { melee: true, ..death }.write(codec, &mut melee);
            let extra = usize::from(codec == Codec::Season3);
            assert_eq!(melee.into_bytes().len(), plain_length(&ids, codec, &death) + extra, "only S3 follows the melee source with a byte");
        }
    }

    fn plain_length(ids: &IdTable, codec: Codec, death: &Death) -> usize {
        let mut w = Writer::with_ids(ids);
        death.write(codec, &mut w);
        w.into_bytes().len()
    }

    #[test]
    fn burn_hit_sets_burn_damage_type_and_suppresses_direction_indicator() {
        let talent = Id::from_guid("271647AA61FB81410009788458411A87").unwrap();
        let hit = Hit {
            source: super::super::world::LOCAL_PLAYER,
            target: Id { low: 0x10000, high: 0x100000000 },
            weapon: talent,
            origin: [1.0, 2.0, 3.0],
            position: [4.0, 5.0, 6.0],
            part: TargetPart::Body,
            damage: 2.0,
            health_lost: 2,
            killed: false,
        };
        let part = body_part(TargetPart::Body);
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, hit.source, hit.target, talent, part]);
        for build in crate::build::all() {
            let mut w = Writer::with_ids(&ids);
            hit.write_with(build.codec, &mut w, part, COMBAT_SOURCE_SKILLSCRIPT, DAMAGE_TYPE_BURN, true);
            let bytes = w.into_bytes();
            let mut r = Reader::new(&bytes);
            assert_eq!(r.uint().unwrap(), ids.index(hit.source).unwrap());
            assert_eq!(r.finite_vec3().unwrap(), hit.origin);
            let flags = r.byte().unwrap();
            assert_eq!(flags & HIT_FLAG_SUPPRESS_DIRECTION, HIT_FLAG_SUPPRESS_DIRECTION, "bit 6 suppresses direction indicator");
            if build.codec == Codec::Season2 { assert_eq!(r.byte().unwrap(), flags); }
            assert_eq!(r.uint().unwrap(), ids.index(talent).unwrap());
            assert_eq!(r.finite_vec3().unwrap(), hit.position);
            assert_eq!(r.uint().unwrap(), ids.index(part).unwrap());
            assert_eq!(r.uint().unwrap(), ids.index(Id::NULL).unwrap());
            assert_eq!(r.uint().unwrap(), ids.index(hit.target).unwrap());
            assert_eq!(r.byte().unwrap(), 0);
            assert_eq!(r.int().unwrap(), 2);
            assert_eq!(r.uint().unwrap(), 1);
            assert_eq!(r.int().unwrap(), DAMAGE_TYPE_BURN);
            assert_eq!(r.int().unwrap(), 0);
        }
    }

    #[test]
    fn reported_character_body_parts_select_their_multiplier() {
        assert_eq!(part_of(body_part(TargetPart::LowerBody)), Some(TargetPart::LowerBody));
        assert_eq!(part_of(body_part(TargetPart::Head)), Some(TargetPart::Head));
        assert_eq!(part_of(Id { low: 0x8330_B4B2_5DCD_E55A, high: 0x0005_44AE_493D_0BD1 }), None, "a surface material is no body part");
    }
}

