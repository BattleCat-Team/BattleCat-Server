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
    /// Total damage of the held melee (`MeleeSpecial`), which only a faction with
    /// `myMeleeSpecialEnabled` can perform.
    pub melee_special_damage: Option<u16>,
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
    pub female: bool,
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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct Ammo {
    pub clip: i32,
    pub reserve: i32,
}

impl Ammo {
    /// Magazine bonuses change clip capacity; reserve retains its number of clips.
    pub fn with_magazine(self, bonus: i32) -> Option<Self> {
        let clip = self.clip.checked_add(bonus).filter(|clip| *clip > 0)?;
        (self.clip > 0 && self.reserve % self.clip == 0)
            .then(|| Self { clip, reserve: self.reserve / self.clip * clip })
    }
}

/// A weapon's `myWeaponGroup`. A dropped weapon's rounds go only to a weapon of the same group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
pub enum WeaponGroup {
    AssaultRifle,
    SubMachinegun,
    LightMachinegun,
    Rifle,
    SniperRifle,
    Shotgun,
    Pistol,
}

/// An attachment fits the socket whose tag it lists; the client drops an attachment sent
/// for any other socket.
#[derive(Debug, Deserialize)]
pub struct Attachment {
    name: String,
    tags: HashSet<u32>,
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
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Mechanic {
    ThrownImpact(ThrownImpact),
    ThrownScript(ThrownScript),
    DeployedNpc(DeployedNpc),
    EquippedTimed(EquippedTimed),
    DeployedField(DeployedField),
    ShockWire(ShockWire),
    Hijack(Hijack),
    FlashShield(crate::game::skills::FlashShieldConfig),
}

impl Mechanic {
    /// The healing area a thrown or deployed ability leaves.
    pub fn area_heal(self) -> Option<AreaHeal> {
        match self {
            Self::ThrownScript(thrown) => thrown.area_heal,
            Self::DeployedNpc(npc) => npc.area_heal,
            _ => None,
        }
    }

    /// The equipment graph whose cooldown the ability's HUD shows.
    pub fn equip_script(self) -> Option<Id> {
        match self {
            Self::ThrownScript(thrown) => Some(thrown.equip_script),
            Self::DeployedNpc(npc) => Some(npc.equip_script),
            Self::EquippedTimed(timed) => Some(timed.equip_script),
            Self::DeployedField(field) => Some(field.equip_script),
            Self::ShockWire(wire) => Some(wire.equip_script),
            Self::Hijack(hijack) => Some(hijack.equip_script),
            Self::ThrownImpact(_) | Self::FlashShield(_) => None,
        }
    }
}

/// An ability whose equipment graph asks the server which hostile devices it may take over.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Hijack {
    pub equip_script: Id,
    /// The graph's `ValidateTargetEntitiesNode`.
    pub validate_node: i32,
    /// The graph's `GetCrosshairTargets` range, m.
    pub range: f32,
    pub cooldown_ms: u64,
    pub failed_cooldown_ms: u64,
}

/// A grenade whose native impact graph keeps it on the ground and explodes it.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThrownImpact {
    pub impact_script: Id,
    pub variant: u8,
    pub max_fuse_ms: i64,
    /// Authored `myWeaponDrawTime` in milliseconds from `player_weapon_gadget_*.mweapon`.
    pub draw_ms: u64,
    /// Authored `myWeaponDeployTime` in milliseconds from `player_weapon_gadget_*.mweapon`.
    pub deploy_ms: u64,
    /// Authored `myCanBeCooked` from `player_weapon_gadget_*.mweapon` (true only for Frag).
    #[serde(default)]
    pub can_be_cooked: bool,
    #[serde(default)]
    pub detonation: Detonation,
    #[serde(default)]
    pub effect: GrenadeEffect,
    pub ground_object: PredictedObject,
}

/// When a thrown grenade goes off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Detonation {
    /// The thrown fuse, in milliseconds from the throw.
    #[default]
    Fuse,
    /// On landing; the client sends no fuse (-1).
    Impact,
    /// The thrown fuse counts from landing.
    FuseAfterImpact,
    /// Stays on the ground until its effect triggers it; the client sends no fuse (-1).
    Triggered,
}

/// The C4 gadget and its detonator, which the client swaps in the gadget slot.
pub const C4: Id = Id { low: 0x5C42_1F5C_5FCD_F821, high: 0x0002_D8A8_C18B_3586 };
pub const C4_DETONATOR: Id = Id { low: 0xD817_56B1_6129_5B4A, high: 0x0002_E35C_7511_A98F };

/// A proximity mine's impact graph waits for the server to report a hostile soldier nearby.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Mine {
    /// The graph starts its proximity check this long after it spawned the mine.
    pub arm_ms: u64,
    pub trigger_radius: f32,
    /// The mine hops up by `hop_height` over `hop_ms` before it explodes there.
    pub hop_ms: u64,
    pub hop_height: f32,
    /// The networked `DetonationTrigger` variable (`myNetSyncVarIndex`).
    pub trigger_variable: i32,
    /// The graph's `WaitForSource` nodes (source Server) between the trigger and the despawn.
    pub server_nodes: [i32; 4],
    /// The `WaitForSource` node of the graph's fallback timer, which waits every `poll_ms`.
    pub poll_node: i32,
    pub poll_ms: u64,
    /// The `WaitForSource` node after which the graph removes the mine of a dead owner.
    pub owner_death_node: i32,
    /// The blast damage to a crouched or sliding soldier.
    pub crouched_damage: f32,
    /// The owner's instance manager keeps this many mines and despawns the oldest.
    pub limit: usize,
    pub pickup: MinePickup,
}

/// The owner picks a placed mine up through the graph's `InteractionNode`. Its client reports the completed
/// interaction, adds the mine back and waits for the server; the server sets the networked `PickedUp` variable,
/// whose listener cleans the mine up in the other views.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MinePickup {
    /// The graph's `InteractionNode`.
    pub interaction_node: i32,
    /// The `WaitForSource` node after the owner's `AgentAddAmmo`.
    pub ammo_node: i32,
    /// The networked `PickedUp` variable (`myNetSyncVarIndex`).
    pub variable: i32,
    /// How far from the mine the server accepts a pickup (server policy).
    pub range: f32,
}

/// A flashbang's look-at script (`player_weapon_gadget_flashbang_lookat_logic`) reports the victim's camera from
/// its `WaitForSource` node (source LocalClient); the server then applies the `Blind` status for
/// `max(distance_curve(distance) × angle_curve(degrees) × duration_ms, min_duration_ms)`, where degrees maps the
/// dot product of the view and flash directions linearly from 1..-1 to 0..180. No blind when the angle curve is 0.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Flash {
    pub radius: f32,
    pub look_at_script: Id,
    pub camera_node: i32,
    /// The impact graph's `WaitForSource` (source Server) for the soldiers it affects. The graph plays its blast
    /// only once this is answered, on clients whose soldier is not listed.
    #[serde(default)]
    pub explosion_node: Option<i32>,
    /// `GadgetDuration_Flashbang`.
    pub duration_ms: u64,
    pub min_duration_ms: u64,
    /// The graph's float curves, as their (x, y) keys; linear between keys.
    pub distance_curve: [[f32; 2]; 3],
    pub angle_curve: [[f32; 2]; 6],
    /// The `Blind` status: its talent action and status graph.
    pub status_action: Id,
    pub status_script: Id,
}

impl Flash {
    /// The blind duration for a soldier at `distance` from the flash, looking from `camera` along `view`.
    pub fn blind_ms(&self, flash: [f32; 3], distance: f32, camera: [f32; 3], view: [f32; 3]) -> Option<u64> {
        let normalize = |v: [f32; 3]| { let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt(); if l > 0. { v.map(|c| c / l) } else { v } };
        let (view, to_flash) = (normalize(view), normalize([flash[0] - camera[0], flash[1] - camera[1], flash[2] - camera[2]]));
        let dot = (view[0] * to_flash[0] + view[1] * to_flash[1] + view[2] * to_flash[2]).clamp(-1., 1.);
        let angle = curve(&self.angle_curve, (1. - dot) * 90.);
        if angle <= 0. { return None; }
        let seconds = curve(&self.distance_curve, distance) * angle * self.duration_ms as f32 / 1000.;
        Some(((seconds * 1000.) as u64).max(self.min_duration_ms))
    }
}

