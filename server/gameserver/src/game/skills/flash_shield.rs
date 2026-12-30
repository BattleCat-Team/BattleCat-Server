//! GSK's Flash Shield (`ultra005`) ultimate: held ballistic shield (`SI_SH_BAL_01`),
//! cone flash charge (`WaitForSource("Server")` node `45690`, 5 s cooldown, 15 m / 80 deg cone),
//! modified 93R sidearm (`clip 60`, `reserve 0`, `must_aim: true`), 70-damage shield bash melee,
//! 2000 charge drain over 40 s, and teardown on expiry / weapon swap / death / Disrupt / Lockout.

use serde::{Deserialize, Serialize};

use crate::build::Build;
use crate::content::{Ammo, Flash};
use crate::game::{events, world::LOCAL_PLAYER};
use crate::wire::{Id, IdTable};

use super::super::{shield_lowered, stop};
use super::{encode_shield_raised, StartRequest};

pub const ITEM: Id = Id { low: 0x93D3_0865_621F_8C6A, high: 0x0002_FA3C_7E00_33A4 };
pub const MODULE: Id = Id { low: 0x93D3_0865_621F_8F81, high: 0x0002_FA61_9F53_F6A0 };
pub const EQUIP_SCRIPT: Id = Id { low: 0x93D3_0865_621F_903D, high: 0x0002_FA64_7A62_F400 };
pub const DEPLOY_SCRIPT: Id = Id { low: 0x93D3_0865_621F_90A2, high: 0x0002_FB22_4A35_A513 };
pub const SIDEARM_ITEM: Id = Id { low: 0x5C42_1F5C_6229_DCDF, high: 0x0002_D194_4C45_6948 };
pub const SIDEARM_WEAPON: Id = Id { low: 0x5C42_1F5C_6229_DD1E, high: 0x0002_D1A4_C4BD_3D66 };
pub const SHIELD_BODY_PART: Id = Id { low: 0x84B8_EF74_508E_9B98, high: 0x0000_0140_69DC_C9AF };
pub const STATUS_EFFECT: Id = Id { low: 0x3253_6975_6551_5FA9, high: 0x0003_0619_12B4_3FFE };
pub const LOOK_AT_SCRIPT: Id = Id { low: 0x5C42_1F5C_6226_0E31, high: 0x0002_FB2D_BE87_A4B9 };
pub const BLIND_STATUS_ACTION: Id = Id { low: 0x8866_31C5_5AB4_D8DC, high: 0x0002_8184_F79E_B475 };
pub const BLIND_STATUS_SCRIPT: Id = Id { low: 0x7778_69BC_5539_2334, high: 0x0000_5694_83DC_EB1E };

/// Agent attribute `ClipSizeFinal`: the magazine size of the held weapon.
pub const CLIP_SIZE_ATTRIBUTE: Id = Id { low: 0x43A2_C970_514C_1EC8, high: 0x0000_03D6_99BE_F7F3 };

pub const FLASH_SHOOT_LISTENER_NODE: i32 = 45010;
pub const FLASH_CAMERA_NODE: i32 = 738;

pub const DEFAULT_FLAGS: u8 = 12;
pub const DEFAULT_DURATION_MS: u64 = 40_000;
pub const DEFAULT_CHARGE: i32 = 2000;
pub const DEFAULT_BASH_DAMAGE: f32 = 70.0;
pub const DEFAULT_SHIELD_HEALTH: f32 = 350_000.0;
pub const DEFAULT_SIDEARM_CLIP: i32 = 60;
pub const DEFAULT_SIDEARM_CLIP_BONUS: i32 = 30;
pub const DEFAULT_SIDEARM_RESERVE: i32 = 0;
pub const DEFAULT_FLASH_COOLDOWN_MS: u64 = 5_000;
pub const DEFAULT_FLASH_RANGE_M: f32 = 15.0;
pub const DEFAULT_FLASH_CONE_DEGREES: f32 = 80.0;
pub const DEFAULT_FLASH_MAX_MS: u64 = 6_000;
pub const DEFAULT_FLASH_MIN_MS: u64 = 500;
pub const DEFAULT_DISTANCE_CURVE: [[f32; 2]; 3] = [[0.0, 1.0], [2.5, 1.0], [15.0, 0.0]];
pub const DEFAULT_ANGLE_CURVE: [[f32; 2]; 5] = [
    [0.0, 1.0],
    [19.848358, 0.8],
    [40.0, 0.6],
    [70.0, 0.4],
    [90.0, 0.2],
];

