//! Server-owned firing-range NPCs, collision tests, health and the original statistics HUD.

use std::collections::HashSet;

use crate::{build::{Build, CombatBonus, WeaponCombat}, content::{self, RangeHitbox, RangeTarget, Spawn, TargetPart}, wire::{Id, IdTable}};
use super::{actions::{ProjectileRay, WeaponAction}, damage_feedback, data_storage::{self, Item, Value}, events, npc::Npc, object_state, score_feedback};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Targets {
    targets: Vec<Target>,
    stats: Stats,
    /// Targets shot down since the last `take_kills`.
    kills: u32,
    /// Silhouettes shot down since the last `take_silhouettes_felled`.
    silhouettes_felled: u32,
    /// The challenge decides which silhouettes stand; the last one it chose.
    held: bool,
    chosen: Option<usize>,
}

#[derive(Debug, Clone, PartialEq)]
struct Target {
    prop: Id,
    entity: Id,
    definition: RangeTarget,
    hitboxes: Vec<RangeHitbox>,
    classic: bool,
    health_pending: bool,
    health: f32,
    reset_at: Option<u64>,
    first_hit: Option<u64>,
    bullets: i32,
}

#[derive(Debug, Clone, Default, PartialEq)]
struct Stats {
    shots: i32,
    hits: i32,
    last_damage: f32,
    ttk: f32,
    bullets_to_kill: i32,
    current: Id,
    reset_time: f32,
}

impl Targets {
    pub fn state(&self) -> serde_json::Value {
        serde_json::json!({
            "targets": self.targets.iter().map(|target| serde_json::json!({
                "entity": target.entity.to_guid(), "prop": target.prop.to_guid(), "health": target.health,
                "maxHealth": target.definition.max_health, "resetAt": target.reset_at,
            })).collect::<Vec<_>>(),
            "shots": self.stats.shots, "hits": self.stats.hits, "lastDamage": self.stats.last_damage,
            "timeToKill": self.stats.ttk, "bulletsToKill": self.stats.bullets_to_kill,
            "currentTarget": self.stats.current.to_guid(), "resetTime": self.stats.reset_time,
        })
    }

    /// Spawns the classic range and the challenge-range silhouettes; both stand from the start.
    pub fn initialize(&mut self, build: &Build, ids: &mut IdTable) -> Vec<u8> {
        let zone = &content::get().practice_zone;
        let classic = build.practice.range_targets.iter().enumerate().map(|(index, &prop)| {
            let definition = zone.range_targets[&prop];
            Target { prop, entity: Id { low: 0x10000 + index as u64, high: 0x100000000 }, definition,
                hitboxes: zone.range_hitboxes.clone(), classic: true, health_pending: true,
                health: definition.max_health as f32, reset_at: None, first_hit: None, bullets: 0 }
        });
        let silhouettes = zone.challenge_targets.iter().enumerate().map(|(index, entry)| {
            let definition = entry.definition;
            Target { prop: entry.prop, entity: Id { low: 0x11000 + index as u64, high: 0x100000000 }, definition,
                hitboxes: zone.silhouette_hitboxes[&definition.npc].clone(), classic: false, health_pending: true,
                health: definition.max_health as f32, reset_at: None, first_hit: None, bullets: 0 }
        });
        self.targets = classic.chain(silhouettes).collect();
        self.stats = Stats::default();
        (self.held, self.chosen, self.silhouettes_felled) = (false, None, 0);
        let mut frames = events::announce(build, ids, &build.practice.range_targets);
        for target in &self.targets {
            frames.extend(events::announce(build, ids, &[target.entity, target.definition.npc, target.definition.faction, target.prop]));
            frames.extend(Npc { entity: target.entity, template: target.definition.npc, spawn: target.definition.spawn,
                owner: Id::NULL, instance: Id::NULL }.create(build, ids));
            frames.extend(events::faction_snapshot(build, target.entity, target.definition.faction, ids));
        }
        frames.extend(object_state::prop_inputs(build, &build.practice.range_targets,
            &[(102, true), (103, true), (104, true)], ids));
        let silhouettes: Vec<Id> = self.targets.iter().filter(|target| !target.classic).map(|target| target.prop).collect();
        frames.extend(object_state::prop_inputs(build, &silhouettes, &[(107, true)], ids));
        frames
    }

