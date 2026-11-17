//! Native impact graphs of grenades and thrown abilities. Flight is client-predicted; the
//! blast damage of a ground grenade is resolved by the world when its fuse ends.

use super::{Argument, StartRequest};
use crate::build::Build;
use crate::content::{AreaHeal, Detonation, GrenadeEffect, Mine, ThrownImpact, ThrownScript};
use crate::game::actions::{ThrowRequest, TrajectoryEnd};
use crate::wire::{Id, IdTable};

/// What the server tells a mine's graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MineEvent {
    /// The graph's fallback timer waits for the server every second; an unanswered wait ends the graph.
    Poll,
    Triggered,
    /// The graph removes the mine of a dead owner.
    OwnerDied,
    /// The owner picked the mine up: the networked `PickedUp` leads the other views to the same removal wait.
    PickedUp,
}

/// A sticky grenade that hit a soldier in flight (the thrower's impact input). Its graph attaches to the soldier
/// its deploy info names (`HitEntity`) and explodes on them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stuck {
    /// The soldier as the receiving client's world names it; the thrower's report until the world resolves it.
    pub entity: Id,
    pub body_part: Id,
    pub position: [f32; 3],
    pub flight_ms: u64,
    /// The victim's connection and position once the world accepted the hit.
    pub victim: Option<(usize, [f32; 3])>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Grenade {
    pub origin: [f32; 3],
    pub direction: [f32; 3],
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
    /// What a ground grenade does when it goes off.
    pub effect: GrenadeEffect,
    /// What the graph applies around its user while it runs.
    pub area_heal: Option<AreaHeal>,
    pub self_status: Option<crate::content::SelfStatus>,
    pub cooldown_ms: u64,
    pub pulse: Option<crate::content::Pulse>,
    pub firebomb: Option<crate::content::Firebomb>,
    /// Sticks to a soldier it hits in flight (detonation `fuse-after-impact`).
    pub sticks: bool,
    pub stuck: Option<Stuck>,
    /// The connection whose shot destroyed this mine; the blast is theirs.
    pub shot_by: Option<usize>,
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
        let (flight_left, remaining) = match grenade.detonation {
            Detonation::Fuse => (end.elapsed_ms.min(request.fuse_ms).saturating_sub(elapsed).max(0) as u64,
                request.fuse_ms.saturating_sub(elapsed).max(0) as u64),
            Detonation::Impact => { let landing = end.elapsed_ms.saturating_sub(elapsed).max(0) as u64; (landing, landing) }
            Detonation::FuseAfterImpact => {
                let landing = end.elapsed_ms.saturating_sub(elapsed).max(0) as u64;
                (landing, landing + request.fuse_ms as u64)
            }
            Detonation::Triggered => (end.elapsed_ms.saturating_sub(elapsed).max(0) as u64, u64::MAX - server_clock),
        };
        Self { origin: request.origin, direction: request.direction, handover_at: server_clock + flight_left, explode_at: server_clock + remaining,
            end, counter: request.counter, overcooked, script: grenade.impact_script, equip: Id::NULL, weapon, object_kind: Some(grenade.ground_object), effect: grenade.effect, area_heal: None, self_status: None, cooldown_ms: 0, pulse: None, firebomb: None,
            sticks: grenade.detonation == Detonation::FuseAfterImpact, stuck: None, shot_by: None }
    }

    /// Syntax alone does not authorize a use: the caller also checks the granted item, cooldown,
    /// sequence and fresh projectile IDs.
    pub fn matches_ability(request: &ThrowRequest, thrown: &ThrownScript) -> bool {
        (request.object_ids[0] != Id::NULL) == thrown.direct_damage.is_some() && request.fuse_ms == -1
            && request.variant == 0 && (0..=thrown.max_flight_ms).contains(&request.end.elapsed_ms)
    }

    pub fn ability(request: &ThrowRequest, thrown: ThrownScript, weapon: Id, input_clock: i64, server_clock: u64) -> Self {
        let elapsed = input_clock.saturating_sub(request.input_clock).max(0);
        let handover_at = server_clock + request.end.elapsed_ms.saturating_sub(elapsed).max(0) as u64;
        Self { origin: request.origin, direction: request.direction, handover_at, explode_at: handover_at + thrown.duration_ms, end: request.end, counter: request.counter,
            overcooked: false, script: thrown.impact_script, equip: thrown.equip_script, weapon, object_kind: None, effect: GrenadeEffect::Blast, area_heal: thrown.area_heal, self_status: thrown.self_status, cooldown_ms: thrown.cooldown_ms, pulse: thrown.pulse, firebomb: thrown.firebomb, sticks: false, stuck: None, shot_by: None }
    }

    pub fn position(self) -> [f32; 3] { self.end.position }

    pub fn launch_at(self) -> u64 { self.handover_at.saturating_sub(self.end.elapsed_ms as u64) }

    pub fn direct_damage(self) -> Option<crate::content::DirectDamage> {
        let crate::content::Mechanic::ThrownScript(thrown) = crate::content::get().ability(self.weapon)?.mechanic? else { return None; };
        thrown.direct_damage
    }

    pub fn area_damage(self) -> Option<(crate::content::AreaDamage, Option<i32>)> {
        let crate::content::Mechanic::ThrownScript(thrown) = crate::content::get().ability(self.weapon)?.mechanic? else { return None; };
        Some((thrown.area_damage?, thrown.impact_wait))
    }

    /// The world accepted the hit on `victim`: the grenade attaches where it hit, now, and its fuse starts there.
    pub fn stick(&mut self, victim: usize, victim_position: [f32; 3], now: u64) {
        let stuck = self.stuck.as_mut().expect("a reported hit");
        stuck.victim = Some((victim, victim_position));
        let fuse = self.explode_at - self.handover_at;
        self.end.position = stuck.position;
        self.handover_at = now;
        self.explode_at = now + fuse;
    }

    /// Waits for the world to accept or refuse a reported hit before the impact graph starts.
    pub fn hit_pending(self) -> bool { self.stuck.is_some_and(|stuck| stuck.victim.is_none()) }

    /// A mine that has not gone off, flying or on the ground.
    pub fn waiting_mine(self) -> bool {
        matches!(self.effect, GrenadeEffect::Mine(_)) && self.explode_at == u64::MAX
    }

    pub fn waiting_c4(self) -> bool {
        matches!(self.effect, GrenadeEffect::C4(_)) && self.explode_at == u64::MAX
    }

    /// A mine on the ground whose graph checks for hostile soldiers and that has not gone off.
    pub fn armed_mine(self, now: u64) -> Option<Mine> {
        let GrenadeEffect::Mine(mine) = self.effect else { return None };
        (self.waiting_mine() && now >= self.handover_at + mine.arm_ms).then_some(mine)
    }

    /// Sets off a mine: the graph hops it up and explodes it when the server confirms the trigger.
    pub fn trigger(&mut self, now: u64) {
        let GrenadeEffect::Mine(mine) = self.effect else { panic!("only a mine triggers") };
        self.explode_at = now + mine.hop_ms;
    }

    /// A shot sets the mine off like its trigger does; the blast is the shooter's.
    pub fn shoot(&mut self, by: usize, now: u64) {
        self.shot_by = Some(by);
        self.trigger(now);
    }

    /// The server's part of a mine graph. Answers may arrive before the graph reaches its wait.
    pub fn mine_message(&self, event: MineEvent, actor: Id, instance: Id, ids: &IdTable, build: &Build) -> Vec<u8> {
        use crate::game::events::wait_for_source;
        let GrenadeEffect::Mine(mine) = self.effect else { return Vec::new() };
        match event {
            MineEvent::Poll => wait_for_source(build, actor, instance, mine.poll_node, ids),
            MineEvent::Triggered => {
                let mut frames = super::sync_bool(build, actor, instance, mine.trigger_variable, true, ids);
                for node in mine.server_nodes { frames.extend(wait_for_source(build, actor, instance, node, ids)); }
                frames
            }
            MineEvent::OwnerDied => wait_for_source(build, actor, instance, mine.owner_death_node, ids),
            MineEvent::PickedUp => {
                let mut frames = super::sync_bool(build, actor, instance, mine.pickup.variable, true, ids);
                frames.extend(wait_for_source(build, actor, instance, mine.owner_death_node, ids));
                frames
            }
        }
    }

    /// Where the blast is centred; a mine explodes at the top of its hop.
    pub fn blast_origin(self) -> [f32; 3] {
        let [x, y, z] = self.end.position;
        match self.effect { GrenadeEffect::Mine(mine) => [x, y + mine.hop_height, z], _ => [x, y + 0.1, z] }
    }
    /// The throw counter the graph's deploy info names this grenade by.
    pub fn throw_id(self) -> u8 { self.counter }
    pub fn weapon(self) -> Id { self.weapon }

    pub fn world_object(self, object: Id, source: Id) -> crate::game::object_state::WorldSkillObject {
        crate::game::object_state::WorldSkillObject { object, source, owner: super::super::world::LOCAL_PLAYER,
            kind: self.object_kind.expect("an impact graph with a ground object"), position: self.end.position, rotation: [0.; 3] }
    }

    /// The impact graph keeps its own ground grenade until this remaining fuse expires.
    pub fn message(&self, actor: Id, instance: Id, server_clock: u64, ids: &IdTable, build: &Build) -> Vec<u8> {
        // A mine that waits for its trigger has no fuse.
        let remaining = if self.explode_at == u64::MAX { 0 } else { self.explode_at.saturating_sub(server_clock) };
        let timed_out = remaining == 0 && self.explode_at != u64::MAX;
        let overcooked = self.overcooked;
        let [x, y, z] = self.end.position;
        let [dx, dy, dz] = self.end.direction;
        let [nx, ny, nz] = self.end.normal;
        let (part, entity, [hx, hy, hz]) = self.stuck.and_then(|stuck| Some((stuck.body_part, stuck.entity, stuck.victim?.1)))
            .unwrap_or((Id::NULL, Id::NULL, [0.; 3]));
        let text = format!(
            "{{ BodyPartUID = #{}, HitEntity = #{}, \
            HitEntityTransform = {{ 1 0 0 {hx}, 0 1 0 {hy}, 0 0 1 {hz}, 0 0 0 1, }}, \
            HitSurfaceNormal = {nx} {ny} {nz}, ThrowId = {}, TimeLeftMS = {remaining}, \
            TrajectoryDirectionOnEnd = {dx} {dy} {dz}, \
            Transform = {{ 1 0 0 {x}, 0 1 0 {y}, 0 0 1 {z}, 0 0 0 1, }}, Type = \"Ballistic\", \
            WeaponItemTypeUID = #{}, myDeploymentTimestamp = l0, \
            myFireEventIndex = 0, myInitialOrientation = 0 0 0, myOvercooked = {overcooked}, myTimedOut = {timed_out}, }}",
            part.to_guid(), entity.to_guid(), self.counter, self.weapon.to_guid());
        let mut frames = StartRequest { actor, scripts: [self.script, self.equip, self.equip], instance,
            arguments: vec![Argument { type_name: "SkillScriptDeployInfoDataType".to_owned(), text }],
            flags: 0, reused_instance: false }.message(ids, build);
        if let GrenadeEffect::C4(c4) = self.effect {
            frames.extend(crate::game::events::source_result(build, actor, instance, c4.start_node,
                Some(self.explode_at != u64::MAX), ids));
        }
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

    fn gadget(guid: &str) -> crate::content::ThrownImpact {
        let Some(crate::content::Mechanic::ThrownImpact(grenade)) = crate::content::get().ability(Id::from_guid(guid).unwrap()).unwrap().mechanic
            else { panic!("a thrown-impact gadget") };
        grenade
    }

    #[test]
    fn landing_and_after_landing_gadgets_time_their_detonation_from_the_flight() {
        let frame = Message::parse(&fixture!("season3-frag-throw-input")).unwrap();
        let request = input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        assert_eq!(request.end.elapsed_ms, 1228);
        let emp = gadget("5C421F5C5FCDF5060002D8869C565466");
        let thrown = crate::game::actions::ThrowRequest { fuse_ms: -1, ..request.clone() };
        assert!(thrown.matches_grenade(&emp) && !request.matches_grenade(&emp));
        let pulse = Grenade::accepted(&thrown, emp, FRAG, request.input_clock, 1000);
        assert_eq!((pulse.handover_at, pulse.explode_at), (2228, 2228));
        assert!(matches!(pulse.effect, GrenadeEffect::Emp { radius, .. } if radius == 10.));
        let sticky = gadget("5C421F5C5FCDF9F80002D8BA5BA75C52");
        let stuck = Grenade::accepted(&crate::game::actions::ThrowRequest { fuse_ms: 2000, ..request.clone() }, sticky, FRAG, request.input_clock, 1000);
        assert_eq!((stuck.handover_at, stuck.explode_at), (2228, 4228));
        assert_eq!(stuck.effect, GrenadeEffect::Blast);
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
        let frag = Grenade { origin: [0.; 3], direction: [0., 0., 1.], handover_at: 500, explode_at: 1000, counter: 3, overcooked: false,
            script: items::grenade().impact_script, equip: Id::NULL, weapon: FRAG, object_kind: Some(items::grenade().ground_object), effect: GrenadeEffect::Blast, area_heal: None, self_status: None, cooldown_ms: 0, pulse: None, firebomb: None, sticks: false, stuck: None, shot_by: None,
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
    fn a_sticky_that_hit_a_soldier_starts_its_fuse_there_and_names_them() {
        let victim = Id { low: 0x3_0000_0000, high: 0x1_0000_0000 };
        let part = Id { low: 0x84B8_EF74_504F_4CAB, high: 0x0000_0005_05B1_3C96 };
        let mut sticky = Grenade { origin: [0.; 3], direction: [0., 0., 1.], handover_at: 600, explode_at: 2600, counter: 1, overcooked: false,
            script: items::grenade().impact_script, equip: Id::NULL, weapon: FRAG, object_kind: Some(items::grenade().ground_object), effect: GrenadeEffect::Blast, area_heal: None, self_status: None, cooldown_ms: 0, pulse: None, firebomb: None, sticks: true, shot_by: None,
            stuck: Some(Stuck { entity: victim, body_part: part, position: [4., 5., 6.], flight_ms: 0, victim: None }),
            end: TrajectoryEnd { position: [9., 2., 3.], direction: [0., 0., 1.], normal: [0., 1., 0.], elapsed_ms: 600 } };
        assert!(sticky.hit_pending());
        sticky.stick(7, [4., 4., 6.], 300);
        assert!(!sticky.hit_pending());
        assert_eq!((sticky.handover_at, sticky.explode_at, sticky.position()), (300, 2300, [4., 5., 6.]));
        let instance = Id { low: 0x200, high: 0x100000000 };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, sticky.script, instance]);
        let text = String::from_utf8_lossy(&sticky.message(LOCAL_PLAYER, instance, 300, &ids, season3())).into_owned();
        assert!(text.contains(&format!("BodyPartUID = #{}, HitEntity = #{}", part.to_guid(), victim.to_guid())));
        assert!(text.contains("HitEntityTransform = { 1 0 0 4, 0 1 0 4, 0 0 1 6, 0 0 0 1, }"));
        assert!(text.contains("TimeLeftMS = 2000,"));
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