/// A float curve's value at `x`, holding its end values outside the keys.
fn curve(keys: &[[f32; 2]], x: f32) -> f32 {
    let first = keys[0];
    if x <= first[0] { return first[1]; }
    for pair in keys.windows(2) {
        let ([x0, y0], [x1, y1]) = (pair[0], pair[1]);
        if x <= x1 { return y0 + (y1 - y0) * (x - x0) / (x1 - x0); }
    }
    keys[keys.len() - 1][1]
}

/// The short status the smoke impact graph renews on every soldier inside its cloud (the build's `smokeClouds`).
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Smoke {
    pub status_ms: u64,
    pub status_action: Id,
}

/// A smoke cloud's cylinder around the landing point and its lifetime. S3's `AreaOfEffect` rises 3 m above the
/// point for 10 s; S2's `VolumeCylinderSpawner` (6.5 m) sits half its height lower, for 11 s.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmokeCloud {
    pub radius: f32,
    /// The cylinder's base relative to the landing point.
    pub bottom: f32,
    pub height: f32,
    pub duration_ms: u64,
}

impl SmokeCloud {
    /// Whether a soldier standing at `feet` overlaps the cloud of a grenade that landed at `at`.
    pub fn contains(self, at: [f32; 3], feet: [f32; 3], soldier_height: f32) -> bool {
        let base = at[1] + self.bottom;
        (feet[0] - at[0]).hypot(feet[2] - at[2]) <= self.radius && feet[1] <= base + self.height && feet[1] + soldier_height >= base
    }

    /// Whether the sight line `from`..`to` passes through the cloud, tested every 0.25 m.
    pub fn hides(self, at: [f32; 3], from: [f32; 3], to: [f32; 3]) -> bool {
        let length = (0..3).map(|axis| (to[axis] - from[axis]).powi(2)).sum::<f32>().sqrt();
        let steps = (length / 0.25).ceil().max(1.) as usize;
        (0..=steps).any(|step| {
            let t = step as f32 / steps as f32;
            self.contains(at, std::array::from_fn(|axis| from[axis] + (to[axis] - from[axis]) * t), 0.)
        })
    }
}

/// What a detonation does besides playing the impact graph.
#[derive(Debug, Clone, Copy, PartialEq, Default, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum GrenadeEffect {
    /// Blast damage from the build profile's `blasts`.
    #[default]
    Blast,
    /// Disrupts hostile players and damages hostile devices in the radius (`GrenadeDamageEMPFinal`, flat over
    /// the whole radius).
    #[serde(rename_all = "camelCase")]
    Emp { radius: f32, disrupt_ms: u64, status_action: Id, status_script: Id, device_damage: f32,
        /// The impact graph waits here for the agents it caught.
        caught_node: i32 },
    /// The cloud's status (`Gadget008`) on every soldier inside it while it lasts.
    Smoke(Smoke),
    /// Starts the look-at script on soldiers in range; hostile ones who report their camera get blinded.
    Flash(Flash),
    /// Blast damage from `blasts` once a hostile soldier triggered it (detonation `triggered`).
    Mine(Mine),
    C4(C4),
}

/// Server waits in the C4 trajectory and impact graphs.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct C4 {
    pub activation_script: Id,
    pub trigger_node: i32,
    pub quick_trigger_node: i32,
    pub trigger_variable: i32,
    pub start_node: i32,
    pub poll_node: i32,
    pub poll_ms: u64,
    pub explosion_node: i32,
    pub limit: usize,
}

/// An ability the client reports as a throw without flight or fuse, such as a canister used on
/// the player. Its native impact graph runs the whole use, including its cooldown.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThrownScript {
    /// Inherited by the impact graph as its HUD resource.
    pub equip_script: Id,
    pub impact_script: Id,
    pub max_flight_ms: i64,
    /// The impact graph's AttrDuration, after which its native cooldown starts.
    pub duration_ms: u64,
    pub cooldown_ms: u64,
    pub area_heal: Option<AreaHeal>,
    /// A status the graph keeps on its user.
    pub self_status: Option<SelfStatus>,
    /// Repeating sonar pulses; such a graph runs until the server stops it.
    pub pulse: Option<Pulse>,
    pub firebomb: Option<Firebomb>,
    pub area_damage: Option<AreaDamage>,
    pub impact_wait: Option<i32>,
    pub direct_damage: Option<DirectDamage>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectDamage {
    pub damage: f32,
    pub range: f32,
    pub speed: f32,
    pub mass: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Blast {
    pub min_damage: f32,
    pub max_damage: f32,
    pub min_radius: f32,
    pub max_radius: f32,
    /// The inner Bezier control points of an authored `ExplosionDamageCurve`, as (distance, damage) fractions
    /// between the radii and of `max_damage`; the curve runs from (0, 1) to (1, min/max). Linear without one.
    #[serde(default)]
    pub falloff: Option<[[f32; 2]; 2]>,
}

impl Blast {
    pub fn damage(self, distance: f32) -> f32 {
        if distance > self.max_radius { return 0.; }
        let x = ((distance - self.min_radius) / (self.max_radius - self.min_radius)).clamp(0., 1.);
        let Some([p1, p2]) = self.falloff else {
            return self.max_damage + (self.min_damage - self.max_damage) * x;
        };
        let bezier = |t: f32, a: f32, b: f32, c: f32, d: f32| {
            let s = 1. - t;
            s * s * s * a + 3. * s * s * t * b + 3. * s * t * t * c + t * t * t * d
        };
        // The control points' distances increase, so the parameter for `x` is found by bisection.
        let (mut low, mut high) = (0f32, 1f32);
        for _ in 0..24 {
            let mid = (low + high) / 2.;
            if bezier(mid, 0., p1[0], p2[0], 1.) < x { low = mid } else { high = mid }
        }
        self.max_damage * bezier((low + high) / 2., 1., p1[1], p2[1], self.min_damage / self.max_damage)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Firebomb {
    pub patch_radius: f32,
    pub patch_damage: u32,
    pub tick_ms: u64,
    pub burn_ms: u64,
}

/// The graph's CreatePulse node waits for the server to create each pulse.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pulse {
    pub variables: PulseVariables,
    pub node: i32,
    pub interval_ms: u64,
    pub radius: f32,
    /// Shows hostile players inside the radius that a pulse detected them.
    pub warning_script: Id,
}

/// Network-variable indices declared by the pulsing deployment graph.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PulseVariables {
    pub duration: i32,
    pub range: i32,
    pub cooldown: i32,
    pub interval: i32,
}

/// A held shield's native mod. Other clients learn of the shield through RShared_ShieldState.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeldShield {
    pub module: Id,
    pub health: f32,
    /// What a client names as the hit body part of a shot that struck the shield.
    pub body_part: Id,
}

/// A talent-rule status on the ability's user, shown to every client that sees that user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelfStatus {
    /// A native talent action, with a graph when the action needs scripted effects.
    pub status_action: Id,
    pub status_script: Option<Id>,
    #[serde(default)]
    pub blocks_fire: bool,
    #[serde(default)]
    pub blocks_melee: bool,
}