    pub fn tick(&mut self, build: &Build, ids: &IdTable, now: u64, clock: i64) -> Vec<u8> {
        let mut frames = Vec::new();
        for target in &mut self.targets {
            if target.health_pending {
                frames.extend(events::health_snapshot(build, target.entity, clock, target.definition.max_health, ids));
                target.health_pending = false;
            }
            if target.reset_at.is_some_and(|deadline| now >= deadline) {
                target.health = target.definition.max_health as f32;
                target.reset_at = None;
                target.first_hit = None;
                target.bullets = 0;
                frames.extend(events::health_snapshot(build, target.entity, clock, target.definition.max_health, ids));
                frames.extend(object_state::prop_inputs(build, &[target.prop], &[(if target.classic { 102 } else { 107 }, true)], ids));
            }
        }
        frames
    }

    pub fn take_silhouettes_felled(&mut self) -> u32 { std::mem::take(&mut self.silhouettes_felled) }

    /// Lays all silhouettes down until the challenge stands one up.
    pub fn hold_silhouettes(&mut self, build: &Build, ids: &IdTable, clock: i64) -> Vec<u8> {
        (self.held, self.silhouettes_felled) = (true, 0);
        self.move_silhouettes(build, ids, clock, false, |_| true)
    }

    /// Ends the challenge: all silhouettes stand again and come back by themselves.
    pub fn release_silhouettes(&mut self, build: &Build, ids: &IdTable, clock: i64) -> Vec<u8> {
        self.held = false;
        self.move_silhouettes(build, ids, clock, true, |_| true)
    }

    /// Stands up a random silhouette other than the last one.
    pub fn stand_random_silhouette(&mut self, build: &Build, ids: &IdTable, clock: i64) -> Vec<u8> {
        let silhouettes: Vec<usize> = (0..self.targets.len()).filter(|&index| !self.targets[index].classic).collect();
        if silhouettes.is_empty() { return Vec::new(); }
        let mut pick = super::instance::random_index(silhouettes.len());
        if self.chosen == Some(silhouettes[pick]) { pick = (pick + 1) % silhouettes.len(); }
        self.chosen = Some(silhouettes[pick]);
        self.move_silhouettes(build, ids, clock, true, |index| index == silhouettes[pick])
    }

    fn move_silhouettes(&mut self, build: &Build, ids: &IdTable, clock: i64, up: bool, which: impl Fn(usize) -> bool) -> Vec<u8> {
        let mut frames = Vec::new();
        let mut moved = Vec::new();
        for (_, target) in self.targets.iter_mut().enumerate().filter(|(index, target)| !target.classic && which(*index)) {
            target.reset_at = None;
            target.first_hit = None;
            target.bullets = 0;
            let health = if up { target.definition.max_health } else { 0 };
            if target.health == health as f32 { continue; }
            target.health = health as f32;
            frames.extend(events::health_snapshot(build, target.entity, clock, health, ids));
            moved.push(target.prop);
        }
        frames.extend(object_state::prop_inputs(build, &moved, &[(107, up)], ids));
        frames
    }

    #[cfg(test)]
    pub fn standing_silhouettes(&self) -> Vec<usize> {
        (0..self.targets.len()).filter(|&index| !self.targets[index].classic && self.targets[index].health > 0.).collect()
    }

    #[cfg(test)]
    pub fn fell(&mut self, index: usize) {
        self.targets[index].health = 0.;
        self.silhouettes_felled += 1;
    }

    pub fn take_kills(&mut self) -> u32 { std::mem::take(&mut self.kills) }