/// Ballistic shield protection attached while Flash Shield is raised.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlashShieldProtection {
    pub body_part: Id,
    pub health: f32,
}

impl Default for FlashShieldProtection {
    fn default() -> Self {
        Self { body_part: SHIELD_BODY_PART, health: DEFAULT_SHIELD_HEALTH }
    }
}

/// Modified 93R sidearm parameters during an active Flash Shield (`myMustAim: true`, no reload).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlashShieldSidearm {
    pub item: Id,
    pub weapon: Id,
    pub clip_size: i32,
    pub reserve: i32,
    pub must_aim: bool,
    /// Rounds of `clip_size` that the weapon itself does not hold: the client needs them as a `ClipSizeFinal` bonus,
    /// or the graph's `SetFullClipAmmo` and the HUD go by the weapon's own 30.
    pub clip_bonus: i32,
}

impl Default for FlashShieldSidearm {
    fn default() -> Self {
        Self {
            item: SIDEARM_ITEM,
            weapon: SIDEARM_WEAPON,
            clip_size: DEFAULT_SIDEARM_CLIP,
            reserve: DEFAULT_SIDEARM_RESERVE,
            must_aim: true,
            clip_bonus: DEFAULT_SIDEARM_CLIP_BONUS,
        }
    }
}

impl FlashShieldSidearm {
    pub fn ammo(self) -> Ammo {
        Ammo { clip: self.clip_size, reserve: self.reserve }
    }

    pub fn can_fire(self, aiming: bool) -> bool {
        !self.must_aim || aiming
    }
}

/// Flash cone parameters matching `skill_Ultimate_ultra005_deploy` and `flash_lookat`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlashPulse {
    pub cooldown_ms: u64,
    pub radius: f32,
    pub cone_degrees: f32,
    pub look_at_script: Id,
    pub camera_node: i32,
    pub duration_ms: u64,
    pub min_duration_ms: u64,
    pub distance_curve: [[f32; 2]; 3],
    pub angle_curve: [[f32; 2]; 5],
    pub status_action: Id,
    pub status_script: Id,
    pub status_effect: Id,
}

impl Default for FlashPulse {
    fn default() -> Self {
        Self {
            cooldown_ms: DEFAULT_FLASH_COOLDOWN_MS,
            radius: DEFAULT_FLASH_RANGE_M,
            cone_degrees: DEFAULT_FLASH_CONE_DEGREES,
            look_at_script: LOOK_AT_SCRIPT,
            camera_node: FLASH_CAMERA_NODE,
            duration_ms: DEFAULT_FLASH_MAX_MS,
            min_duration_ms: DEFAULT_FLASH_MIN_MS,
            distance_curve: DEFAULT_DISTANCE_CURVE,
            angle_curve: DEFAULT_ANGLE_CURVE,
            status_action: BLIND_STATUS_ACTION,
            status_script: BLIND_STATUS_SCRIPT,
            status_effect: STATUS_EFFECT,
        }
    }
}