/// A healing status the impact graph's AreaOfEffect applies around its user.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AreaHeal {
    /// A dummy talent action and the status graph; health belongs to the server.
    pub status_action: Id,
    pub status_script: Id,
    pub radius: f32,
    pub height: f32,
    pub heal_per_tick: f32,
    pub tick_ms: u64,
    pub duration_ms: u64,
    /// The area keeps renewing the status on players it covers.
    pub refreshes: bool,
    pub cancelled_by_damage: bool,
    pub ends_at_full_health: bool,
    /// The passive ProximityHeal rule blacklists this healing status.
    pub suppresses_proximity_heal: bool,
    /// Other players run the status graph too: it draws third-person effects on the healed player.
    #[serde(default)]
    pub observers_run_graph: bool,
    /// Raises maximum health while the status lasts and fills it as it starts.
    pub health_bonus: Option<HealthBonus>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthBonus {
    pub attribute: Id,
    pub amount: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PredictedObject {
    pub type_id: u32,
    pub spawn_node: i32,
    /// The maximum health of a spawn definition with a health component; the client reads one in any case.
    #[serde(default)]
    pub health: Option<u16>,
    /// An object immune to EMP damage whose graph deals this much itself per EMP (Drone Swarm's
    /// `Ultra006_EMPDamage`); other EMPs destroy objects outright.
    #[serde(default)]
    pub emp_damage: Option<u16>,
}

/// The score event the device's graph awards its destroyer (`AddScoreToPlayer`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum DestroyedScore { TurretDestroyed, ShieldDestroyed, DroneDestroyed, SkillDestroyed }

/// A thrown device that becomes an owned NPC for a limited time.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeployedNpc {
    /// Inherited by the deployment graph as its HUD resource.
    pub equip_script: Id,
    pub deploy_script: Id,
    pub npc_template: Id,
    /// The deployment graph's SpawnNPC node, which receives the spawned UID.
    pub spawn_node: i32,
    /// The thrown device's flight is a graph the client starts itself: its instance is the throw's
    /// first object ID, which a plain throw leaves null.
    #[serde(default)]
    pub trajectory_graph: bool,
    /// The SpawnNPC node runs in the deployment graph's first native child, not in the graph itself.
    #[serde(default)]
    pub spawn_in_child: bool,
    /// No timed expiry for a device that remains until destruction.
    pub lifetime_ms: Option<u64>,
    /// The native cooldown, which starts when the deployment ends.
    pub cooldown_ms: u64,
    pub max_flight_ms: i64,
    /// Keep the thrown model through its authored post-impact lifetime before creating the NPC.
    #[serde(default)]
    pub spawn_delay_ms: u64,
    /// The projectile's `myAlignWithHitNormalOnEnd` setting, used to orient synthetic bot landings.
    #[serde(default)]
    pub align_landing_to_surface: bool,
    /// The deployment graph's offset of the NPC from the impact point.
    pub spawn_height: f32,
    pub max_health: u16,
    pub base_health: u16,
    /// EMP-immune drones freeze for the disruption duration instead of taking device damage.
    #[serde(default)]
    pub emp_stun: bool,
    pub health_attribute: Id,
    pub destroyed_score: DestroyedScore,
    pub hitboxes: [RangeHitbox; 3],
    pub area_heal: Option<AreaHeal>,
    /// Runs on the NPC once the deployment graph's area exists. That area is local to the owner's
    /// client, so other clients get this script from the server.
    pub remote_script: Option<Id>,
    pub replicated: Option<ReplicatedMetadata>,
    pub spiderbot: Option<Spiderbot>,
    /// Stops hostile fire for its team: the damage it takes scores Blocking for whoever controls it.
    #[serde(default)]
    pub blocking: bool,
    pub incinerator: Option<Incinerator>,
    pub turret: Option<Turret>,
    pub catcher: Option<Catcher>,
    pub flying_turret: Option<FlyingTurret>,
    pub legion: Option<Legion>,
    /// Server waits in the spawning graph, answered in order once the NPC links. Spiderbot's client passes its
    /// `SpawnNPC` node only after the first and starts the HUD's time-left bar (`SetSkillUIDuration`) after the second.
    pub link_waits: Option<[i32; 2]>,
    pub recall: Option<Recall>,
}

/// The owner takes the device back by holding the ability button.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Recall {
    /// The deployment graph's `CancelSkill` node.
    pub node: i32,
    /// The shorter cooldown of a Legion that has not found a target yet (`Skill019_CooldownRecall`).
    pub idle_cooldown_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Legion {
    pub arm_ms: u64,
    pub detect_radius: f32,
    pub speed: f32,
    pub acceleration: f32,
    pub trigger_radius: f32,
    pub chase_ms: u64,
    /// Height above the target's feet it flies at (the NPC's `myAgentPositionHeightAboveNavmesh`).
    pub flight_height: f32,
    /// The deploy graph's `flightHeight`: how far it climbs on lock-on, less `ceilingDrop` under a ceiling.
    pub pop_up_height: f32,
    pub ceiling_drop: f32,
    /// Network ID of replicated Bool `BattleCat/Skill019_DetectedEnemies`; every client's deploy graph shows
    /// the detonation warning while it is true.
    pub detected_metadata: i32,
    pub detonate_script: Id,
    pub blast: Blast,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlyingTurret {
    pub distance: f32,
    pub speed: f32,
    pub acceleration: f32,
    pub wall_padding: f32,
    /// The network ID of `Skill018_IsMoving`: true on the way out, false once it hovers.
    pub moving_metadata: i32,
    pub evasion: Evasion,
}

/// How a flying turret moves between points around the end of its flight (`CalculateHoverMechEvasionPoints`).
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Evasion {
    /// A point's distance from the end of the flight, the least one a wall may leave, and the room kept to that wall.
    pub reach: f32,
    pub min_reach: f32,
    pub padding: f32,
    /// Without a target it drifts at this speed.
    pub drift_speed: f32,
    /// With one it darts from point to point and waits in between.
    pub dart_speed: f32,
    pub dart_acceleration: f32,
    pub dart_deceleration: f32,
    pub dart_pauses_ms: [u64; 5],
    /// How long after losing its target it goes on darting.
    pub lose_target_ms: u64,
}

/// Active Defense System (`skill017`) catcher parameters on a deployed NPC.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Catcher {
    pub radius: f32,
    pub max_catches: u32,
    #[serde(default)]
    pub kill_on_hijack: bool,
}

/// GS-Kommando's Shock Wire (`skill016`): ground-placed electric barrier with spool charges.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShockWire {
    pub equip_script: Id,
    pub deploy_script: Id,
    pub effect_script: Id,
    pub status_action: Id,
    pub status_script: Id,
    pub spawn_info: Id,
    pub wait_node: i32,
    pub object: SkillObject,
    pub max_active: usize,
    pub max_spools: u32,
    pub cooldown_ms: u64,
    pub radius: f32,
    pub height: f32,
    pub tick_ms: u64,
    pub tick_damage: u32,
    pub status_ms: u64,
    pub destroyed_score: DestroyedScore,
    #[serde(default)]
    pub affects_allies: bool,
}


/// The NPC weapon item's damage model.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TurretDamage {
    /// `myDamageMax` up to `myRangeOptimal`, falling linearly to `myDamageMin` at `myRangeLong`.
    #[serde(rename_all = "camelCase")]
    Falloff { max: f32, min: f32, optimal_range: f32, long_range: f32 },
    /// `myUseShortMediumLongRange`: `myDamageShort/Medium/LongRange` up to each band's range, none beyond.
    Bands { damage: [f32; 3], ranges: [f32; 3] },
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Turret {
    pub range: f32,
    pub damage: TurretDamage,
    pub tick_ms: u64,
    pub acquire_ms: u64,
    pub spread_degrees: f32,
    pub max_rotation_degrees: f32,
    pub rotation_acceleration_degrees: f32,
    /// The aim profile's braking. When set, the aim has a real rotational velocity in yaw and pitch, so it lags
    /// behind whatever changes direction; 0 keeps a yaw-only gun that stays at speed until it changes target.
    #[serde(default)]
    pub rotation_deceleration_degrees: f32,
    pub firing_angle_degrees: f32,
    /// Optional NPC weapon item (`myPrimaryWeapons`) bound on link for firing visuals and tracers.
    #[serde(default)]
    pub weapon_item: Option<Id>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Incinerator {
    pub range: f32,
    pub speed: f32,
    pub acceleration: f32,
    pub proxy_template: Id,
    pub proxy_node: i32,
    /// The graph's `DoMultiRayCast` result: hit, entity, position, sent by the owner's client every 100 ms.
    pub impact_node: i32,
    pub proxy_script: Id,
    pub flame_script: Id,
    /// Replicated `BattleCat/DroneStrike_IsMoving`: the flame graph spawns fire patches only while it is true.
    pub moving_metadata: i32,
    /// Replicated `BattleCat/ProxyEntity_BoundSkill` on the proxy: its graph starts the flame graph once
    /// this names an agent within 10 m.
    pub bound_metadata: i32,
    /// Replicated `BattleCat/DroneStrike_ProxyEntity` on the drone.
    pub proxy_metadata: i32,
    /// `flamethrower_drone_fire_patch`, which the proxy's flame graph waits for the server to start.
    pub patch_script: Id,
    pub patch_interval_ms: u64,
    pub patch_duration_ms: u64,
    pub patch_radius: f32,
    pub patch_damage: u32,
    pub patch_tick_ms: u64,
    pub burn_ms: u64,
}

/// DedSec's Spiderbot in its `v2` form (`spiderbotv2` switch): a drone that follows its owner and
/// disrupts hostile players and devices around it with an EMP area while it lives.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Spiderbot {
    /// `FastPotato - Sprint` ideal speed, m/s.
    pub speed: f32,
    /// The behavior stops when the owner is this close and otherwise runs to a point `follow_distance` from them.
    pub stop_distance: f32,
    pub follow_distance: f32,
    /// `Skill020_Radius_Final` of the EMP area, which ticks every `pulse_interval_ms`.
    pub pulse_radius: f32,
    pub pulse_interval_ms: u64,
    /// The `Disrupt` status the area applies: its talent action, status graph and `Disrupt_Duration_Final`.
    pub disrupt_action: Id,
    pub disrupt_script: Id,
    pub disrupt_ms: u64,
}