    /// Called only for a new, inventory-accepted shot that consumed ammunition.
    pub fn on_shot(&mut self, build: &Build, action: &WeaponAction, rounds: i32, bonus: CombatBonus,
        record_stats: bool, popup: &mut score_feedback::Popup, ids: &mut IdTable, now: u64, clock: i64) -> Vec<u8> {
        let Some(weapon) = build.combat.weapons.get(&action.item_type) else { return Vec::new(); };
        if action.rays.len() > rounds as usize * weapon.bullets_per_round as usize { return Vec::new(); }
        if record_stats { self.stats.shots = self.stats.shots.saturating_add(rounds); }
        let mut hit_rounds = HashSet::new();
        let mut target_rounds = HashSet::new();
        let mut frames = Vec::new();
        for ray in &action.rays {
            let Some(shot) = ray.shot else { continue; };
            // Candidate UIDs authorize no damage by themselves. Intersect the flight
            // with a living server target's original collision boxes first.
            let hit = self.targets.iter().enumerate().filter(|(_, target)| target.health > 0.
                && ray.agents.contains(&target.entity))
                .filter_map(|(index, target)| intersect_boxes(ray, target.definition.spawn, &target.hitboxes).map(|(t, distance, part)| (index, t, distance, part)))
                .min_by(|a, b| a.1.total_cmp(&b.1));
            let Some((index, fraction, distance, part)) = hit else { continue; };
            let damage = damage(weapon, bonus, distance, part);
            if damage <= 0. { continue; }
            let target = &mut self.targets[index];
            let record_stats = record_stats && target.classic;
            if record_stats && self.stats.current != target.entity {
                self.stats = Stats { current: target.entity, shots: rounds, reset_time: now as f32 / 1000., ..Stats::default() };
                hit_rounds.clear();
                target.first_hit = None;
                target.bullets = 0;
            }
            let first_hit = *target.first_hit.get_or_insert(now);
            if target_rounds.insert((index, shot)) { target.bullets = target.bullets.saturating_add(1); }
            let previous = target.health.ceil() as i32;
            let applied_damage = damage.min(target.health);
            target.health = (target.health - damage).max(0.);
            let origin = ray.origin.unwrap();
            if target.health == 0. {
                // As for a soldier: the client's kill listeners, such as Highwaymen's Rev Meter, need the killer.
                self.kills += 1;
                frames.extend(damage_feedback::KillSync { victim: target.entity, attacker: super::world::LOCAL_PLAYER,
                    weapon: action.item_type, clock, position: target.definition.spawn.position }.message(build, ids));
            } else {
                frames.extend(events::health_snapshot(build, target.entity, clock, target.health.ceil() as i32, ids));
            }
            frames.extend(damage_feedback::Hit {
                source: super::world::LOCAL_PLAYER, target: target.entity, weapon: action.item_type,
                origin, position: std::array::from_fn(|axis| origin[axis] + fraction * (ray.end[axis] - origin[axis])),
                part, damage: applied_damage, health_lost: previous - target.health.ceil() as i32,
                killed: target.health == 0.,
            }.message(build, ids));
            if record_stats {
                hit_rounds.insert(shot);
                self.stats.current = target.entity;
                self.stats.last_damage = damage;
            }
            if target.health == 0. {
                let source = if part == TargetPart::Head { build.event_sources.headshot_kill } else { 0 };
                frames.extend(popup.add(build, score_feedback::Record { streak: 0, kill_assist: false, savior: false, objective: None, target: target.entity, source, clock }, now, ids));
                let challenge = self.held && !target.classic;
                if !target.classic { self.silhouettes_felled += 1; }
                target.reset_at = (!challenge).then(|| now + target.definition.reset_ms);
                frames.extend(object_state::prop_inputs(build, &[target.prop], &[(if target.classic { 102 } else { 107 }, false)], ids));
                if record_stats {
                    self.stats.ttk = now.saturating_sub(first_hit) as f32 / 1000.;
                    self.stats.bullets_to_kill = target.bullets;
                }
            }
        }
        if record_stats {
            self.stats.hits = self.stats.hits.saturating_add((hit_rounds.len() as i32).min(rounds));
            frames.extend(self.publish(build, ids));
        }
        frames
    }

    fn publish(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let station = content::get().practice_zone.stations.iter().find(|station| station.kind == 2).unwrap();
        let fields = [
            ("myLastHitDamage", Value::Float(self.stats.last_damage)),
            ("myTTK", Value::Float(self.stats.ttk)),
            ("myResetTime", Value::Float(self.stats.reset_time)),
            ("myBulletsToKill", Value::Int(self.stats.bullets_to_kill)),
            ("myTotalHits", Value::Int(self.stats.hits)),
            ("myTotalShots", Value::Int(self.stats.shots)),
            ("myCurrentTargetUID", Value::Id(self.stats.current)),
        ];
        data_storage::update(build, station.owner, &[Item { kind: station.kind, fields: &fields }], ids)
    }
}

pub(super) fn damage(weapon: &WeaponCombat, bonus: CombatBonus, distance: f32, part: TargetPart) -> f32 {
    let multiplier = match part {
        TargetPart::Head => (weapon.multipliers[0] + bonus.head_flat) * (1. + bonus.head_mod).max(0.),
        _ => weapon.multipliers[part.damage_index()],
    };
    base_damage(weapon, bonus, distance) * multiplier
}