impl FlashPulse {
    /// Whether `target` lies inside the 15 m, 80-degree forward cone (`[sin(heading), 0, cos(heading)]`).
    pub fn in_cone(&self, origin: [f32; 3], heading: f32, target: [f32; 3]) -> bool {
        if self.cone_degrees <= 0.0 || self.radius < 0.0 {
            return false;
        }
        let delta = [target[0] - origin[0], target[1] - origin[1], target[2] - origin[2]];
        let dist_sq = delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2];
        if dist_sq > self.radius * self.radius {
            return false;
        }
        if dist_sq <= 1e-6 || self.cone_degrees >= 360.0 {
            return true;
        }
        let dist = dist_sq.sqrt();
        let (sin, cos) = heading.sin_cos();
        let dot = (delta[0] * sin + delta[2] * cos) / dist;
        let min_dot = (self.cone_degrees * 0.5).to_radians().cos();
        dot >= min_dot - 1e-5
    }

    /// Evaluates the look-at blind duration (`max(dist * angle * max_ms, min_ms)`).
    #[cfg(test)]
    pub fn blind_ms(&self, flash: [f32; 3], distance: f32, camera: [f32; 3], view: [f32; 3]) -> u64 {
        let normalize = |v: [f32; 3]| {
            let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
            if l > 0.0 { v.map(|c| c / l) } else { v }
        };
        let (view, to_flash) = (
            normalize(view),
            normalize([flash[0] - camera[0], flash[1] - camera[1], flash[2] - camera[2]]),
        );
        let dot = (view[0] * to_flash[0] + view[1] * to_flash[1] + view[2] * to_flash[2]).clamp(-1.0, 1.0);
        let degrees = (1.0 - dot) * 90.0;
        let dist_factor = sample_curve(&self.distance_curve, distance);
        let angle_factor = sample_curve(&self.angle_curve, degrees);
        let ms = (dist_factor * angle_factor * self.duration_ms as f32) as u64;
        ms.max(self.min_duration_ms).min(self.duration_ms)
    }

    /// Converts to `content::Flash` by clamping the 5-key tail `[90, 0.2]` across `90..=180` deg.
    pub fn as_content_flash(&self) -> Flash {
        let mut angle_curve = [[0.0; 2]; 6];
        angle_curve[..5].copy_from_slice(&self.angle_curve);
        angle_curve[5] = [180.0, self.angle_curve[4][1]];
        Flash {
            radius: self.radius,
            look_at_script: self.look_at_script,
            camera_node: self.camera_node,
            explosion_node: None,
            duration_ms: self.duration_ms,
            min_duration_ms: self.min_duration_ms,
            distance_curve: self.distance_curve,
            angle_curve,
            status_action: self.status_action,
            status_script: self.status_script,
        }
    }

    /// Filters victim indices inside the flash cone while excluding the shield owner (`owner`).
    #[cfg(test)]
    pub fn cone_victims<'a>(
        &self,
        owner: usize,
        origin: [f32; 3],
        heading: f32,
        candidates: impl IntoIterator<Item = (usize, [f32; 3])> + 'a,
    ) -> impl Iterator<Item = usize> + 'a {
        let pulse = *self;
        candidates
            .into_iter()
            .filter(move |&(idx, pos)| idx != owner && pulse.in_cone(origin, heading, pos))
            .map(|(idx, _)| idx)
    }
}

fn default_item() -> Id { ITEM }
fn default_module() -> Id { MODULE }

/// Authored configuration for Flash Shield (`ultra005`), matching `ultimate_ultra005.json`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlashShieldConfig {
    #[serde(default = "default_item")]
    pub item: Id,
    #[serde(default = "default_module")]
    pub module: Id,
    pub equip_script: Id,
    pub deploy_script: Id,
    pub flags: u8,
    pub duration_ms: u64,
    pub charge: i32,
    pub bash_damage: f32,
    pub shield: FlashShieldProtection,
    pub sidearm: FlashShieldSidearm,
    pub flash: FlashPulse,
}

impl Default for FlashShieldConfig {
    fn default() -> Self {
        Self {
            item: ITEM,
            module: MODULE,
            equip_script: EQUIP_SCRIPT,
            deploy_script: DEPLOY_SCRIPT,
            flags: DEFAULT_FLAGS,
            duration_ms: DEFAULT_DURATION_MS,
            charge: DEFAULT_CHARGE,
            bash_damage: DEFAULT_BASH_DAMAGE,
            shield: FlashShieldProtection::default(),
            sidearm: FlashShieldSidearm::default(),
            flash: FlashPulse::default(),
        }
    }
}

