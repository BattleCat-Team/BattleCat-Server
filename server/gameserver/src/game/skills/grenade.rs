//! Native impact graphs of grenades and thrown abilities. Flight is client-predicted; blast
//! damage is not simulated.

use super::{Argument, StartRequest};
use crate::build::Build;
use crate::content::{AreaHeal, ThrownImpact, ThrownScript};
use crate::game::actions::{ThrowRequest, TrajectoryEnd};
use crate::wire::{Id, IdTable};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Grenade {
    pub handover_at: u64,
    pub explode_at: u64,
    end: TrajectoryEnd,
    counter: u8,
    overcooked: bool,
    /// The native impact graph and, for abilities, its HUD resource.
    pub script: Id,
    pub equip: Id,
    weapon: Id,
    /// What the graph keeps on the ground until its fuse ends.
    pub object_kind: Option<crate::content::PredictedObject>,
    /// What the graph applies around its user while it runs.
    pub area_heal: Option<AreaHeal>,
    pub self_status: Option<crate::content::SelfStatus>,
    pub cooldown_ms: u64,
    pub pulse: Option<crate::content::Pulse>,
    pub firebomb: Option<crate::content::Firebomb>,
}

impl Grenade {
    /// Called only after ownership, supported type, fuse, sequence and ammo checks.
    pub fn accepted(request: &ThrowRequest, grenade: ThrownImpact, weapon: Id, input_clock: i64, server_clock: u64) -> Self {
        let overcooked = request.fuse_ms == 0;
        // An overcooked request still carries a predicted flight, but never leaves the hand.
        let end = if overcooked {
            TrajectoryEnd { position: request.origin, direction: request.direction, normal: [0., 1., 0.], elapsed_ms: 0 }
        } else { request.end };
        let elapsed = input_clock.saturating_sub(request.input_clock).max(0);
        let remaining = request.fuse_ms.saturating_sub(elapsed).max(0) as u64;
        let flight_left = end.elapsed_ms.min(request.fuse_ms).saturating_sub(elapsed).max(0) as u64;
        Self { handover_at: server_clock + flight_left, explode_at: server_clock + remaining,
            end, counter: request.counter, overcooked, script: grenade.impact_script, equip: Id::NULL, weapon, object_kind: Some(grenade.ground_object), area_heal: None, self_status: None, cooldown_ms: 0, pulse: None, firebomb: None }
    }

    /// Syntax alone does not authorize a use: the caller also checks the granted item, cooldown,
    /// sequence and fresh projectile IDs.
    pub fn matches_ability(request: &ThrowRequest, thrown: &ThrownScript) -> bool {
        request.object_ids[0] == Id::NULL && request.fuse_ms == -1
            && request.variant == 0 && (0..=thrown.max_flight_ms).contains(&request.end.elapsed_ms)
    }

    pub fn ability(request: &ThrowRequest, thrown: ThrownScript, weapon: Id, input_clock: i64, server_clock: u64) -> Self {
        let elapsed = input_clock.saturating_sub(request.input_clock).max(0);
        let handover_at = server_clock + request.end.elapsed_ms.saturating_sub(elapsed).max(0) as u64;
        Self { handover_at, explode_at: handover_at + thrown.duration_ms, end: request.end, counter: request.counter,
            overcooked: false, script: thrown.impact_script, equip: thrown.equip_script, weapon, object_kind: None, area_heal: thrown.area_heal, self_status: thrown.self_status, cooldown_ms: thrown.cooldown_ms, pulse: thrown.pulse, firebomb: thrown.firebomb }
    }

    pub fn position(self) -> [f32; 3] { self.end.position }
    pub fn weapon(self) -> Id { self.weapon }

    pub fn world_object(self, object: Id, source: Id) -> crate::game::object_state::WorldSkillObject {
        crate::game::object_state::WorldSkillObject { object, source, owner: super::super::world::LOCAL_PLAYER,
            kind: self.object_kind.expect("an impact graph with a ground object"), position: self.end.position, rotation: [0.; 3] }
    }