/// Damage at `distance` before the body part's multiplier; 0 beyond the weapon's range.
pub(super) fn base_damage(weapon: &WeaponCombat, bonus: CombatBonus, distance: f32) -> f32 {
    let ranges: [f32; 3] = std::array::from_fn(|i| weapon.ranges[i] * (1. + bonus.ranges[i]));
    let Some(band) = ranges.iter().position(|&limit| distance <= limit) else { return 0.; };
    weapon.damage[band] * (1. + bonus.damage).max(0.)
}

/// Segment versus the target's stationary NO_COVER collision state, in its local space.
#[cfg(test)]
fn intersect(ray: &ProjectileRay, spawn: Spawn) -> Option<(f32, f32, TargetPart)> {
    intersect_boxes(ray, spawn, &content::get().practice_zone.range_hitboxes)
}

pub(super) fn intersect_boxes(ray: &ProjectileRay, spawn: Spawn, boxes: &[RangeHitbox]) -> Option<(f32, f32, TargetPart)> {
    intersect_segment(ray.origin?, ray.end, spawn, boxes)
}

pub(super) fn intersect_segment(origin: [f32; 3], finish: [f32; 3], spawn: Spawn, boxes: &[RangeHitbox]) -> Option<(f32, f32, TargetPart)> {
    let (sin, cos) = spawn.angle.sin_cos();
    let local = |point: [f32; 3]| {
        let [x, y, z] = std::array::from_fn(|i| point[i] - spawn.position[i]);
        [cos * x - sin * z, y, sin * x + cos * z]
    };
    let start = local(origin);
    let end = local(finish);
    let direction: [f32; 3] = std::array::from_fn(|i| end[i] - start[i]);
    let length = direction.iter().map(|n| n * n).sum::<f32>().sqrt();
    if !length.is_finite() || length == 0. { return None; }
    boxes.iter().filter_map(|hitbox| {
        let in_box = |point: [f32; 3]| {
            let mut point: [f32; 3] = std::array::from_fn(|i| point[i] - hitbox.center[i]);
            for axis in (0..3).rev() {
                let (a, b) = ((axis + 1) % 3, (axis + 2) % 3);
                let (sin, cos) = hitbox.rotation[axis].sin_cos();
                (point[a], point[b]) = (cos * point[a] + sin * point[b], -sin * point[a] + cos * point[b]);
            }
            point
        };
        let start = in_box(start);
        let end = in_box(end);
        let direction: [f32; 3] = std::array::from_fn(|i| end[i] - start[i]);
        let mut near = 0f32;
        let mut far = 1f32;
        for axis in 0..3 {
            let min = -hitbox.size[axis] * 0.5;
            let max = hitbox.size[axis] * 0.5;
            if direction[axis] == 0. {
                if start[axis] < min || start[axis] > max { return None; }
            } else {
                let a = (min - start[axis]) / direction[axis];
                let b = (max - start[axis]) / direction[axis];
                near = near.max(a.min(b));
                far = far.min(a.max(b));
                if near > far { return None; }
            }
        }
        Some((near, near * length, hitbox.part))
    }).min_by(|a, b| a.0.total_cmp(&b.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{build::{season2, season3}, game::{input, world::LOCAL_PLAYER}, wire::{FrameReader, Message, Reader}};

    fn setup(build: &Build) -> (Targets, IdTable) {
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        ids.add(&[Id::from_guid("6ACD23B05EDFC45A000330FD32B42D10").unwrap()]);
        ids.add(&content::get().practice_zone.stations.iter().map(|station| station.owner).collect::<Vec<_>>());
        let mut targets = Targets::default();
        targets.initialize(build, &mut ids);
        targets.tick(build, &ids, 0, 0);
        (targets, ids)
    }

    fn shot(target: &Target, height: f32) -> WeaponAction {
        let frame = Message::parse(&fixture!("season3-practice-npc-shot-input")).unwrap();
        let mut action = input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().weapon_actions.remove(0);
        let spawn = target.definition.spawn;
        let (sin, cos) = spawn.angle.sin_cos();
        action.rays = vec![ProjectileRay {
            origin: Some([spawn.position[0] + 5. * sin, spawn.position[1] + height, spawn.position[2] + 5. * cos]),
            end: [spawn.position[0] - 5. * sin, spawn.position[1] + height, spawn.position[2] - 5. * cos],
            agents: vec![target.entity], shot: Some((100, 1)), hits: Vec::new(),
        }];
        action
    }

    #[test]
    fn silhouette_targets_stand_from_the_start_with_the_original_head_shapes_in_each_build() {
        for build in [season2(), season3()] {
            let (mut targets, mut ids) = setup(build);
            assert_eq!(targets.targets.len(), 16);
            for index in 5..16 {
                let target = &targets.targets[index];
                let center = target.hitboxes.iter().find(|hitbox| hitbox.part == TargetPart::Head).unwrap().center;
                let spawn = target.definition.spawn;
                let (sin, cos) = spawn.angle.sin_cos();
                let point = [spawn.position[0] + cos * center[0] + sin * center[2],
                    spawn.position[1] + center[1], spawn.position[2] - sin * center[0] + cos * center[2]];
                let mut action = shot(target, 0.);
                action.rays[0].origin = Some([point[0] + 5. * sin, point[1], point[2] + 5. * cos]);
                action.rays[0].end = [point[0] - 5. * sin, point[1], point[2] - 5. * cos];
                assert_eq!(intersect_boxes(&action.rays[0], spawn, &target.hitboxes).unwrap().2, TargetPart::Head,
                    "{}", target.definition.npc.to_guid());
                let previous = target.health;
                targets.on_shot(build, &action, 1, CombatBonus::default(), false, &mut score_feedback::Popup::default(), &mut ids, 100, 100);
                assert!(targets.targets[index].health < previous);
            }
            assert_eq!((targets.stats.shots, targets.stats.hits), (0, 0));
        }
    }

    #[test]
    fn broad_phase_npc_candidates_do_not_authorize_a_miss() {
        let (mut targets, mut ids) = setup(season3());
        let frame = Message::parse(&fixture!("season3-practice-npc-shot-input")).unwrap();
        let action = input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().weapon_actions.remove(0);
        assert!(intersect(&action.rays[0], targets.targets[0].definition.spawn).is_none());
        targets.on_shot(season3(), &action, 1, CombatBonus::default(), true, &mut score_feedback::Popup::default(), &mut ids, 100, 100);
        assert_eq!((targets.stats.shots, targets.stats.hits), (1, 0));
        assert!(targets.targets.iter().all(|target| target.health == target.definition.max_health as f32));
    }

    #[test]
    fn headshots_kill_once_and_reset_the_same_target_without_growing_the_id_table() {
        let (mut targets, mut ids) = setup(season3());
        let mut action = shot(&targets.targets[0], 1.65);
        assert_eq!(intersect(&action.rays[0], targets.targets[0].definition.spawn).unwrap().2, TargetPart::Head);
        let count = ids.next_index();
        let mut popup = score_feedback::Popup::default();
        for (index, now) in [100, 300, 500, 700].into_iter().enumerate() {
            action.rays[0].shot = Some((index as u64, 1));
            let frames = targets.on_shot(season3(), &action, 1, CombatBonus::default(), true, &mut popup, &mut ids, now, now as i64);
            let mut stream = FrameReader::default();
            stream.push(&frames);
            let mut notifications = 0;
            while let Some(frame) = stream.next_frame().unwrap() {
                let message = Message::parse(&frame).unwrap();
                if message.opcode != season3().events.damage_feedback { continue; }
                notifications += 1;
                let mut reader = Reader::new(&message.body);
                assert_eq!(reader.uint().unwrap(), ids.index(LOCAL_PLAYER).unwrap());
                reader.finite_vec3().unwrap();
                assert_eq!(reader.byte().unwrap(), 18, "weapon hit");
                reader.uint().unwrap();
                reader.finite_vec3().unwrap();
                reader.uint().unwrap();
                reader.uint().unwrap();
                assert_eq!(reader.uint().unwrap(), ids.index(targets.targets[0].entity).unwrap());
                assert_eq!(reader.byte().unwrap(), if index == 3 { 4 } else { 0 }, "only the lethal hit has the kill flag");
                assert!(reader.int().unwrap() > 0, "native handler negates damage into a negative health delta");
                assert_eq!(reader.uint().unwrap(), 1);
                assert_eq!(reader.int().unwrap(), 0);
                assert_eq!(reader.int().unwrap(), 0);
                let damage = reader.f32().unwrap();
                assert!(damage > 0. && damage <= 29.4);
                if index == 3 { assert!(damage < 12., "lethal damage is limited to remaining health"); }
            }
            assert_eq!(notifications, 1);
            let killed = damage_feedback::KillSync { victim: targets.targets[0].entity, attacker: LOCAL_PLAYER, weapon: action.item_type,
                clock: now as i64, position: targets.targets[0].definition.spawn.position }.message(season3(), &mut ids);
            assert_eq!(frames.windows(killed.len()).any(|window| window == killed), index == 3, "the lethal hit names the killer");
            assert_eq!(targets.take_kills(), u32::from(index == 3));
            if index == 3 {
                let kill = score_feedback::Record { streak: 0, kill_assist: false, savior: false, objective: None, target: targets.targets[0].entity,
                    source: season3().event_sources.headshot_kill, clock: now as i64 };
                let score = score_feedback::records(season3(), score_feedback::Kind::Kill, &[kill], 1, &[], &ids);
                assert!(frames.windows(score.len()).any(|window| window == score), "headshot kill icon");
            }
        }
        assert_eq!(targets.targets[0].health, 0.);
        assert_eq!((targets.stats.shots, targets.stats.hits, targets.stats.bullets_to_kill), (4, 4, 4));
        assert_eq!(targets.stats.ttk, 0.6);
        assert_eq!(targets.targets[0].reset_at, Some(1700));
        assert!(targets.tick(season3(), &ids, 1699, 1699).is_empty());
        assert!(!targets.tick(season3(), &ids, 1700, 1700).is_empty());
        assert_eq!(targets.targets[0].health, 100.);
        assert_eq!(targets.targets[0].bullets, 0);
        assert_eq!(ids.next_index(), count + 1, "only the first head hit announces its body-part UID");
        assert!(targets.tick(season3(), &ids, 1701, 1701).is_empty());
        assert!(popup.tick(season3(), 4699, &ids).is_empty());
        let expired = popup.tick(season3(), 4700, &ids);
        assert_eq!(expired, score_feedback::records(season3(), score_feedback::Kind::Kill, &[], 1, &[], &ids));
        assert!(popup.tick(season3(), 4701, &ids).is_empty());
    }

    #[test]
    fn kills_within_the_lifetime_stack_in_one_popup_in_kill_order() {
        let (mut targets, mut ids) = setup(season3());
        let mut popup = score_feedback::Popup::default();
        fn kill(targets: &mut Targets, popup: &mut score_feedback::Popup, ids: &mut IdTable, index: usize, height: f32, now: u64) -> Vec<u8> {
            targets.targets[index].health = 1.;
            let action = shot(&targets.targets[index], height);
            targets.on_shot(season3(), &action, 1, CombatBonus::default(), true, popup, ids, now, now as i64)
        }
        kill(&mut targets, &mut popup, &mut ids, 0, 1., 1000);
        let frames = kill(&mut targets, &mut popup, &mut ids, 1, 1.65, 4000);
        let body = score_feedback::Record { streak: 0, kill_assist: false, savior: false, objective: None, target: targets.targets[0].entity, source: 0, clock: 1000 };
        let head = score_feedback::Record { streak: 0, kill_assist: false, savior: false, objective: None, target: targets.targets[1].entity,
            source: season3().event_sources.headshot_kill, clock: 4000 };
        assert_eq!(popup.shown(), [body, head]);
        let score = score_feedback::records(season3(), score_feedback::Kind::Kill, &[body, head], 2, &[], &ids);
        assert!(frames.windows(score.len()).any(|window| window == score));
        popup.tick(season3(), 7999, &ids);
        assert_eq!(popup.shown().len(), 2, "the lifetime restarts with each kill");
        popup.tick(season3(), 8000, &ids);
        assert!(popup.shown().is_empty());
        kill(&mut targets, &mut popup, &mut ids, 2, 1., 9000);
        assert_eq!(popup.shown().len(), 1);
    }

    #[test]
    fn every_pellet_of_a_captured_m870_round_damages_the_target() {
        let (mut targets, mut ids) = setup(season2());
        let frame = Message::parse(&fixture!("season2-m870-shot-input")).unwrap();
        let action = input::decode(season2(), &frame.body, LOCAL_PLAYER, None).unwrap().weapon_actions.remove(0);
        // Fifteen contacts: twelve pellets, two of which penetrated and reported more contacts.
        assert_eq!(action.projectiles, 15);
        assert_eq!(action.rays.len(), 12);
        assert!(action.rays.iter().all(|ray| ray.origin == action.rays[0].origin && ray.shot == Some((1110650, 49))));
        ids.add(&[action.item_type]); // Announced when the loadout granted it.
        targets.on_shot(season2(), &action, 1, CombatBonus::default(), true, &mut score_feedback::Popup::default(), &mut ids, 100, 100);
        let hit = targets.targets.iter().find(|target| target.health < target.definition.max_health as f32).unwrap();
        assert_eq!(hit.health, 0., "the round's pellets together kill at close range");
        assert_eq!((targets.stats.shots, targets.stats.hits, hit.bullets), (1, 1, 1), "statistics count rounds, not pellets");
    }

    #[test]
    fn the_original_range_and_attachment_formulas_change_damage() {
        let weapon = &season3().combat.weapons[&Id::from_guid("6ACD23B05EDFC6A500033109DC46488C").unwrap()];
        assert_eq!(damage(weapon, CombatBonus::default(), 38., TargetPart::Body), 18.);
        assert_eq!(damage(weapon, CombatBonus::default(), 38.01, TargetPart::Body), 16.);
        assert_eq!(damage(weapon, CombatBonus::default(), 50.01, TargetPart::Body), 14.);
        assert_eq!(damage(weapon, CombatBonus::default(), 301., TargetPart::Body), 0.);
        let mut bonus = season3().combat.modifiers[&Id::from_guid("6ACD23B05FB81D8700031FABA41BCE56").unwrap()];
        bonus.ranges = [0.1, 0.1, 0.];
        assert!((damage(weapon, bonus, 40., TargetPart::Body) - 18.9).abs() < 0.0001);
        assert!((damage(weapon, bonus, 40., TargetPart::Head) - 26.46).abs() < 0.0001);
    }

    #[test]
    fn switching_targets_resets_measurements_once_and_publishes_a_new_reset_time() {
        let (mut targets, mut ids) = setup(season3());
        let first = shot(&targets.targets[0], 1.);
        targets.on_shot(season3(), &first, 1, CombatBonus::default(), true, &mut score_feedback::Popup::default(), &mut ids, 1000, 1000);
        targets.on_shot(season3(), &first, 1, CombatBonus::default(), true, &mut score_feedback::Popup::default(), &mut ids, 1200, 1200);
        assert_eq!((targets.stats.shots, targets.stats.hits, targets.stats.reset_time), (2, 2, 1.));
        let second = shot(&targets.targets[1], 1.);
        let frames = targets.on_shot(season3(), &second, 1, CombatBonus::default(), true, &mut score_feedback::Popup::default(), &mut ids, 2000, 2000);
        assert_eq!((targets.stats.shots, targets.stats.hits, targets.stats.reset_time), (1, 1, 2.));
        assert_eq!(targets.stats.current, targets.targets[1].entity);
        assert_eq!((targets.stats.ttk, targets.stats.bullets_to_kill), (0., 0));
        assert!(frames.windows(b"myResetTime".len()).any(|window| window == b"myResetTime"));
        targets.on_shot(season3(), &second, 1, CombatBonus::default(), true, &mut score_feedback::Popup::default(), &mut ids, 2200, 2200);
        assert_eq!((targets.stats.shots, targets.stats.hits, targets.stats.reset_time), (2, 2, 2.));
        targets.on_shot(season3(), &first, 1, CombatBonus::default(), true, &mut score_feedback::Popup::default(), &mut ids, 3000, 3000);
        assert_eq!((targets.stats.shots, targets.stats.hits, targets.stats.reset_time), (1, 1, 3.));
        assert_eq!(targets.targets[0].first_hit, Some(3000));
        assert_eq!(targets.targets[0].bullets, 1);
    }

    #[test]
    fn impossible_projectile_counts_and_missing_ammunition_cannot_damage_targets() {
        for build in [season2(), season3()] {
            let (mut targets, mut ids) = setup(build);
            let mut action = shot(&targets.targets[0], 1.);
            targets.on_shot(build, &action, 0, CombatBonus::default(), true, &mut score_feedback::Popup::default(), &mut ids, 0, 0);
            action.rays.push(action.rays[0].clone());
            targets.on_shot(build, &action, 1, CombatBonus::default(), true, &mut score_feedback::Popup::default(), &mut ids, 1, 1);
            assert_eq!(targets.targets[0].health, 100.);
            assert_eq!(targets.stats.shots, 0);
        }
    }
}