/// Network IDs of the replicated metadata a deployment graph sets on its NPC. The owner's client
/// sets them itself; other clients receive them from the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplicatedMetadata {
    pub deployed: i32,
    pub number_in_radius: i32,
}

/// An ultimate the client equips and the server drains over its duration.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EquippedTimed {
    /// The equip graph's `FiredWeapon` / `FiredWeaponEnded` listeners each wait for the server (Killstar's
    /// 32015 / 32016); unanswered, the client gives up after about 5 s and puts the weapon away.
    #[serde(default)]
    pub fire_waits: Option<FireWaits>,
    pub equip_script: Id,
    pub duration_ms: u64,
    pub charge: i32,
    /// Purifier and Killstar pause their duration until the first accepted shot.
    #[serde(default)]
    pub starts_on_fire: bool,
    pub flame: Option<Flame>,
    /// The child graph's object, when the ultimate has one.
    pub object: Option<SkillObject>,
    pub detection: Option<Detection>,
    pub teleport: Option<Teleport>,
    pub health_ammo: Option<HealthAmmo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthAmmo {
    pub per_round: f32,
    pub heal_per_second: f32,
    pub heal_delay_ms: u64,
    pub overheat_heal_delay_ms: u64,
    /// The equip graph's `LastBulletOfAClip` applies this status (`Ultra009_Lockout`) once the round leaves
    /// the user at the overheat threshold; the client only asks, the server applies it. Its graph overheats
    /// the weapon for `overheatMs`.
    #[serde(default)]
    pub overheat: Option<SelfStatus>,
    #[serde(default)]
    pub overheat_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FireWaits {
    pub started: i32,
    pub ended: i32,
}

/// Ultra008: the client's `ValidateTargetEntitiesNode` names a crosshair target; the server accepts a hostile,
/// visible soldier within `range`, and the user dashes to it and deals `damage`.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Teleport {
    pub validate_node: i32,
    pub range: f32,
    pub damage: f32,
    /// DashToTarget's speed input (m/s); the damage lands when the dash would arrive.
    #[serde(default = "default_dash_speed")]
    pub dash_speed: f32,
}

fn default_dash_speed() -> f32 { 50. }

/// An ultimate weapon whose shot damages every enemy within `radius` of the shooter
/// (`AreaOfEffectFireEvent`), at most once per `interval_ms` (its RPM).
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AreaWeapon {
    pub damage: f32,
    pub radius: f32,
    pub interval_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectileWeapon {
    pub rounds: u32,
    pub interval_ms: u64,
    pub shot_elapsed_ms: u64,
    pub speed: f32,
    pub acceleration: f32,
    pub acceleration_ms: u64,
    pub mass: f32,
    pub radius: f32,
    pub lifetime_ms: u64,
    pub damage: f32,
    pub min_damage: f32,
    pub damage_per_bounce: f32,
    pub max_bounces: u32,
    pub arming_distance: f32,
    /// Present for a skill weapon; absent for an ultimate.
    pub cooldown_ms: Option<u64>,
    /// The graphs the client starts for each round (`myTrajectorySkillScript`, `myImpactSkillScript`);
    /// the server acknowledges their predicted instances.
    #[serde(default)]
    pub round_scripts: [Id; 2],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Flame {
    pub radius: u32,
    pub angle_degrees: u32,
    pub damage: u32,
    pub tick_ms: u64,
    pub burn_ms: u64,
    pub burn_damage: u32,
    pub burn_tick_ms: u64,
}

/// Reveals hostile players in range for as long as the ultimate runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Detection {
    /// CreatePulse in the equipment graph's first independently started child.
    pub pulse_node: i32,
    /// `PulseType`: the HUD names the source from it.
    pub pulse_type: i32,
    pub radius: u32,
    pub interval_ms: u64,
}

/// A skill whose deployment graph the client starts itself.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeployedField {
    pub equip_script: Id,
    pub deploy_script: Id,
    /// Start flags of the client's own deployment.
    pub flags: u8,
    pub duration_ms: u64,
    /// A networked position the original server computed for the client (Drone Swarm's spike).
    #[serde(default)]
    pub spawn_position: Option<SpawnPosition>,
    #[serde(flatten)]
    pub effect: FieldEffect,
}

/// The deploy graph's server branch places its object `distance` in front of the user, on the floor, and
/// syncs the position to its networked `variables`: Drone Swarm spawns the spike at one and centres the
/// area and its drone VFX on the other.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpawnPosition {
    pub variables: [i32; 2],
    pub distance: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(untagged, rename_all_fields = "camelCase")]