    /// The impact graph keeps its own ground grenade until this remaining fuse expires.
    pub fn message(&self, actor: Id, instance: Id, server_clock: u64, ids: &IdTable, build: &Build) -> Vec<u8> {
        let remaining = self.explode_at.saturating_sub(server_clock);
        let timed_out = remaining == 0;
        let overcooked = self.overcooked;
        let [x, y, z] = self.end.position;
        let [dx, dy, dz] = self.end.direction;
        let [nx, ny, nz] = self.end.normal;
        let text = format!(
            "{{ BodyPartUID = #00000000000000000000000000000000, HitEntity = #00000000000000000000000000000000, \
            HitEntityTransform = {{ 1 0 0 0, 0 1 0 0, 0 0 1 0, 0 0 0 1, }}, \
            HitSurfaceNormal = {nx} {ny} {nz}, ThrowId = {}, TimeLeftMS = {remaining}, \
            TrajectoryDirectionOnEnd = {dx} {dy} {dz}, \
            Transform = {{ 1 0 0 {x}, 0 1 0 {y}, 0 0 1 {z}, 0 0 0 1, }}, Type = \"Ballistic\", \
            WeaponItemTypeUID = #{}, myDeploymentTimestamp = l0, \
            myFireEventIndex = 0, myInitialOrientation = 0 0 0, myOvercooked = {overcooked}, myTimedOut = {timed_out}, }}",
            self.counter, self.weapon.to_guid());
        let mut frames = StartRequest { actor, scripts: [self.script, self.equip, self.equip], instance,
            arguments: vec![Argument { type_name: "SkillScriptDeployInfoDataType".to_owned(), text }],
            flags: 0, reused_instance: false }.message(ids, build);
        if let Some(pulse) = self.pulse {
            let variables = pulse.variables;
            frames.extend(super::sync_floats(build, actor, instance, &[
                (variables.duration, (self.explode_at - self.handover_at) as f32 / 1000.),
                (variables.range, pulse.radius),
                (variables.cooldown, self.cooldown_ms as f32 / 1000.),
                (variables.interval, pulse.interval_ms as f32 / 1000.),
            ], ids));
        }
        frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{season2, season3};
    use crate::content::items::{self, FRAG};
    use crate::game::{input, world::LOCAL_PLAYER};
    use crate::wire::Message;

    #[test]
    fn captured_season2_throws_use_the_same_relative_fuse() {
        for captured in [fixture!("season2-frag-throw-input"), fixture!("season2-frag-throw-retransmit-input")] {
            let frame = Message::parse(&captured).unwrap();
            let batch = input::decode(season2(), &frame.body, LOCAL_PLAYER, None).unwrap();
            let request = &batch.throws[0];
            assert_eq!(request.item, Id { low: 0x10a, high: 0x100000000 });
            assert!(request.matches_grenade(&items::grenade()));
            assert_eq!((request.input_clock, request.started_at, request.fuse_ms, request.end.elapsed_ms, request.counter),
                (102_865, 432_283, 3494, 901, 3));
            let frag = Grenade::accepted(request, items::grenade(), FRAG, request.input_clock + 100, 1000);
            assert_eq!((frag.handover_at, frag.explode_at), (1801, 4394));
            let held = Grenade::accepted(&crate::game::actions::ThrowRequest { fuse_ms: 0, ..request.clone() }, items::grenade(), FRAG, request.input_clock, 1000);
            assert_eq!((held.handover_at, held.explode_at), (1000, 1000));
            assert_eq!(held.end.position, request.origin);
            assert!(held.overcooked);
        }
    }

    #[test]
    fn a_captured_ability_throw_hands_over_to_its_impact_graph_with_the_hud_resource() {
        let frame = Message::parse(&fixture!("season3-biovida-throw-input")).unwrap();
        let batch = input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap();
        let (request, thrown) = (&batch.throws[0], items::thrown_script());
        assert!(Grenade::matches_ability(request, &thrown));
        assert!(!request.matches_grenade(&items::grenade()), "the ability has no fuse and no first object");
        assert!(!Grenade::matches_ability(&crate::game::actions::ThrowRequest { fuse_ms: 0, ..request.clone() }, &thrown));
        let boost = Grenade::ability(request, thrown, items::BIOVIDA_BOOST, request.input_clock, 1000);
        assert_eq!(boost.explode_at, boost.handover_at + thrown.duration_ms);
        assert_eq!(boost.object_kind, None);
        let instance = crate::wire::Id { low: 0x201, high: LOCAL_PLAYER.high };
        let mut ids = crate::wire::IdTable::default();
        ids.add(&[crate::wire::Id::NULL, LOCAL_PLAYER, thrown.impact_script, thrown.equip_script, instance]);
        let start = Message::parse(&boost.message(LOCAL_PLAYER, instance, 1000, &ids, season3())).unwrap();
        // Original start header: actor, impact graph, HUD source, instance, parent resource.
        assert_eq!(&start.body[..5], &[1, 2, 3, 4, 3]);
    }

    #[test]
    fn intel_confirms_the_network_variables_that_otherwise_roll_back_after_five_seconds() {
        let frame = Message::parse(&fixture!("season3-biovida-throw-input")).unwrap();
        let batch = input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap();
        let item = Id::from_guid("2736EF8C61C252530003009F21A099C2").unwrap();
        let Some(crate::content::Mechanic::ThrownScript(thrown)) = crate::content::get().ability(item).unwrap().mechanic
            else { panic!("Intel mechanic") };
        let grenade = Grenade::ability(&batch.throws[0], thrown, item, batch.throws[0].input_clock, 1000);
        let instance = Id { low: 0x201, high: LOCAL_PLAYER.high };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, thrown.impact_script, thrown.equip_script, instance]);
        let bytes = grenade.message(LOCAL_PLAYER, instance, 1000, &ids, season3());
        let mut frames = crate::wire::FrameReader::default();
        frames.push(&bytes);
        let start = frames.next_frame().unwrap().unwrap();
        assert_eq!(Message::parse(&start).unwrap().opcode, season3().events.skill_start);
        let variables = frames.next_frame().unwrap().unwrap();
        assert_eq!(variables, fixture!("season3-intel-graph-variables"));
        assert!(frames.next_frame().unwrap().is_none());