impl FlashShieldConfig {
    /// Whether a client `StartRequest` (`InstantDeploy` on `deploy_script`) starts Flash Shield.
    pub fn matches_start(&self, request: &StartRequest) -> bool {
        request.scripts[0] == self.deploy_script && request.flags == self.flags
    }

    /// Whether equipping `item_type` is allowed without cancelling an active Flash Shield.
    pub fn allows_equip(&self, item_type: Id) -> bool {
        item_type == self.item || item_type == self.sidearm.item
    }
}

/// Active Flash Shield state for an owning player.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlashShield {
    pub config: FlashShieldConfig,
    pub item: Id,
    pub instance: Id,
    pub started_at: u64,
    pub until: u64,
    pub next_flash_at: u64,
    pub shield_up: bool,
    last_charge: i32,
}

impl FlashShield {
    pub fn start(config: FlashShieldConfig, item: Id, instance: Id, now: u64) -> Self {
        Self {
            config,
            item,
            instance,
            started_at: now,
            until: now.saturating_add(config.duration_ms),
            next_flash_at: now,
            shield_up: true,
            last_charge: config.charge,
        }
    }

    pub fn expired(&self, now: u64) -> bool {
        now >= self.until
    }

    pub fn remaining_ms(&self, now: u64) -> u64 {
        self.until.saturating_sub(now)
    }

    /// Linearly drains `charge` (`2000`) down to `0` over `duration_ms` (`40_000` ms).
    pub fn charge_at(&self, now: u64) -> i32 {
        if self.config.duration_ms == 0 || self.expired(now) {
            return 0;
        }
        let remaining = self.remaining_ms(now) as u128;
        let scaled = remaining * self.config.charge as u128 / self.config.duration_ms as u128;
        (scaled as i32).clamp(0, self.config.charge)
    }

    /// Publishes each 1% drain step so the HUD ultimate meter drains smoothly without flooding.
    pub fn update(&mut self, now: u64) -> Option<i32> {
        let charge = if self.config.duration_ms == 0 || self.expired(now) {
            0
        } else if self.config.charge >= 100 {
            let pct = (self.remaining_ms(now) as u128 * 100 / self.config.duration_ms as u128) as i32;
            pct * (self.config.charge / 100)
        } else {
            self.charge_at(now)
        };
        if charge == self.last_charge {
            return None;
        }
        self.last_charge = charge;
        Some(charge)
    }

    pub fn resources(&self) -> [Id; 2] {
        [self.config.deploy_script, self.config.equip_script]
    }

    pub fn start_remote(&self, actor: Id, instance: Id, position: [f32; 3], ids: &IdTable, build: &Build) -> Vec<u8> {
        let [x, y, z] = position;
        let text = format!(
            "{{ BodyPartUID = #00000000000000000000000000000000, HitEntity = #00000000000000000000000000000000, \
            HitEntityTransform = {{ 1 0 0 0, 0 1 0 0, 0 0 1 0, 0 0 0 1, }}, HitSurfaceNormal = 0 0 0, ThrowId = 0, \
            TimeLeftMS = 0, TrajectoryDirectionOnEnd = 0 0 0, \
            Transform = {{ 1 0 0 {x}, 0 1 0 {y}, 0 0 1 {z}, 0 0 0 1, }}, Type = \"Quick\", \
            WeaponItemTypeUID = #{}, myDeploymentTimestamp = l0, myFireEventIndex = 0, \
            myInitialOrientation = 0 0 0, myOvercooked = false, myTimedOut = false, }}",
            self.item.to_guid()
        );
        let equip = self.config.equip_script;
        StartRequest {
            actor,
            scripts: [self.config.deploy_script, equip, equip],
            instance,
            arguments: vec![super::Argument { type_name: "SkillScriptDeployInfoDataType".to_owned(), text }],
            flags: self.config.flags,
            reused_instance: false,
        }
        .message(ids, build)
    }

    pub fn shield_part(&self, now: u64) -> Option<Id> {
        (self.shield_up && !self.expired(now)).then_some(self.config.shield.body_part)
    }