pub enum FieldEffect {
    Healing { activation: FieldActivation, charge: i32, area_heal: AreaHeal },
    Shield { cooldown_ms: u64, shield: HeldShield },
    Lockout { charge: i32, lockout: Lockout },
    ShockPunch { cooldown_ms: u64, shock_punch: ShockPunch },
    Damage { charge: Option<i32>, cooldown_ms: Option<u64>, area_damage: AreaDamage, object: Option<PredictedObject>, activation: Option<FieldActivation> },
    /// An ability whose deployment graph runs entirely in its user's client; the server times the use and its cooldown.
    /// Ending the graph from outside skips its own cleanup, which `cleanup_action` (a status it listens for) runs.
    Timed { cooldown_ms: u64, cleanup_action: Id },
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShockPunch {
    /// The deploy graph's holster animation choice, which its server branch made from the AoE result.
    #[serde(default)]
    pub animation: Option<PunchAnimation>,
    pub delay_ms: u64,
    pub height: f32,
    pub offset: [f32; 3],
    pub emp: Lockout,
    pub device_damage: f32,
    pub stun: SelfStatus,
    pub stun_ms: u64,
    pub stun_actions: [StunAction; 7],
}

/// `AnimationVariant` for the client's `WaitForSource` node: Reward (1) when the punch hit at least
/// `rewardHits` entities, otherwise Lucky (2) with `luckyChance`, else Default (0).
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PunchAnimation {
    pub node: i32,
    pub reward_hits: usize,
    pub lucky_chance: f32,
}

impl PunchAnimation {
    /// The variant for `hits` entities, with `roll` uniform in [0, 1).
    pub fn variant(self, hits: usize, roll: f32) -> i32 {
        if hits >= self.reward_hits { 1 } else if roll <= self.lucky_chance { 2 } else { 0 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StunAction {
    pub action: Id,
    pub duration_ms: u64,
    #[serde(default)]
    pub blocks_fire: bool,
    #[serde(default)]
    pub blocks_melee: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AreaDamage {
    #[serde(default)]
    pub offset: [f32; 3],
    pub radius: f32,
    pub height: f32,
    pub damage: f32,
    pub tick_ms: u64,
    pub delay_ms: u64,
    pub status: SelfStatus,
    pub status_ms: u64,
    pub tech_targeted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldActivation {
    pub deploy_node: i32,
    pub timeout_ms: u64,
    /// The activation graph caps health at maximum + the field bonus - this margin.
    pub minimum_health_margin: i32,
}

/// The expanding sweep of an ultimate that disrupts hostile players: each one it reaches gets the
/// HUD-disruption status and loses what they have running, and hostile devices it reaches are destroyed.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Lockout {
    /// The status's dummy talent action and graph.
    pub status_action: Id,
    pub status_script: Id,
    /// The healing status the disrupted graph cures every tick; it cannot be gained while locked out.
    pub cures_healing: Id,
    /// The sweep begins this long after the use, once the animation has played, and grows linearly.
    pub delay_ms: u64,
    pub sweep_ms: u64,
    /// `Ultra007_Radius` at the end of the sweep.
    pub radius: f32,
    /// `Ultra007_AffectedDuration`.
    pub status_ms: u64,
}

/// A skill object that a child graph of the equipment graph waits for, such as the Aegis dome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillObject {
    /// The child graph, which the equipment graph starts on the server (StartOnServerSyncToClient).
    pub script: Id,
    /// SkillObjectTypeId of the child graph's RequestSpawnSkillObject node.
    pub type_id: u32,
    pub spawn_node: i32,
    /// Maximum health of the object's definition; the client starts the object at the sent value.
    pub health: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct Spawn {
    pub position: [f32; 3],
    pub angle: f32,
}

/// The map that hosts the Practice Zone and its entry spawn after the loadout menu.
#[derive(Debug, Clone, PartialEq)]
pub struct PracticeZone {
    pub map: Id,
    pub spawn: Spawn,
    pub refill_script: Id,
    pub stations: Vec<PracticeStation>,
    pub range_targets: HashMap<Id, RangeTarget>,
    pub range_hitboxes: Vec<RangeHitbox>,
    pub challenge_targets: Vec<ChallengeTarget>,
    pub silhouette_hitboxes: HashMap<Id, Vec<RangeHitbox>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RangeTarget {
    pub npc: Id,
    pub faction: Id,
    pub spawn: Spawn,
    pub max_health: i32,
    pub reset_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub struct RangeHitbox {
    pub part: TargetPart,
    pub center: [f32; 3],
    pub size: [f32; 3],
    pub rotation: [f32; 3],
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ChallengeTarget {
    pub prop: Id,
    #[serde(flatten)]
    pub definition: RangeTarget,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TargetPart {
    Head, Body, Legs, UpperBody, MiddleBody, LowerBody,
    UpperArms, LowerArms, UpperLegs, LowerLegs, LeftFoot, RightFoot, LeftHand, RightHand, RightLeg,
}

impl TargetPart {
    pub fn damage_index(self) -> usize {
        match self {
            Self::Head => 0, Self::Body => 1, Self::UpperBody => 2, Self::MiddleBody => 3,
            Self::LowerBody => 4, Self::UpperArms => 6, Self::LowerArms => 7,
            Self::Legs | Self::RightLeg => 8, Self::UpperLegs => 9, Self::LowerLegs => 10,
            Self::LeftHand | Self::RightHand => 11,
            Self::LeftFoot | Self::RightFoot => 12,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct PracticeStation {
    pub owner: Id,
    pub kind: i32,
    pub volume: PracticeVolume,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "shape", rename_all = "camelCase")]
pub enum PracticeVolume {
    Box { center: [f32; 3], size: [f32; 3] },
    Polygon { origin: [f32; 3], height: f32, points: Vec<[f32; 2]> },
}

impl PracticeVolume {
    pub fn contains(&self, position: [f32; 3]) -> bool {
        match self {
            Self::Box { center, size } => (0..3).all(|axis| (position[axis] - center[axis]).abs() <= size[axis] * 0.5),
            Self::Polygon { origin, height, points } => {
                if position[1] < origin[1] || position[1] > origin[1] + height { return false; }
                let [x, z] = [position[0] - origin[0], position[2] - origin[2]];
                let mut inside = false;
                let mut a = points.last().expect("validated polygon");
                for b in points {
                    if (a[1] > z) != (b[1] > z) && x < (b[0] - a[0]) * (z - a[1]) / (b[1] - a[1]) + a[0] {
                        inside = !inside;
                    }
                    a = b;
                }
                inside
            }
        }
    }
}

/// An ability, ultimate or gadget. Unknown modules and unreconstructed mechanics are absent.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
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
    /// The default preset loadouts.
    pub loadouts: Vec<Loadout>,
    /// Those a mode's rules offer instead.
    pub rule_loadouts: Vec<Loadout>,
    ammo: HashMap<Id, Ammo>,
    weapon_groups: HashMap<Id, WeaponGroup>,
    /// `myFireEvents` index of `ThrowableFireEvent` (`WeaponDrop`) per loadout weapon.
    drop_variants: HashMap<Id, u8>,
    /// Accepted tags per socket index; an empty set is an untyped socket.
    sockets: HashMap<Id, SocketEntry>,
    attachments: HashMap<Id, Attachment>,
    abilities: HashMap<Id, Ability>,
    pub bots: Bots,
}

/// Player bots: allies fill teams that have players, heroes a team without, and their skill levels.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Bots {
    /// A bot's profile is this prefix, four hex digits of its name index (`Bots::name`) and eight of a counter;
    /// the proxy's profile cache reads the name back from it.
    pub profile_prefix: String,
    pub allies: BotAllies,
    pub heroes: Vec<BotHero>,
    pub weapons: BotWeapons,
    pub difficulties: BotDifficulties,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotWeapons {
    pub primaries: Vec<BotWeapon>,
    pub secondaries: Vec<BotWeapon>,
    pub gadgets: Vec<Id>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotWeapon {
    #[allow(dead_code)]
    pub name: String,
    pub item: Id,
    pub weak: Vec<Id>,
    pub medium: Vec<Id>,
    pub strong: Vec<Id>,
}

impl Bots {
    /// Ally names first, then hero names.
    pub fn name(&self, index: usize) -> &str {
        self.allies.names.get(index).unwrap_or_else(|| &self.heroes[index - self.allies.names.len()].look.name)
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotAllies {
    pub names: Vec<String>,
    pub loadouts: Vec<Id>,
    /// How many allies of one team may share a look.
    pub max_per_team: usize,
    pub profiles: Vec<BotLook>,
}

/// A bot's faction and character in the outfit it wears.
#[derive(Debug, Deserialize)]
pub struct BotLook {
    pub name: String,
    pub faction: i32,
    pub character: Id,
    pub outfit: Id,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotHero {
    #[serde(flatten)]
    pub look: BotLook,
    pub loadout: Id,
}

#[derive(Debug, Deserialize)]
pub struct BotDifficulties {
    pub weak: BotDifficulty,
    pub medium: BotDifficulty,
    pub strong: BotDifficulty,
}

/// The original difficulty profile's aim and combat values; pairs are heading and pitch in degrees, times are seconds.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BotDifficulty {
    pub aim_spring: [f32; 2],
    pub aim_damper: [f32; 2],
    pub max_aim_angular_velocity: f32,
    /// How long one aim error holds before the bot picks another.
    pub imperfect_target_duration: f32,
    /// The aim error shrinks from `worst_aim` to `best_aim` over this time on one target.
    pub max_aim_time: f32,
    pub best_aim: [f32; 2],
    pub worst_aim: [f32; 2],
    /// Seconds of target movement the aim leads by; negative leads by nothing.
    pub anticipation: f32,
    pub shoot_hesitation: f32,
    pub shoot_reaction: f32,
    pub angles_to_shoot: [f32; 2],
    pub angles_to_stop_shoot: [f32; 2],
    pub combat_pause_likelihood: f32,
    pub combat_pause: f32,
    pub head_aim: f32,
    pub min_range_for_headshot: f32,
    /// Base perception delay (seconds) before a newly visible enemy in the centre of view is noticed.
    #[serde(default)]
    pub perception_delay: f32,
    /// Multiplier on `perception_delay` at the vision cone's periphery and long range.
    #[serde(default = "default_one")]
    pub periphery_multiplier: f32,
    /// Shorter perception delay (seconds) when re-acquiring an enemy seen moments ago.
    #[serde(default)]
    pub reacquire_delay: f32,
    /// Reaction delay (seconds) before turning toward an attacker who shot the bot from outside awareness.
    #[serde(default)]
    pub surprise_reaction: f32,
}

fn default_one() -> f32 { 1. }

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
        self.loadouts.iter().chain(&self.rule_loadouts).find(|loadout| loadout.id == id)
    }

    pub fn ammo(&self, item_type: Id) -> Option<Ammo> {
        self.ammo.get(&item_type).copied()
    }

    /// The group of a loadout weapon; gadgets and ability weapons have none.
    pub fn weapon_group(&self, item_type: Id) -> Option<WeaponGroup> {
        self.weapon_groups.get(&item_type).copied()
    }

    /// The `myFireEvents` index of `ThrowableFireEvent` (`WeaponDrop`) for a loadout weapon.
    pub fn drop_variant(&self, item_type: Id) -> Option<u8> {
        self.drop_variants.get(&item_type).copied()
    }

    pub fn ability(&self, item_type: Id) -> Option<&Ability> {
        self.abilities.get(&item_type)
    }

    pub fn default_modifiers(&self, weapon: Id) -> &[Id] {
        self.sockets.get(&weapon).map_or(&[], |entry| entry.default_modifiers.as_slice())
    }

    /// How many of `modifiers` are attachments rather than parts the weapon always has.
    pub fn fitted(&self, weapon: Id, modifiers: &[Id]) -> usize {
        modifiers.iter().filter(|modifier| !self.default_modifiers(weapon).contains(modifier)).count()
    }

    /// Whether a weapon fitted with `modifiers` fires suppressed, through an attachment or its own barrel.
    pub fn suppressed(&self, weapon: Id, mut modifiers: impl Iterator<Item = Id>) -> bool {
        self.sockets.get(&weapon).is_some_and(|entry| entry.name.contains("suppressor"))
            || modifiers.any(|modifier| self.attachments.get(&modifier).is_some_and(|attachment| attachment.name.contains("suppressor")))
    }

    /// The attachment's socket index on the weapon, if exactly one socket fits.
    pub fn socket(&self, weapon: Id, modifier: Id) -> Option<(i32, &Attachment)> {
        let attachment = self.attachments.get(&modifier)?;
        let mut fitting = self.sockets.get(&weapon)?.sockets.iter().enumerate()
            .filter(|(_, tags)| !tags.is_disjoint(&attachment.tags));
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
    stations: Vec<PracticeStation>,
    range_targets: HashMap<Id, RangeTarget>,
    range_hitboxes: Vec<RangeHitbox>,
    challenge_targets: Vec<ChallengeTarget>,
    silhouette_hitboxes: HashMap<Id, Vec<RangeHitbox>>,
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
    #[serde(rename = "meleeSpecialDamage", default)]
    melee_special_damage: Option<u16>,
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
    /// 0 is female.
    gender: u8,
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
    weapon_group: Option<WeaponGroup>,
    drop_variant: Option<u8>,
}

#[derive(Deserialize)]
struct AttachmentFile {
    weapons: HashMap<Id, SocketEntry>,
    mods: HashMap<Id, Attachment>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SocketEntry {
    name: String,
    sockets: Vec<HashSet<u32>>,
    #[serde(default)]
    default_modifiers: Vec<Id>,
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
    for station in &maps.practice_zone.stations {
        let valid = match &station.volume {
            PracticeVolume::Box { center, size } => center.iter().all(|n| n.is_finite())
                && size.iter().all(|n| n.is_finite() && *n > 0.),
            PracticeVolume::Polygon { origin, height, points } => origin.iter().all(|n| n.is_finite())
                && height.is_finite() && *height > 0. && points.len() >= 3
                && points.iter().flatten().all(|n| n.is_finite()),
        };
        anyhow::ensure!(valid && matches!(station.kind, 0 | 2 | 3 | 13), "invalid Practice station volume or data type");
    }
    anyhow::ensure!(maps.practice_zone.stations.iter().filter(|station| station.kind == 2).count() == 1,
        "Practice requires one classic firing-range station");
    for build in crate::build::all() {
        for prop in &build.practice.range_targets {
            anyhow::ensure!(maps.practice_zone.range_targets.contains_key(prop), "missing Practice target definition");
        }
    }
    for entry in &maps.practice_zone.challenge_targets {
        anyhow::ensure!(entry.prop != Id::NULL && maps.practice_zone.silhouette_hitboxes.contains_key(&entry.definition.npc),
            "missing silhouette prop or hitboxes");
    }
    for target in maps.practice_zone.range_targets.values()
        .chain(maps.practice_zone.challenge_targets.iter().map(|entry| &entry.definition)) {
        anyhow::ensure!(target.npc != Id::NULL && target.faction != Id::NULL
            && target.spawn.position.iter().all(|n| n.is_finite()) && target.spawn.angle.is_finite()
            && target.max_health > 0 && target.reset_ms > 0, "invalid Practice target definition");
    }
    for hitboxes in std::iter::once(&maps.practice_zone.range_hitboxes).chain(maps.practice_zone.silhouette_hitboxes.values()) {
        anyhow::ensure!(!hitboxes.is_empty(), "missing Practice target hitboxes");
        for hitbox in hitboxes {
            anyhow::ensure!(hitbox.center.iter().chain(&hitbox.rotation).all(|n| n.is_finite())
                && hitbox.size.iter().all(|n| n.is_finite() && *n > 0.), "invalid Practice target hitbox");
        }
    }
    let practice_zone = PracticeZone { map: practice_map, spawn: maps.practice_zone.spawn,
        refill_script: maps.practice_zone.refill_script, stations: maps.practice_zone.stations,
        range_targets: maps.practice_zone.range_targets, range_hitboxes: maps.practice_zone.range_hitboxes,
        challenge_targets: maps.practice_zone.challenge_targets, silhouette_hitboxes: maps.practice_zone.silhouette_hitboxes };
    let factions: HashMap<i32, Faction> = read::<FactionFile>(&folder.join("factions.json"))?.factions.into_iter().map(|entry| (entry.faction, Faction {
        abilities: entry.abilities.iter().map(|ability| ability.id).collect(),
        ultimate: entry.ultimate.id,
        talents: entry.talents,
        melee_special_damage: entry.melee_special_damage,
    })).collect();
    let characters: HashMap<Id, Character> = read::<CharacterFile>(&folder.join("characters.json"))?.characters.into_iter().map(|entry| (entry.id, Character {
        faction: entry.faction,
        female: entry.gender == 0,
        default_outfit: entry.default_outfit.map(|outfit| outfit.id),
    })).collect();
    let weapon = |weapon: Named, modifiers: Vec<Named>| LoadoutWeapon {
        item_type: weapon.id,
        modifiers: modifiers.iter().map(|modifier| modifier.id).collect(),
    };
    let presets = |file: &str| anyhow::Ok(read::<LoadoutFile>(&folder.join(file))?.loadouts.into_iter().map(|entry| Loadout {
        id: entry.id,
        primary: weapon(entry.primary, entry.primary_modifiers),
        secondary: weapon(entry.secondary, entry.secondary_modifiers),
        gadget: entry.gadget.map(|gadget| gadget.id),
    }).collect::<Vec<_>>());
    let (loadouts, rule_loadouts) = (presets("practice-loadouts.json")?, presets("rule-loadouts.json")?);
    let ammo_file = read::<AmmoFile>(&folder.join("weapons/ammo.json"))?;
    let weapon_groups = ammo_file.weapons.iter()
        .filter_map(|(&item_type, entry)| Some((item_type, entry.weapon_group?))).collect();
    let drop_variants = ammo_file.weapons.iter()
        .filter_map(|(&item_type, entry)| Some((item_type, entry.drop_variant?))).collect();
    let ammo = ammo_file.weapons.into_iter()
        .map(|(item_type, entry)| (item_type, Ammo { clip: entry.clip_size, reserve: entry.reserve })).collect();
    let attachments: AttachmentFile = read(&folder.join("weapons/attachments.json"))?;
    let mut abilities = HashMap::new();
    for ability in read_folder::<Ability>(&folder.join("abilities"))?.into_iter().chain(read_folder(&folder.join("gadgets"))?) {
        if let Some(Mechanic::DeployedNpc(npc)) = ability.mechanic {
            anyhow::ensure!(npc.max_health > 0 && npc.base_health > 0 && npc.health_attribute != Id::NULL,
                "invalid deployed NPC health definition");
        }
        anyhow::ensure!(abilities.insert(ability.item, ability).is_none(), "{} is described twice", ability.item.to_guid());
    }
    let bots: Bots = read(&folder.join("bots.json"))?;
    let preset = |loadout: &Id| loadouts.iter().any(|known: &Loadout| known.id == *loadout);
    let worn = |look: &BotLook| characters.get(&look.character).is_some_and(|character| character.faction == look.faction)
        && factions.contains_key(&look.faction) && look.outfit != Id::NULL;
    anyhow::ensure!(!bots.allies.names.is_empty() && !bots.allies.profiles.is_empty() && bots.allies.max_per_team > 0
        && !bots.allies.loadouts.is_empty() && bots.allies.loadouts.iter().all(preset), "bot allies need names, looks and preset loadouts");
    for look in bots.allies.profiles.iter().chain(bots.heroes.iter().map(|hero| &hero.look)) {
        anyhow::ensure!(worn(look), "bot look {} has no character of its faction", look.name);
    }
    for hero in &bots.heroes {
        anyhow::ensure!(preset(&hero.loadout), "bot hero {}'s loadout is not a preset loadout", hero.look.name);
    }
    anyhow::ensure!(bots.allies.names.len() + bots.heroes.len() <= 0x1_0000, "bots need at most 65536 names");
    let content = Content {
        maps: maps.maps,
        practice_zone,
        factions,
        characters,
        loadouts,
        rule_loadouts,
        ammo,
        weapon_groups,
        drop_variants,
        sockets: attachments.weapons,
        attachments: attachments.mods,
        abilities,
        bots,
    };
    for (&weapon, entry) in &content.sockets {
        let mut used = HashSet::new();
        for &modifier in &entry.default_modifiers {
            let (socket, _) = content.socket(weapon, modifier)
                .with_context(|| format!("default attachment {} has no unique socket on weapon {}", modifier.to_guid(), weapon.to_guid()))?;
            anyhow::ensure!(used.insert(socket), "weapon {} has two default attachments in socket {socket}", weapon.to_guid());
        }
    }
    Ok(content)
}

static CONTENT: OnceLock<Content> = OnceLock::new();

/// Each explosive ability a build runs needs that build's blast values.
pub fn check_build(build: &crate::build::Build) -> anyhow::Result<()> {
    for &item in &build.ability_mechanics {
        let explodes = match get().ability(item).and_then(|ability| ability.mechanic) {
            Some(Mechanic::ThrownImpact(grenade)) => matches!(grenade.effect, GrenadeEffect::Blast | GrenadeEffect::Mine(_) | GrenadeEffect::C4(_)),
            Some(Mechanic::ThrownScript(thrown)) => thrown.firebomb.is_some(),
            Some(Mechanic::DeployedNpc(npc)) => npc.incinerator.is_some(),
            _ => false,
        };
        anyhow::ensure!(!explodes || build.blasts.contains_key(&item), "build {} has no blast for ability {}", build.name, item.to_guid());
        let smokes = matches!(get().ability(item).and_then(|ability| ability.mechanic),
            Some(Mechanic::ThrownImpact(grenade)) if matches!(grenade.effect, GrenadeEffect::Smoke(_)));
        anyhow::ensure!(!smokes || build.smoke_clouds.contains_key(&item), "build {} has no smoke cloud for ability {}", build.name, item.to_guid());
    }
    for &item in &build.ability_mechanics {
        let turret = matches!(get().ability(item).and_then(|ability| ability.mechanic), Some(Mechanic::DeployedNpc(npc)) if npc.turret.is_some());
        anyhow::ensure!(!turret || build.turret_acquire_metadata.is_some(), "build {} has no turret acquire metadata", build.name);
    }
    for map in &build.matchmaking.maps {
        for volume in map.loading.iter().flat_map(|loading| &loading.healing_volumes) {
            anyhow::ensure!(get().ability(volume.ability).and_then(|ability| ability.mechanic?.area_heal()).is_some_and(|heal| heal.refreshes),
                "build {} map {} heals with {}, which leaves no renewing healing area", build.name, map.key, volume.ability.to_guid());
        }
    }
    for item in build.projectile_weapons.keys() {
        anyhow::ensure!(build.ability_mechanics.contains(item) && matches!(get().ability(*item).and_then(|ability| ability.mechanic),
            Some(Mechanic::EquippedTimed(_))), "build {} flies rounds of {}, which is not an equipped ability", build.name, item.to_guid());
    }
    Ok(())
}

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

#[cfg(test)]
pub mod items {
    use crate::wire::Id;

    pub const MAG_BARRIER: Id = Id { low: 0x2736_EF8C_5E72_F0C5, high: 0x0003_224B_F992_71FD };
    pub const AEGIS: Id = Id { low: 0xD68B_02A4_5F6B_22DD, high: 0x0002_F702_AE7F_DD86 };
    pub const BIOVIDA_BOOST: Id = Id { low: 0x2716_47AA_623A_9163, high: 0x0002_DF77_1263_61F6 };
    pub const FRAG: Id = Id { low: 0x5C42_1F5C_5FCD_F460, high: 0x0002_D876_115C_6466 };

    pub fn grenade() -> super::ThrownImpact {
        let Some(super::Mechanic::ThrownImpact(grenade)) = super::get().ability(FRAG).unwrap().mechanic else { panic!("Frag mechanic") };
        grenade
    }

    pub fn thrown_script() -> super::ThrownScript {
        let Some(super::Mechanic::ThrownScript(thrown)) = super::get().ability(BIOVIDA_BOOST).unwrap().mechanic else { panic!("Biovida Boost mechanic") };
        thrown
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
    fn shock_punch_picks_its_holster_animation_as_the_deploy_graph_does() {
        let Some(Mechanic::DeployedField(field)) = get().ability(guid("E514ACF964F55F5800049ED5172BDADD")).unwrap().mechanic else { panic!("Shock Punch") };
        let FieldEffect::ShockPunch { shock_punch, .. } = field.effect else { panic!("Shock Punch effect") };
        let animation = shock_punch.animation.unwrap();
        assert_eq!((animation.node, animation.reward_hits, animation.lucky_chance), (44411, 4, 0.5));
        assert_eq!(animation.variant(4, 0.), 1, "four or more hits earn the reward variant");
        assert_eq!(animation.variant(3, 0.5), 2, "a lucky roll");
        assert_eq!(animation.variant(0, 0.51), 0);
        let Some(Mechanic::DeployedField(swarm)) = get().ability(guid("2705146762B0FA620002BD559797469A")).unwrap().mechanic else { panic!("Drone Swarm") };
        let FieldEffect::Damage { object: Some(spike), .. } = swarm.effect else { panic!("spike") };
        assert_eq!((spike.health, spike.emp_damage), (Some(500), Some(140)));
    }

    #[test]
    fn every_build_has_the_blasts_of_its_explosive_abilities() {
        let firebomb = guid("2736EF8C61FC79A20002BA8DDD6A19EA");
        for build in [crate::build::season2(), crate::build::season3()] {
            check_build(build).unwrap();
        }
        // S2's graph holds a 110 maximum and no inner radius; S3 reads 100 and 1 m from its attributes.
        assert_eq!(crate::build::season2().blasts[&firebomb].damage(0.), 110.);
        assert_eq!(crate::build::season3().blasts[&firebomb].damage(0.5), 100.);
        // The M79's ExplosionDamageCurve drops steeply past the 1.2 m inner radius and levels out at 60.
        let m79 = crate::build::season3().blasts[&guid("D67852696024474E0002D00AF381C1B0")];
        let damage = [1., 1.2, 1.48, 2.6, 4.].map(|distance| m79.damage(distance).round());
        assert_eq!(damage, [120., 120., 90., 66., 60.]);
        assert_eq!(m79.damage(4.1), 0.);
        // The Frag's CommonExplosion: 140 within 0.75 m, a quarter of that at its 6 m edge, nothing beyond.
        let frag = crate::build::season3().blasts[&items::FRAG];
        assert_eq!([0.5, 6., 6.1].map(|distance| frag.damage(distance)), [140., 35., 0.]);
    }

    #[test]
    fn smoke_clouds_follow_each_builds_impact_graph() {
        let smoke = guid("5C421F5C5FCDF94F0002D8AE59999EB6");
        let at = [10., 5., 10.];
        let (s2, s3) = (crate::build::season2().smoke_clouds[&smoke], crate::build::season3().smoke_clouds[&smoke]);
        // A soldier on a floor 4 m below the landing point is inside S2's centred cylinder, not S3's rising one.
        assert!(s2.contains(at, [10., 1., 10.], 1.8));
        assert!(!s3.contains(at, [10., 1., 10.], 1.8));
        assert!(s3.contains(at, [13., 7., 10.], 1.8));
        assert!(!s3.contains(at, [15., 5., 10.], 1.8));
        assert_eq!((s2.duration_ms, s3.duration_ms), (11_000, 10_000));
        // Sight lines through, beside and over S3's 3 m cloud.
        assert!(s3.hides(at, [0., 6.5, 10.], [20., 6.5, 10.]));
        assert!(!s3.hides(at, [0., 6.5, 16.], [20., 6.5, 16.]));
        assert!(!s3.hides(at, [0., 8.5, 10.], [20., 8.5, 10.]));
        assert!(s3.hides(at, [11., 6., 10.], [11., 6., 10.]), "an eye inside sees nothing");
    }

    #[test]
    fn maps_resolve_by_name_or_guid_and_host_the_practice_zone() {
        assert_eq!(get().map("bc_frontend").unwrap(), guid("4F163D6C5F4EF4320002F198D055DBDC"));
        assert_eq!(get().map("3668D4135E956C9F00031B698F4DFE2F").unwrap(), get().map("ubermap_alpha").unwrap());
        assert!(get().map("no_such_map").is_err());
        assert_eq!(get().practice_zone.map, get().map("ubermap_alpha").unwrap());
    }

    #[test]
    fn practice_volumes_use_world_height_and_concave_polygon_edges() {
        let volume = PracticeVolume::Polygon { origin: [10., 20., 30.], height: 4.,
            points: vec![[0., 0.], [4., 0.], [4., 1.], [1., 1.], [1., 4.], [0., 4.]] };
        assert!(volume.contains([10.5, 20., 33.]));
        assert!(volume.contains([13., 24., 30.5]));
        assert!(!volume.contains([13., 22., 33.]));
        assert!(!volume.contains([10.5, 24.01, 33.]));
        assert!(!volume.contains([10.5, 19.99, 33.]));
        let box_volume = PracticeVolume::Box { center: [1., 2., 3.], size: [4., 6., 8.] };
        assert!(box_volume.contains([-1., -1., -1.]));
        assert!(!box_volume.contains([-1.01, 2., 3.]));
    }

    #[test]
    fn native_skin_and_multiple_tag_sockets_fit_without_changing_socket_indices() {
        let famas = guid("F0F399BA62BCC8700002BDDE3A3F63E5");
        let g36 = guid("6945663662559D1C0002BC94AE29C372");
        let skin = guid("2C75626666476A080004A777F2853A5E");
        assert_eq!(get().ammo(famas), Some(Ammo { clip: 36, reserve: 144 }));
        assert_eq!(get().ammo(g36), Some(Ammo { clip: 30, reserve: 120 }));
        assert_eq!(get().socket(famas, skin).unwrap().0, 8);
        let tags = &get().sockets[&g36].sockets[0];
        assert_eq!(tags, &HashSet::from([17, 19]), "the native G36K optic socket accepts either tag");
        let reflex = guid("6ACD23B05FCE7DD10003210DA8CCB4BE");
        assert_eq!(get().socket(g36, reflex).unwrap().0, 0);
    }

    #[test]
    fn every_catalog_weapon_has_measured_ammunition() {
        for build in crate::build::all() {
            let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/builds").join(&build.name);
            let store: serde_json::Value = read(&root.join("store-items.json")).unwrap();
            for item in store["items"].as_array().unwrap().iter().filter(|item| item["category"] == "Weapons") {
                let uid = guid(item["item"].as_str().unwrap());
                assert!(get().ammo(uid).is_some(), "{} has no ammo data: {}", build.name, item["path"]);
            }
        }
    }

    #[test]
    fn a_weapon_is_suppressed_by_its_attachment_or_its_own_barrel() {
        let id = |guid| Id::from_guid(guid).unwrap();
        let content = get();
        let suppressor = *content.attachments.iter().find(|(_, attachment)| attachment.name.contains("suppressor")).unwrap().0;
        let plain = *content.sockets.iter().find(|(_, entry)| !entry.name.contains("suppressor")).unwrap().0;
        assert!(!content.suppressed(plain, std::iter::empty()));
        assert!(content.suppressed(plain, [suppressor].into_iter()));
        assert!(content.suppressed(id("6ACD23B05EE0327C0003EBF91045B641"), std::iter::empty()), "the M1911 with a suppressor");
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
    fn the_season_3_factions_wolves_assassins_and_omega_force_are_selectable() {
        // The S3 client requests these numbers with these abilities and characters (fac003, fac010, fac015).
        for (faction, ability, character) in [(2, "3AB3094D62EC7C86000492DBA7C3C2B2", "C520FEC060392FD700050A09BA12D0CE"),
            (9, "271647AA62F456620002E18B7C7075F2", "1D0A18986481FE620004DC7B2583EBFD"),
            (15, "E514ACF964F55F5800049ED5172BDADD", "864C3987668CA41200030A68150E4317")] {
            let data = get().faction(faction).unwrap();
            assert_eq!(data.ability(guid(ability)), Some(guid(ability)));
            assert_eq!(get().character(guid(character)).unwrap().faction, faction);
        }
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
    fn only_assassins_have_the_held_melee() {
        let special: Vec<_> = get().factions.iter().filter_map(|(&number, faction)| Some((number, faction.melee_special_damage?))).collect();
        assert_eq!(special, [(9, 140)], "Trait010_MeleeDamage, and myMeleeSpecialEnabled only on Fac010");
    }

    #[test]
    fn abilities_name_their_module_and_mechanic() {
        let barrier = get().ability(items::MAG_BARRIER).unwrap();
        assert_eq!(barrier.module, Some(Module { id: guid("2736EF8C5E72F0EF00032251AC422885"), socket: 0 }));
        assert!(matches!(barrier.mechanic, Some(Mechanic::DeployedNpc(npc)) if npc.spawn_node == 3343));
        assert!(matches!(get().ability(items::AEGIS).unwrap().mechanic, Some(Mechanic::EquippedTimed(_))));
        assert!(matches!(get().ability(items::FRAG).unwrap().mechanic, Some(Mechanic::ThrownImpact(_))));
        let eagle_vision = get().ability(guid("D678526962E956370002E13FA9E01A0D")).unwrap().mechanic;
        assert!(matches!(eagle_vision, Some(Mechanic::DeployedField(field)) if field.effect == FieldEffect::Timed { cooldown_ms: 30_000,
            cleanup_action: guid("5C421F5C60ED5CC7000C6396C564AC84") }));
        assert_eq!(get().abilities.values().filter(|ability| ability.module.is_some()).count(), 30);
        assert!(matches!(get().ability(guid("2736EF8C643512F500030654DF92D201")).unwrap().mechanic,
            Some(Mechanic::EquippedTimed(timed)) if timed.teleport.is_some_and(|t| t.damage == 300.0 && t.range == 100.0)));
        let flash_shield = get().ability(guid("93D30865621F8C6A0002FA3C7E0033A4")).unwrap();
        assert!(matches!(flash_shield.mechanic, Some(Mechanic::FlashShield(shield))
            if shield.bash_damage == 70.0 && shield.charge == 2000 && shield.duration_ms == 40_000));
        let shock_wire = get().ability(guid("93D30865621F74B10002FA441E95E62A")).unwrap();
        assert!(matches!(shock_wire.mechanic, Some(Mechanic::ShockWire(wire))
            if wire.max_active == 3 && wire.max_spools == 3 && wire.cooldown_ms == 3000 && wire.object.type_id == 1559365224));
        let ads = get().ability(guid("93D30865621F870E0002BAC0D7BDD89E")).unwrap();
        assert!(matches!(ads.mechanic, Some(Mechanic::DeployedNpc(npc))
            if npc.catcher.is_some_and(|c| c.radius == 7.0 && c.max_catches == 9999 && c.kill_on_hijack)));
    }
}

#[cfg(test)]
mod flash_tests {
    use super::{GrenadeEffect, Mechanic};
    use crate::wire::Id;

    fn flash() -> super::Flash {
        let item = Id::from_guid("5C421F5C5FCDF5BA0002D89095A8DA37").unwrap();
        let Some(Mechanic::ThrownImpact(grenade)) = super::get().ability(item).unwrap().mechanic else { panic!("Flashbang mechanic") };
        let GrenadeEffect::Flash(flash) = grenade.effect else { panic!("flash effect") };
        flash
    }

    #[test]
    fn the_blind_lasts_by_distance_and_view_angle() {
        let flash = flash();
        let at = [10., 0., 0.];
        // Looking straight at it within 5 m: the full 4.5 s.
        assert_eq!(flash.blind_ms(at, 4., [6., 0., 0.], [1., 0., 0.]), Some(4500));
        // 12.5 m away halves it. The graph remaps the dot product, not the angle: 30° off-centre counts as 12°.
        assert_eq!(flash.blind_ms(at, 12.5, [6., 0., 0.], [1., 0., 0.]), Some(2250));
        let off = [30f32.to_radians().cos(), 30f32.to_radians().sin(), 0.];
        assert!(flash.blind_ms(at, 4., [6., 0., 0.], off).is_some_and(|ms| (3850..=3950).contains(&ms)));
        // Facing away blinds nobody; a glance at the edge still lasts the minimum.
        assert_eq!(flash.blind_ms(at, 4., [6., 0., 0.], [-1., 0., 0.]), None);
        assert_eq!(flash.blind_ms(at, 19.9, [6., 0., 0.], [1., 0., 0.]), Some(500));
    }
}