        let message = Message::parse(&variables).unwrap();
        let mut reader = crate::wire::Reader::new(&message.body);
        assert_eq!(reader.int().unwrap(), 1);
        assert_eq!(reader.uint().unwrap(), 1);
        assert_eq!(reader.uint().unwrap(), 4);
        assert_eq!(reader.int().unwrap(), 0);
        assert!(!reader.boolean().unwrap());
        assert_eq!(reader.uint().unwrap(), 4);
        for (index, value) in [(0, 14.9_f32), (2, 20.), (3, 40.), (4, 4.)] {
            assert_eq!(reader.int().unwrap(), index);
            assert_eq!(reader.string(5).unwrap(), "float");
            assert_eq!(reader.string(16).unwrap().parse::<f32>().unwrap(), value);
        }
        reader.finish().unwrap();
    }

    #[test]
    fn the_fuse_accounts_for_time_already_elapsed_and_never_waits_past_expiry() {
        let frame = Message::parse(&fixture!("season3-frag-throw-input")).unwrap();
        let request = input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        assert_eq!((request.started_at, request.input_clock, request.fuse_ms), (218365, 68677, 3497));
        assert_eq!(request.end.elapsed_ms, 1228);
        let frag = Grenade::accepted(&request, items::grenade(), FRAG, 68777, 1000);
        assert_eq!((frag.handover_at, frag.explode_at), (2128, 4397));
        let late_landing = Grenade::accepted(&request, items::grenade(), FRAG, 70177, 1000);
        assert_eq!((late_landing.handover_at, late_landing.explode_at), (1000, 2997));
        assert_eq!(Grenade::accepted(&request, items::grenade(), FRAG, 72312, 1000).explode_at, 1000);
        assert!(!Grenade::accepted(&request, items::grenade(), FRAG, 72312, 1000).overcooked,
            "a delayed normal throw is not an in-hand detonation");
        assert_eq!(Grenade::accepted(&request, items::grenade(), FRAG, 68676, 1000).explode_at, 4497);
        assert_eq!(request.end.position, [-744.53326, 25.035688, 306.0916]);
    }

    #[test]
    fn a_long_menu_wait_does_not_mix_projectile_and_input_clock_epochs() {
        let frame = Message::parse(&fixture!("season3-frag-throw-menu-epoch")).unwrap();
        let request = input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        assert_eq!((request.started_at, request.input_clock, request.fuse_ms, request.end.elapsed_ms),
            (1268027, 58005, 3496, 791));
        let frag = Grenade::accepted(&request, items::grenade(), FRAG, 58025, 1000);
        assert_eq!((frag.handover_at, frag.explode_at), (1771, 4476));
    }

    #[test]
    fn impact_effect_matches_the_original_encoder() {
        let frag = Grenade { handover_at: 500, explode_at: 1000, counter: 3, overcooked: false,
            script: items::grenade().impact_script, equip: Id::NULL, weapon: FRAG, object_kind: Some(items::grenade().ground_object), area_heal: None, self_status: None, cooldown_ms: 0, pulse: None, firebomb: None,
            end: TrajectoryEnd { position: [1., 2., 3.], direction: [0., 0., 1.], normal: [0., 1., 0.], elapsed_ms: 500 } };
        let instance = Id { low: 0x200, high: 0x100000000 };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, frag.script, instance]);
        assert_eq!(frag.message(LOCAL_PLAYER, instance, 1000, &ids, season3()), fixture!("season3-frag-explosion"));
        let event = Message::parse(&frag.message(LOCAL_PLAYER, instance, 1000, &ids, season2())).unwrap();
        assert_eq!(event.opcode, season2().events.skill_start);
        assert_eq!(event.body, Message::parse(&fixture!("season3-frag-explosion")).unwrap().body);
        let waiting = Grenade { explode_at: 3000, ..frag };
        assert_eq!(waiting.message(LOCAL_PLAYER, instance, 1000, &ids, season3()), fixture!("season3-frag-impact-pending"));
        assert_eq!(frag.message(LOCAL_PLAYER, instance, 2000, &ids, season3()), fixture!("season3-frag-explosion"));
        let overcooked = Grenade { overcooked: true, ..frag };
        assert_eq!(overcooked.message(LOCAL_PLAYER, instance, 1000, &ids, season3()), fixture!("season3-frag-overcooked-explosion"));
    }

    #[test]
    fn holding_past_the_fuse_explodes_at_the_hand_instead_of_the_predicted_landing() {
        let frame = Message::parse(&fixture!("season3-frag-held-input")).unwrap();
        let previous = input::Checkpoint { sequence: 13443, clock: 440489 };
        let batch = input::decode(season3(), &frame.body, LOCAL_PLAYER, Some(previous)).unwrap();
        let request = &batch.throws[0];
        assert_eq!((request.fuse_ms, request.counter, request.end.elapsed_ms), (0, 11, 1228));
        assert_eq!(request.origin, [-753.31683, 26.550247, 281.9841]);
        assert_eq!(request.origin, batch.impacts[0].position);
        assert_eq!(batch.impacts[0].started_at, batch.impacts[0].impact_at);
        assert_ne!(request.origin, request.end.position);
        let frag = Grenade::accepted(request, items::grenade(), FRAG, request.input_clock, 1000);
        assert_eq!((frag.handover_at, frag.explode_at), (1000, 1000));
        assert_eq!(frag.end.position, request.origin);
        assert_eq!(frag.end.direction, request.direction);
        assert!(frag.overcooked);
    }
}