    pub fn shield_raised(&self, actor: Id, ids: &mut IdTable, build: &Build) -> Vec<u8> {
        self.shield_raised_for(actor, self.instance, ids, build)
    }

    pub fn shield_raised_for(&self, actor: Id, instance: Id, ids: &mut IdTable, build: &Build) -> Vec<u8> {
        encode_shield_raised(
            actor,
            instance,
            self.config.module,
            self.item,
            self.config.shield.health,
            self.config.equip_script,
            ids,
            build,
        )
    }

    pub fn shield_lowered(&self, actor: Id, ids: &IdTable, build: &Build) -> Vec<u8> {
        shield_lowered(build, actor, ids)
    }

    /// Whether a client node notification names this shield's flash: its shoot listener or the build's server wait.
    pub fn matches_flash_node(&self, build: &Build, instance: Id, node: i32) -> bool {
        self.instance == instance && (node == FLASH_SHOOT_LISTENER_NODE || Some(node) == build.flash_shield_wait_node)
    }

    /// Answers a trigger press that does not flash. The graph waits for the server on every press, and the client ends
    /// the whole graph when an answer takes longer than 5 s (`27e4250`). Only the listener's report counts, once per press.
    pub fn refuse_flash(&self, build: &Build, actor: Id, reported: i32, ids: &IdTable) -> Vec<u8> {
        if reported != FLASH_SHOOT_LISTENER_NODE { return Vec::new(); }
        build.flash_shield_wait_node.map_or_else(Vec::new, |node| events::source_result(build, actor, self.instance, node, Some(false), ids))
    }

    pub fn can_trigger_flash(&self, now: u64) -> bool {
        !self.expired(now) && now >= self.next_flash_at
    }

    /// Attempts a flash pulse within the 5 s cooldown, answering the build's `WaitForSource("Server")` if it has one.
    /// The wait carries the graph's "not aiming" bool, and the holder's flash plays only when the answer returns it true.
    pub fn trigger_flash(&mut self, build: &Build, actor: Id, ids: &IdTable, now: u64) -> Option<Vec<u8>> {
        if !self.can_trigger_flash(now) {
            return None;
        }
        self.next_flash_at = now.saturating_add(self.config.flash.cooldown_ms);
        Some(build.flash_shield_wait_node.map_or_else(Vec::new, |node| events::source_result(build, actor, self.instance, node, Some(true), ids)))
    }

    pub fn can_fire_sidearm(&self, aiming: bool, now: u64) -> bool {
        !self.expired(now) && self.config.sidearm.can_fire(aiming)
    }

    pub fn allows_equip(&self, item_type: Id) -> bool {
        self.config.allows_equip(item_type)
    }

    /// Shield bash melee overrides base damage (`70.0`) and credits `ultra005`.
    pub fn melee_credit(&self, base_damage: f32) -> (f32, Id) {
        (self.config.bash_damage.max(base_damage), self.item)
    }

    /// Emits `shield_state` lowered and stops the deploy graph (used on expiry, swap, death, Disrupt, Lockout).
    pub fn teardown(&mut self, actor: Id, ids: &IdTable, build: &Build) -> Vec<u8> {
        self.shield_up = false;
        let mut frames = self.shield_lowered(actor, ids, build);
        frames.extend(stop(build, actor, self.instance, ids));
        frames
    }
}

/// Evaluates `keys` at `x`, holding endpoint values outside the domain.
#[cfg(test)]
fn sample_curve(keys: &[[f32; 2]], x: f32) -> f32 {
    let first = keys[0];
    if x <= first[0] {
        return first[1];
    }
    for pair in keys.windows(2) {
        let ([x0, y0], [x1, y1]) = (pair[0], pair[1]);
        if x <= x1 {
            let span = x1 - x0;
            if span <= 0.0 {
                return y1;
            }
            return y0 + (y1 - y0) * (x - x0) / span;
        }
    }
    keys[keys.len() - 1][1]
}

/// Convenience helper for local-player teardown when `abilities` clears an active Flash Shield.
pub fn local_teardown(shield: &mut FlashShield, ids: &IdTable, build: &Build) -> Vec<u8> {
    let mut frames = shield.teardown(LOCAL_PLAYER, ids, build);
    // The bonus counts for whatever weapon is held, so it leaves before the next one is drawn. A client that was never
    // told about the attribute has no bonus to lose.
    if ids.index(CLIP_SIZE_ATTRIBUTE).is_some() {
        frames.extend(events::attribute_bonus(build, LOCAL_PLAYER, 0, CLIP_SIZE_ATTRIBUTE, 0., ids));
    }
    frames
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::all;
    use crate::wire::{FrameReader, Message};

    fn opcodes(frames: &[u8]) -> Vec<u16> {
        let mut reader = FrameReader::default();
        reader.push(frames);
        std::iter::from_fn(|| reader.next_frame().unwrap())
            .map(|frame| Message::parse(&frame).unwrap().opcode)
            .collect()
    }

    #[test]
    fn start_matching_charge_drain_and_sidearm_aim_gate() {
        let cfg = FlashShieldConfig::default();
        let req = StartRequest {
            actor: LOCAL_PLAYER,
            scripts: [DEPLOY_SCRIPT, EQUIP_SCRIPT, EQUIP_SCRIPT],
            instance: Id { low: 0x1001, high: 1 },
            arguments: Vec::new(),
            flags: 12,
            reused_instance: false,
        };
        assert!(cfg.matches_start(&req));
        assert!(!cfg.matches_start(&StartRequest { flags: 10, ..req.clone() }));

        let shield = FlashShield::start(cfg, ITEM, req.instance, 10_000);
        assert_eq!(shield.charge_at(10_000), 2000);
        assert_eq!(shield.charge_at(30_000), 1000);
        assert_eq!(shield.charge_at(49_999), 0);
        assert_eq!(shield.charge_at(50_000), 0);
        assert!(!shield.expired(49_999));
        assert!(shield.expired(50_000));

        assert!(!shield.can_fire_sidearm(false, 10_500), "mustAim forbids hipfire shots");
        assert!(shield.can_fire_sidearm(true, 10_500));
        assert!(!shield.can_fire_sidearm(true, 50_000));
        assert_eq!(shield.melee_credit(50.0), (70.0, ITEM));
        assert!(shield.allows_equip(SIDEARM_ITEM));
        assert!(!shield.allows_equip(Id { low: 1, high: 2 }));
    }

    #[test]
    fn flash_cooldown_wait_for_source_and_cone_filtering() {
        let cfg = FlashShieldConfig::default();
        let instance = Id { low: 0x2002, high: 1 };
        let mut shield = FlashShield::start(cfg, ITEM, instance, 1_000);
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, instance]);

        for build in all() {
            assert!(shield.matches_flash_node(build, instance, FLASH_SHOOT_LISTENER_NODE));
            assert_eq!(shield.matches_flash_node(build, instance, 45690), build.flash_shield_wait_node == Some(45690));
            assert!(!shield.matches_flash_node(build, instance, 999));
            let mut s = shield;
            let first = s.trigger_flash(build, LOCAL_PLAYER, &ids, 1_000).unwrap();
            let answer = if build.flash_shield_wait_node.is_some() { vec![build.events.graph_outputs.unwrap()] } else { Vec::new() };
            assert_eq!(opcodes(&first), answer, "only a build whose graph waits gets an answer");
            if !answer.is_empty() {
                let body = &crate::wire::Message::parse(&first).unwrap().body;
                assert!(body.ends_with(b"booltrue"), "the holder's flash needs the wait's bool returned true");
            }
            assert!(s.trigger_flash(build, LOCAL_PLAYER, &ids, 5_999).is_none(), "5s cooldown active");
            assert!(s.trigger_flash(build, LOCAL_PLAYER, &ids, 6_000).is_some(), "cooldown elapsed at +5s");
            assert!(s.trigger_flash(build, LOCAL_PLAYER, &ids, 41_000).is_none(), "expired shield cannot flash");
        }
        let _ = &mut shield;

        // Heading = 0 looks along +Z in BattleCat coordinates ([sin(0), 0, cos(0)] = [0, 0, 1]).
        let pulse = cfg.flash;
        assert!(pulse.in_cone([0.0, 0.0, 0.0], 0.0, [0.0, 0.0, 15.0]));
        assert!(!pulse.in_cone([0.0, 0.0, 0.0], 0.0, [0.0, 0.0, 15.01]));
        // 39 degrees off +Z vs 41 degrees off +Z (half-cone = 40 degrees).
        let (s39, c39) = 39.0f32.to_radians().sin_cos();
        let (s41, c41) = 41.0f32.to_radians().sin_cos();
        assert!(pulse.in_cone([0.0, 0.0, 0.0], 0.0, [10.0 * s39, 0.0, 10.0 * c39]));
        assert!(!pulse.in_cone([0.0, 0.0, 0.0], 0.0, [10.0 * s41, 0.0, 10.0 * c41]));
        assert!(!pulse.in_cone([0.0, 0.0, 0.0], 0.0, [0.0, 0.0, -5.0]));

        // Owner exclusion: owner (index 0) at origin is never returned.
        let victims: Vec<_> = pulse
            .cone_victims(
                0,
                [0.0, 0.0, 0.0],
                0.0,
                [(0, [0.0, 0.0, 0.0]), (1, [0.0, 0.0, 5.0]), (2, [0.0, 0.0, -5.0])],
            )
            .collect();
        assert_eq!(victims, vec![1]);
    }

    #[test]
    fn flash_curves_blind_duration_and_teardown_frames() {
        let cfg = FlashShieldConfig::default();
        let pulse = cfg.flash;
        let flash_pos = [0.0, 0.0, 10.0];
        let cam_pos = [0.0, 0.0, 0.0];
        // Point-blank looking straight at flash -> full 6000 ms.
        assert_eq!(pulse.blind_ms(flash_pos, 0.0, cam_pos, [0.0, 0.0, 1.0]), 6_000);
        // Point-blank looking completely away -> angle_curve holds 0.2 => 1200 ms.
        assert_eq!(pulse.blind_ms(flash_pos, 0.0, cam_pos, [0.0, 0.0, -1.0]), 1_200);
        // Near max 15 m range looking away -> clamped to 500 ms minimum.
        assert_eq!(pulse.blind_ms(flash_pos, 14.9, cam_pos, [0.0, 0.0, -1.0]), 500);
        // Matches content::Flash interpolation across all angles/distances.
        let content_flash = pulse.as_content_flash();
        assert_eq!(
            content_flash.blind_ms(flash_pos, 5.0, cam_pos, [0.0, 0.0, -1.0]),
            Some(pulse.blind_ms(flash_pos, 5.0, cam_pos, [0.0, 0.0, -1.0]))
        );

        let instance = Id { low: 0x3003, high: 1 };
        for build in all() {
            let mut ids = IdTable::default();
            ids.add(&[Id::NULL, LOCAL_PLAYER, instance]);
            let mut shield = FlashShield::start(cfg, ITEM, instance, 0);
            let raised = shield.shield_raised(LOCAL_PLAYER, &mut ids, build);
            assert!(opcodes(&raised).contains(&build.events.shield_state.unwrap()));
            assert_eq!(shield.shield_part(100), Some(SHIELD_BODY_PART));

            let down = local_teardown(&mut shield, &ids, build);
            assert_eq!(shield.shield_part(100), None);
            assert_eq!(opcodes(&down), [build.events.shield_state.unwrap(), build.events.skill_stop]);

            // With the magazine bonus announced, the end of the shield takes it back.
            ids.add(&[CLIP_SIZE_ATTRIBUTE]);
            let down = local_teardown(&mut FlashShield::start(cfg, ITEM, instance, 0), &ids, build);
            assert_eq!(opcodes(&down).last(), Some(&build.events.health_snapshot));
        }
    }
}
