//! Running worlds. Each instance is one task that alone owns its world state and its members.
//! It handles their inputs on arrival and advances time-driven state on a fixed tick.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, ensure};
use serde_json::{Value, json};
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::mpsc::{Receiver, Sender, channel};
use tokio::sync::oneshot;

use crate::eventlog::EventLog;
use crate::netcode::Note;
use crate::session::{Frames, Outgoing, Reply};
use crate::wire::Id;

use super::world::{LOCAL_PLAYER, WorldKind};
use super::inventory::Inventory;
use super::match_info::ZoneNotice;
use super::remote_player::Remote;
use crate::content::TargetPart;
use super::collision::{Collision, Query};
use super::plausibility::{self, HitChecks, REWIND_LIMIT_MS, SHOOTER_WINDOW_MS};
use super::{ClientEvent, Choice, Member, Shared, admin, collision, input, remote_player, respawn, score_feedback, team};

/// How often a waiting late joiner's placement is chosen anew.
const PLACEMENT_RENEWAL: std::time::Duration = std::time::Duration::from_secs(1);

#[path = "instance_power_ups.rs"]
mod instance_power_ups;
#[path = "instance_bomb.rs"]
mod bomb;
#[path = "instance_spectators.rs"]
mod spectators;
#[path = "instance_tick.rs"]
mod tick;
#[path = "instance_input.rs"]
mod member_input;
#[path = "instance_damage.rs"]
mod damage;
#[path = "instance_shots.rs"]
mod shots;
#[path = "instance_lockout.rs"]
mod lockout;
#[path = "instance_highwaymen.rs"]
mod highwaymen;
#[path = "instance_wolves.rs"]
mod wolves;
#[path = "instance_combat_fields.rs"]
mod combat_fields;
#[path = "instance_scoreboard.rs"]
mod scoreboard;
#[path = "instance_recording.rs"]
mod taping;
#[path = "instance_sim.rs"]
pub mod sim;

const QUEUE_CAPACITY: usize = 256;
/// Other members' soldiers in a client: entity handles and item instances clear of the client's
/// own, the range's and admin stand-ins.
const FIRST_REMOTE: u64 = 0x3_0000;
/// Plausibility bounds for a reported hit on a player, in metres: the muzzle from the shooter's
/// position and the impact from the victim's, both as the server last received them.
const MUZZLE_TOLERANCE: f32 = 4.;
/// Allow for the difference between the client's and server's melee positions.
const MELEE_TOLERANCE: f32 = 1.5;
const IMPACT_TOLERANCE: f32 = 4.;
/// Allows for the difference between the client's barrier mesh and the server's collision panels.
const MAG_BARRIER_CONTACT_TOLERANCE: f32 = 0.75;
/// A reported impact lies on its reported flight segment; logged hits lie within a centimetre of it.
const RAY_TOLERANCE: f32 = 0.05;
/// Height above a shooter's feet from which the reported shot origin must be reachable.
const BODY_HEIGHT: f32 = 1.;
/// How far from a field object's base a contact may lie: Drone Swarm's spike stands about 2 m tall.
const FIELD_OBJECT_REACH: f32 = 2.5;
/// The Aegis dome's radius around its bearer's torso (1 m above the feet), and how far a contact may lie off it.
const AEGIS_DOME_RADIUS: f32 = 3.;
const AEGIS_DOME_TOLERANCE: f32 = 1.;
/// A soldier's standing height and radius: blast distance counts from the body's surface, so a direct hit does full damage.
const SOLDIER_HEIGHT: f32 = 1.8;
const SOLDIER_RADIUS: f32 = 0.4;
/// The part of a hit segment before the impact that map collision must leave clear; hitboxes reach past
/// the collision of a wall a soldier stands against.
const IMPACT_CLEARANCE: f32 = 0.3;
/// The part after the origin: the muzzle of a soldier pressed against a door lies on its surface, and the
/// client's shot passes it (live hits at a garage door crossed it 1 cm from the origin).
const ORIGIN_CLEARANCE: f32 = 0.1;
/// The original server's sensor rules are lost. Ours: the camera of a standing soldier (logged shot
/// origins lie 1.5-1.6 m above the floor standing, 1.1 m crouching) sees a soldier when its head,
/// a crouching head or chest, or its hips are in sight, ten times a second.
const EYE_HEIGHT: f32 = 1.55;
const SIGHT_POINTS: [f32; 3] = [1.55, 1.1, 0.6];
/// Heights above a device's base that a hijacker must see one of (the ADS and turret hit boxes centre near 0.25 m).
const DEVICE_SIGHT_POINTS: [f32; 3] = [0.25, 0.6, 1.1];
/// How far from a device the point its hijacker's client saw may lie (a Mag Barrier is about 2 m wide).
const DEVICE_REACH: f32 = 3.;
/// How near a hijacker's aim must pass a device the client named no candidate for (its own query is 0.45 m).
const HIJACK_AIM_RADIUS: f32 = 1.2;
/// How far before a device its sight segment ends, as hits end before hitboxes that reach past a wall.
const DEVICE_SIGHT_MARGIN: f32 = 0.5;
/// `skill_player_rapidribbon_metadata_state` (`5C421F5C60F049CF00065F247566AF75`): sets `BattleCat/Is_Hacked_by_RapidRibbon`
/// on the original owner so their HUD displays the equipment-hijacked alert.
const HIJACK_ALERT_SCRIPT: Id = Id { low: 0x5C42_1F5C_60F0_49CF, high: 0x0006_5F24_7566_AF75 };
/// How long the hijacked HUD warning stays visible before stopping `HIJACK_ALERT_SCRIPT`
/// (the script's own `Script:ImpulseTimer` has duration 0 and otherwise stays active for the
/// entire lifetime of the hijacked device).
const HIJACK_ALERT_DURATION_MS: u64 = 4_000;
/// Echelon's `factionattribute_trait011`, whose `NotRevealedWhenWeaponFired` keeps its shots off enemy minimaps.
const LOW_PROFILE: Id = Id { low: 0x2705_1467_63BD_F713, high: 0x0003_015A_EA48_4FB1 };
/// How long an unsuppressed shot keeps its shooter on minimaps.
const AUDIBLE_SHOT_MS: u64 = 1_000;
const SENSOR_INTERVAL_MS: u64 = 100;
/// Load and the slowest tick are published once per window.
const LOAD_WINDOW: Duration = Duration::from_secs(1);
/// How much experience a player can lose when the hosting PC disappears.
const PROGRESS_INTERVAL: Duration = Duration::from_secs(10);

fn scale_xp_i32(amount: i32, factor: f32) -> i32 {
    if amount <= 0 || factor <= 0.0 { return 0; }
    if factor >= 1.0 { return amount; }
    ((amount as f32) * factor).round() as i32
}

fn scale_xp_u32(amount: u32, factor: f32) -> u32 {
    if amount == 0 || factor <= 0.0 { return 0; }
    if factor >= 1.0 { return amount; }
    ((amount as f32) * factor).round() as u32
}

/// What an instance handles, from its members' connections.
pub enum Input {
    Lobby { conn: usize, snapshot: Option<super::lobby::Snapshot> },
    Client { conn: usize, event: ClientEvent },
    /// A choice the backend saved.
    Choice { conn: usize, choice: Choice },
    Admin { conn: usize, command: admin::Command, answer: oneshot::Sender<anyhow::Result<Value>> },
    /// The player moves on to another server and keeps matchmaking.
    Depart { conn: usize },
    /// The player asked for the menu, which their client loads once `cleaned` is answered.
    Leave { conn: usize, cleaned: oneshot::Sender<()> },
    /// Forces a stalled 0% menu session back through level_frontend via changeServer before ready.
    RecoverMenu { conn: usize },
    /// Another player entering this world.
    Join { member: Box<Member>, outgoing: Sender<Outgoing>, answer: oneshot::Sender<anyhow::Result<Vec<u8>>> },
}

/// The running instances of this process, limited by server.ini.
pub struct Instances {
    limit: usize,
    tick_rate: u32,
    hit_checks: HitChecks,
    noclip_lock: HitChecks,
    /// Fill a match's open slots with bots using this difficulty preset.
    bots: Option<super::bots::Preset>,
    /// XP multiplier for kills/assists against bots (0.0 to 1.0); match/objective XP scales by bot ratio.
    bot_xp_multiplier: f32,
    /// Lets bullets pass through teammates' bodies to hit enemies behind them.
    collision_improvements: bool,
    /// Rewinds victim poses by measured shooter latency for hit, passthrough and melee checks.
    lag_compensation: bool,
    /// Emits detailed netcode and lag-compensation telemetry events in gameserver.ndjson.
    netcode_debug: bool,
    /// Backend console client for persisting match progression (None in headless/unit tests).
    backend: Option<crate::backend::Backend>,
    /// Proxy console client for reporting match late-join eligibility (None in headless/unit tests).
    proxy: Option<crate::proxy::Proxy>,
    /// Where matches are recorded, if the host keeps recordings.
    recordings: Option<Arc<super::recording::Recordings>>,
    /// Keep all-bot instances alive without human connections (used by the match simulator).
    headless: bool,
    next: AtomicU64,
    running: Mutex<HashMap<u64, Running>>,
}

struct Running {
    status: Arc<Mutex<Status>>,
    inputs: Sender<Input>,
}

#[derive(Debug, Clone)]
struct Status {
    world: WorldKind,
    build: &'static str,
    members: Vec<usize>,
    /// Players sent to join; the instance cannot end before they arrive.
    joining: Vec<usize>,
    match_id: Option<Id>,
    profiles: HashMap<usize, String>,
    /// Share of one core the instance used in the last window.
    load: f64,
    slowest_tick: Duration,
    scoreboard: Option<Value>,
}

impl Instances {
    pub fn new(limit: usize, tick_rate: u32, hit_checks: HitChecks) -> Self {
        Self { limit, tick_rate, hit_checks, noclip_lock: HitChecks::Log, bots: None, bot_xp_multiplier: 0.25, collision_improvements: true,
            lag_compensation: true, netcode_debug: false, backend: None, proxy: None, recordings: None, headless: false,
            next: AtomicU64::new(1), running: Mutex::new(HashMap::new()) }
    }

    pub fn with_bots(mut self, bots: Option<super::bots::Preset>) -> Self {
        self.bots = bots;
        self
    }

    pub fn with_noclip_lock(mut self, noclip_lock: HitChecks) -> Self {
        self.noclip_lock = noclip_lock;
        self
    }

    pub fn with_bot_xp_multiplier(mut self, multiplier: f32) -> Self {
        self.bot_xp_multiplier = multiplier.clamp(0.0, 1.0);
        self
    }

    pub fn with_collision_improvements(mut self, enabled: bool) -> Self {
        self.collision_improvements = enabled;
        self
    }

    pub fn with_lag_compensation(mut self, enabled: bool) -> Self {
        self.lag_compensation = enabled;
        self
    }

    pub fn with_netcode_debug(mut self, enabled: bool) -> Self {
        self.netcode_debug = enabled;
        self
    }

    pub fn with_backend(mut self, backend: crate::backend::Backend) -> Self {
        self.backend = Some(backend);
        self
    }

    pub fn with_proxy(mut self, proxy: crate::proxy::Proxy) -> Self {
        self.proxy = Some(proxy);
        self
    }

    pub fn with_recordings(mut self, recordings: Option<super::recording::Recordings>) -> Self {
        self.recordings = recordings.map(Arc::new);
        self
    }

    pub fn recordings(&self) -> Option<Arc<super::recording::Recordings>> { self.recordings.clone() }

    pub fn count(&self) -> usize {
        self.running.lock().expect("instances").len()
    }

    pub fn headless(mut self) -> Self {
        self.headless = true;
        self
    }

    /// Puts the member into a running instance of `world` with room for `capacity` players, or
    /// starts one; a new instance is refused when the process already runs its limit. Returns the
    /// instance ID and its input queue.
    pub async fn join(self: &Arc<Self>, world: WorldKind, capacity: usize, member: Member, outgoing: Sender<Outgoing>,
        log: EventLog) -> anyhow::Result<(u64, Sender<Input>, Vec<u8>)> {
        let match_id = member.match_plan().map(|p| p.id);
        let (mut member, mut outgoing) = (member, outgoing);
        loop {
            let (id, inputs) = {
                let mut running = self.running.lock().expect("instances");
                let mut open = None;
                if capacity > 1 {
                    for (id, entry) in running.iter() {
                        let mut status = entry.status.lock().expect("instance status");
                        if status.world != world || status.build != member.build.name || status.match_id != match_id { continue; }
                        if match_id.is_some() {
                            ensure!(!status.profiles.values().any(|p| p == &member.admission.player.profile), "the player already joined this match");
                            ensure!(status.members.len() + status.joining.len() < capacity, "the match is full");
                        }
                        if status.members.len() + status.joining.len() < capacity {
                            status.joining.push(member.conn());
                            status.profiles.insert(member.conn(), member.admission.player.profile.clone());
                            open = Some((*id, entry.inputs.clone()));
                            break;
                        }
                    }
                }
                match open {
                    Some(open) => open,
                    None => return self.start(world, member, outgoing, log, &mut running),
                }
            };
            let (answer, reply) = oneshot::channel();
            match inputs.send(Input::Join { member: Box::new(member), outgoing, answer }).await {
                Ok(()) => return Ok((id, inputs, reply.await.context("the world ended during admission")??)),
                Err(returned) => {
                    let Input::Join { member: pending, outgoing: pending_outgoing, .. } = returned.0 else { unreachable!("the returned input is the join") };
                    (member, outgoing) = (*pending, pending_outgoing);
                    // A closed world cannot receive the reservation; retry under the admission lock.
                    self.running.lock().expect("instances").remove(&id);
                }
            }
        }
    }

    fn start(self: &Arc<Self>, world: WorldKind, mut member: Member, outgoing: Sender<Outgoing>, log: EventLog,
        running: &mut HashMap<u64, Running>)
        -> anyhow::Result<(u64, Sender<Input>, Vec<u8>)> {
        ensure!(running.len() < self.limit, "the server already runs its limit of {} worlds", self.limit);
        member.team = member.match_plan().map(|p| p.team).or_else(|| (world != WorldKind::Menu).then_some(team::Team::Alpha));
        let bootstrap = member.bootstrap()?;
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let status = Arc::new(Mutex::new(Status { world, build: &member.build.name, members: vec![member.conn()],
            joining: Vec::new(), match_id: member.match_plan().map(|p| p.id),
            profiles: HashMap::from([(member.conn(), member.admission.player.profile.clone())]), load: 0.0, slowest_tick: Duration::ZERO,
            scoreboard: None }));
        let (inputs, queue) = channel(QUEUE_CAPACITY);
        running.insert(id, Running { status: status.clone(), inputs: inputs.clone() });
        let mut instance = Instance::new(id, member.match_plan(), vec![Seat { member, outgoing, slot: 0 }], Duration::from_secs(1) / self.tick_rate,
            status, log, self.clone());
        instance.add_bots();
        tokio::spawn(instance.run(queue));
        Ok((id, inputs, bootstrap))
    }

    /// Removes an instance whose last member left, unless a player is on the way in.
    fn retire(&self, id: u64) -> bool {
        let mut running = self.running.lock().expect("instances");
        let idle = running.get(&id).is_none_or(|entry| entry.status.lock().expect("instance status").joining.is_empty());
        if idle {
            running.remove(&id);
        }
        idle
    }

    pub fn status(&self) -> Value {
        let running = self.running.lock().expect("instances");
        let mut ids: Vec<_> = running.keys().copied().collect();
        ids.sort_unstable();
        json!({
            "limit": self.limit,
            "tickRate": self.tick_rate,
            "running": ids.iter().map(|id| {
                let status = running[id].status.lock().expect("instance status");
                json!({"id": id, "world": format!("{:?}", status.world).to_lowercase(), "build": status.build,
                    "members": status.members, "loadPercent": (status.load * 1000.0).round() / 10.0,
                    "slowestTickMicros": status.slowest_tick.as_micros() as u64})
            }).collect::<Vec<_>>(),
        })
    }
}

struct Seat {
    member: Member,
    outgoing: Sender<Outgoing>,
    /// This member's place in the instance, which names their soldier in the other members' views.
    slot: u64,
}

pub(super) fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).map(|axis| (a[axis] - b[axis]).powi(2)).sum::<f32>().sqrt()
}

/// How far `impact` lies from the surface of the dome around an owner who recently stood at each of `feet`, at the
/// closest of them. None when `origin` was inside the dome all along.
fn dome_offset(feet: impl Iterator<Item = [f32; 3]>, origin: [f32; 3], impact: [f32; 3]) -> Option<f32> {
    feet.map(|feet| above(feet, 1.)).filter(|&center| distance(origin, center) > AEGIS_DOME_RADIUS)
        .map(|center| (distance(impact, center) - AEGIS_DOME_RADIUS).abs()).min_by(f32::total_cmp)
}

/// The point `length` from `from` in the direction of `to`.
fn along(from: [f32; 3], to: [f32; 3], length: f32) -> [f32; 3] {
    let scale = length / distance(from, to).max(f32::EPSILON);
    std::array::from_fn(|axis| from[axis] + (to[axis] - from[axis]) * scale)
}

fn above(feet: [f32; 3], height: f32) -> [f32; 3] {
    [feet[0], feet[1] + height, feet[2]]
}

/// Whether a soldier standing at `observer` sees one standing at `target` (feet positions).
fn in_sight(collision: &Collision, observer: [f32; 3], target: [f32; 3]) -> bool {
    sees(collision, &[], observer, target)
}

/// `in_sight` of a soldier whose body has `scale` of a standing one's height (crouched or sliding),
/// using plain `blocked` (fast early exit) and smoke-cloud visibility for bot sight checks.
fn in_sight_of_body(collision: &Collision, clouds: &[([f32; 3], crate::content::SmokeCloud)], observer: [f32; 3], target: [f32; 3], scale: f32) -> bool {
    let eye = above(observer, EYE_HEIGHT);
    SIGHT_POINTS.iter().map(|&height| above(target, height * scale)).any(|point| !collision.blocked(eye, point, Query::Sight)
        && !collision.blocked(eye, point, Query::Shot)
        && !clouds.iter().any(|&(at, cloud)| cloud.hides(at, eye, point)))
}

/// `in_sight` where smoke clouds (landing point and cylinder) also block the view.
fn sees(collision: &Collision, clouds: &[([f32; 3], crate::content::SmokeCloud)], observer: [f32; 3], target: [f32; 3]) -> bool {
    let eye = above(observer, EYE_HEIGHT);
    SIGHT_POINTS.iter().map(|&height| above(target, height)).any(|point| !collision.blocked_beyond_panes(eye, point, Query::Sight)
        && !clouds.iter().any(|&(at, cloud)| cloud.hides(at, eye, point)))
}

/// How far a Hijack aim, which starts at the camera, may reach past its range from the reported feet;
/// the hijacker also moves while the request travels.
const AIM_ALLOWANCE: f32 = 2.;

/// After Digital Ghillie Suit ends, kills still count as camo kills this long (its stat's context reset).
const CAMO_GRACE_MS: u64 = 3_000;
/// A firearm kill this soon after swapping between primary and sidearm is a quick-kill.
const QUICK_SWITCH_MS: u64 = 1_500;

/// Whether the granted ability is `guid` and runs on the player: its status, its equipped use or its field.
/// A status and an equipped use name the granted item's instance, a field names its type.
fn skill_active(player: &super::player::Player, guid: &str, now: u64) -> bool {
    let Some((instance, item_type)) = player.inventory.ability() else { return false };
    super::progression::is_skill(item_type, guid)
        && (player.abilities.status.is_some_and(|status| now < status.until && status.item == instance)
            || player.abilities.equipped.is_some_and(|equipped| equipped.item == instance)
            || player.abilities.ability_field.is_some_and(|field| !field.expired(now) && field.item_type() == item_type))
}

/// Whether a status the challenge statistics name (Burn, Blind, Disrupt, Shock, Lockout, a stun) is on the player.
fn status_affected(gameplay: &super::gameplay::Gameplay, now: u64) -> bool {
    gameplay.burning.is_some() || gameplay.is_blinded(now) || gameplay.disruption.is_some_and(|disruption| now < disruption.until)
        || gameplay.combat_statuses.iter().any(|status| now < status.until)
        || gameplay.player.abilities.shock_victim.is_some_and(|shock| shock.shocked)
}

/// Challenge statistics that follow a match player's state from tick to tick: score per faction, time sprinted with
/// a sidearm, the Ghillie Suit's grace and primary/sidearm swaps.
fn track_challenge_state(member: &mut super::Member, tick_ms: u64) {
    use super::progression::{challenge_stat, skill_item};
    let now = member.server_clock();
    let Some(gameplay) = member.gameplay.as_ref() else { return };
    let player = &gameplay.player;
    let alive = player.phase == super::player::Phase::Playing && player.alive();
    let held = player.inventory.held_weapon().filter(|_| alive);
    let sidearm_sprint = player.sprinting && held.is_some_and(|held|
        crate::content::get().weapon_group(held.item_type) == Some(crate::content::WeaponGroup::Pistol));
    let camo = alive && skill_active(player, skill_item::ACTIVE_CAMO, now);
    let faction = player.applied.map(|applied| applied.faction);
    if alive {
        let rounds = held.map(|held| (held.item_type, held.ammo.clip));
        member.badges.observe(now, player.incarnation, rounds, player.position.position, player.crouched);
    }
    let held = held.map(|held| held.item);
    if held != member.held_weapon {
        // A respawn draws a weapon without a swap.
        member.switched_at = (member.held_weapon.is_some() && held.is_some()).then_some(now);
        member.held_weapon = held;
    }
    if camo { member.camo_until = now + CAMO_GRACE_MS; }
    if sidearm_sprint {
        member.sidearm_sprint_ms += tick_ms;
        let seconds = member.sidearm_sprint_ms / 1000;
        member.sidearm_sprint_ms %= 1000;
        member.count_stat(challenge_stat::SIDEARM_SPRINT_SECONDS, seconds as u32);
    }
    let scored = member.stats.score - member.faction_scored;
    member.faction_scored = member.stats.score;
    if let Some(stat) = faction.and_then(super::progression::faction_score_stat) {
        member.count_stat(stat, scored.max(0) as u32);
    }
}

/// How far the view from `hijacker`'s eyes (feet position, yaw and pitch) passes the nearest sight point of a device
/// ahead of them.
fn off_aim(hijacker: [f32; 3], (yaw, pitch): (f32, i16), device: [f32; 3]) -> Option<f32> {
    let pitch = f32::from(pitch) * (std::f32::consts::PI / 32767.);
    let forward = [yaw.sin() * pitch.cos(), pitch.sin(), yaw.cos() * pitch.cos()];
    let eye = above(hijacker, EYE_HEIGHT);
    DEVICE_SIGHT_POINTS.iter().filter_map(|&height| {
        let target = above(device, height);
        let ahead: f32 = (0..3).map(|axis| (target[axis] - eye[axis]) * forward[axis]).sum();
        (ahead > 0.).then(|| distance(target, std::array::from_fn(|axis| eye[axis] + forward[axis] * ahead)))
    }).min_by(f32::total_cmp)
}

/// Why a hijacker standing at `hijacker` cannot have aimed at a device standing at `device` (feet positions).
/// `seen_at` is where the client's line of sight to it ended.
fn hijack_reach(collision: Option<&Collision>, hijacker: [f32; 3], device: [f32; 3], seen_at: Option<[f32; 3]>,
    range: f32) -> Result<(), &'static str> {
    if distance(hijacker, device) > range + AIM_ALLOWANCE { return Err("out-of-range"); }
    let eye = above(hijacker, EYE_HEIGHT);
    // A device is small and rests against coarse map shapes (Arena's bleacher steps), so a soldier's sight points
    // above it can be hidden while the device is in view: test low points and stop short of the device.
    let seen = |collision: &Collision, target: [f32; 3]| {
        let gap = distance(eye, target);
        let end = std::array::from_fn(|axis| target[axis] + (eye[axis] - target[axis]) * (DEVICE_SIGHT_MARGIN / gap).min(1.));
        !collision.blocked_beyond_panes(eye, end, Query::Sight)
    };
    let seen_at = seen_at.filter(|&point| distance(point, device) <= DEVICE_REACH);
    let mut points = DEVICE_SIGHT_POINTS.iter().map(|&height| above(device, height)).chain(seen_at);
    if collision.is_some_and(|collision| !points.any(|point| seen(collision, point))) {
        return Err("out-of-sight");
    }
    Ok(())
}

/// `PvPGameModeConstantData` (`pvpgamemodeconstantdata.juice`): an attacker's least share of a life's damage for a
/// Damage Assist and for a Kill Assist, and how long after its last hit it still counts.
const DAMAGE_ASSIST_SHARE: f32 = 0.10;
const KILL_ASSIST_SHARE: f32 = 0.66;
const ASSIST_WINDOW_MS: u64 = 5_000;
/// How recently an enemy must have damaged a teammate for a Savior bonus on killing that enemy, healing the teammate
/// or blocking that enemy (server policy: the game data names the bonuses, the original server's rule is unknown).
const SAVIOR_WINDOW_MS: u64 = 3_000;
/// `GameplayStatisticLogic_KillAgent_2_Kills_in_1_Sec_Stacking`.
const MULTIKILL_MS: u64 = 1_000;

fn under_fire(player: &super::player::Player, now: u64) -> bool {
    player.alive() && player.attackers.iter().any(|attacker| now.saturating_sub(attacker.at) <= SAVIOR_WINDOW_MS)
}

/// The members other than the killer who earned an assist on a death at `now`, and whether it is a Kill Assist.
fn assisters(attackers: &[super::player::Attacker], killer: usize, now: u64) -> Vec<(usize, bool)> {
    let total = attackers.iter().map(|attacker| attacker.damage).sum::<i32>().max(1) as f32;
    attackers.iter().filter(|attacker| attacker.conn != killer && now.saturating_sub(attacker.at) <= ASSIST_WINDOW_MS)
        .filter_map(|attacker| {
            let share = attacker.damage as f32 / total;
            (share >= DAMAGE_ASSIST_SHARE).then_some((attacker.conn, share >= KILL_ASSIST_SHARE))
        }).collect()
}

/// The age of the victim position a hit's impact is nearest to, among those the shooter may have seen
/// `rewind` ago at most and never past the rewind limit; otherwise why the hit is refused.
fn rewound_impact(positions: &[(u64, [f32; 3])], impact: [f32; 3], rewind: u64) -> Result<u64, &'static str> {
    let nearest = |limit: u64| positions.iter().filter(|&&(age, _)| age <= limit)
        .map(|&(age, at)| (distance(impact, at), age)).min_by(|a, b| a.0.total_cmp(&b.0))
        .filter(|&(offset, _)| offset <= IMPACT_TOLERANCE);
    match nearest(rewind.min(REWIND_LIMIT_MS)) {
        Some((_, age)) => Ok(age),
        None if nearest(rewind).is_some() => Err("rewind-limit"),
        None => Err("impact-offset"),
    }
}

/// Why a reported player hit cannot have happened, beyond the offset bounds: its impact is off the
/// reported segment, map collision separates the origin from every recent shooter position, or it lies between
/// the origin and the impact.
/// The living bots with their teams and feet positions.
fn living_bots(members: &[Seat]) -> Vec<(usize, team::Team, [f32; 3])> {
    members.iter().filter(|seat| seat.member.brain.is_some()).filter_map(|seat| {
        let player = &seat.member.gameplay.as_ref()?.player;
        player.alive().then_some((seat.member.conn(), seat.member.team?, player.position.position))
    }).collect()
}

fn struck_soldiers<'a>(hits: &'a [super::actions::ProjectileHit], victims: &[(Id, usize, bool)], penetrates: bool)
    -> Vec<(&'a super::actions::ProjectileHit, usize, bool)> {
    let mut struck: Vec<(&super::actions::ProjectileHit, usize, bool)> = Vec::new();
    for hit in hits {
        let Some(&(_, victim, hard_headed)) = victims.iter().find(|(entity, _, _)| *entity == hit.entity) else { continue; };
        if struck.iter().any(|&(_, known, _)| known == victim) { continue; }
        struck.push((hit, victim, hard_headed));
        if !penetrates { break; }
    }
    struck
}

fn shot_violation(collision: Option<&Collision>, shooter: &[[f32; 3]], origin: [f32; 3], end: [f32; 3], impact: [f32; 3])
    -> Option<&'static str> {
    let segment: [f32; 3] = std::array::from_fn(|axis| end[axis] - origin[axis]);
    let length_squared = segment.iter().map(|v| v * v).sum::<f32>();
    let along = (0..3).map(|axis| (impact[axis] - origin[axis]) * segment[axis]).sum::<f32>() / length_squared.max(1e-6);
    let closest: [f32; 3] = std::array::from_fn(|axis| origin[axis] + segment[axis] * along.clamp(0., 1.));
    if distance(impact, closest) > RAY_TOLERANCE { return Some("off-ray"); }
    let collision = collision?;
    if shooter.iter().all(|&at| collision.blocked_beyond_panes(above(at, BODY_HEIGHT), origin, Query::Round)) { return Some("origin-behind-wall"); }
    let range = distance(origin, impact);
    let (start, end) = (ORIGIN_CLEARANCE / range.max(1e-6), (range - IMPACT_CLEARANCE) / range.max(1e-6));
    let along = |t: f32| -> [f32; 3] { std::array::from_fn(|axis| origin[axis] + (impact[axis] - origin[axis]) * t) };
    (start < end && collision.blocked_beyond_panes(along(start), along(end), Query::Round)).then_some("through-wall")
}

fn stopped_at_barrier(ray: &super::actions::ProjectileRay, entity: Id, barrier: &super::skills::Deployment, range: f32) -> bool {
    let Some(distance) = super::skills::Deployment::reported_distance(ray) else { return false; };
    let names_barrier = ray.hits.last().map_or_else(|| ray.agents.contains(&entity), |hit| hit.entity == entity);
    names_barrier && distance <= range
        && barrier.hit(ray, (distance + MAG_BARRIER_CONTACT_TOLERANCE).min(range))
            .is_some_and(|(_, panel)| (panel - distance).abs() <= MAG_BARRIER_CONTACT_TOLERANCE)
}

/// Ultra008's damage waits this long past the dash's travel time (client frame and network slack).
const TELEPORT_STRIKE_MARGIN_MS: u64 = 100;
/// `Ultra008_TeleportOffset`: where the user lands short of the target.
const TELEPORT_OFFSET: f32 = 1.;

struct PlayerHit {
    origin: [f32; 3],
    impact: [f32; 3],
    part: TargetPart,
    amount: f32,
    /// Age of the victim position the first impact matched: the shooter's actual view delay.
    rewind: u64,
    melee: bool,
    hard_headed: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DamageKind {
    Standard,
    Burn { death_weapon: Id },
}

struct DeploymentView {
    owner: usize,
    instance: Id,
    owner_entity: Id,
    sender_entity: Id,
}

impl Seat {
    /// A member whose queue is full falls behind the world; dropping its queue ends the session.
    fn send(&self, (name, frames): Reply, log: &EventLog) -> bool { self.deliver((name, frames.into()), log) }

    /// Sends an event about another player's soldier, which that soldier's movement must not overtake.
    fn send_about(&self, name: &'static str, frames: Vec<u8>, note: impl FnOnce(u32) -> Note, soldier: Id, log: &EventLog) -> bool {
        let note = self.member.ids.index(soldier).map(note);
        self.deliver((name, Frames { note, ..frames.into() }), log)
    }

    fn deliver(&self, reply: Outgoing, log: &EventLog) -> bool {
        if self.member.brain.is_some() { return true; }
        match self.outgoing.try_send(reply) {
            Ok(()) => true,
            Err(TrySendError::Closed(_)) => false,
            Err(TrySendError::Full(_)) => {
                log.event("member-queue-full", json!({"conn": self.member.conn()}));
                false
            }
        }
    }
}

struct Instance {
    id: u64,
    match_flow: Option<super::match_world::Flow>,
    /// Someone was killed in the running round.
    first_blood: bool,
    members: Vec<Seat>,
    next_slot: u64,
    /// The bots' shared roam goals once bots fill the match.
    roam: Option<super::bots::LazyRoam>,
    zone_control: Option<super::zone_control::ZoneControl>,
    domination: Option<super::domination::Domination>,
    occupy: Option<super::occupy::Occupy>,
    hot_shot: Option<super::hot_shot::HotShot>,
    bomb: Option<bomb::Play>,
    escort: Option<super::escort::Escort>,
    weapon_drops: super::weapon_drops::WeaponDrops,
    taping: taping::Taping,
    /// When somebody last respawned at each point.
    respawned_at: Vec<([f32; 3], Instant)>,
    tick: Duration,
    status: Arc<Mutex<Status>>,
    log: EventLog,
    instances: Arc<Instances>,
}

impl Instance {
    fn new(id: u64, plan: Option<super::match_world::Plan>, members: Vec<Seat>, tick: Duration, status: Arc<Mutex<Status>>, log: EventLog,
        instances: Arc<Instances>) -> Self {
        let (rules, loading) = (plan.map(|plan| plan.rules), plan.map(|plan| plan.loading));
        Self { id, first_blood: false, next_slot: members.iter().map(|seat| seat.slot + 1).max().unwrap_or(0), members, roam: None,
            match_flow: plan.map(|plan| super::match_world::Flow::new(plan, crate::game::time::now())),
            zone_control: rules.filter(|rules| rules.attack_defend && rules.escort.is_none())
                .and_then(|_| Some(super::zone_control::ZoneControl::new(loading?.zone_control.as_ref()?))),
            escort: rules.and_then(|rules| Some(super::escort::Escort::new(loading?.escort.as_ref()?, rules.escort.as_ref()?))),
            domination: rules.filter(|rules| rules.capture_points)
                .and_then(|_| Some(super::domination::Domination::new(loading?.domination.as_ref()?))),
            occupy: rules.and_then(|rules| Some(super::occupy::Occupy::new(loading?.occupy.as_ref()?, rules.occupy?))),
            hot_shot: rules.and_then(|rules| {
                Some(super::hot_shot::HotShot::new(rules.hot_shot.as_ref()?, &loading?.lums, &loading?.power_ups))
            }),
            bomb: plan.as_ref().and_then(bomb::Play::new), weapon_drops: Default::default(), taping: Default::default(), respawned_at: Vec::new(), tick, status, log, instances }
    }

    /// The seat of the member with this connection.
    fn index_of(&self, conn: usize) -> Option<usize> {
        self.members.iter().position(|seat| seat.member.conn() == conn)
    }

    async fn run(mut self, mut inputs: Receiver<Input>) {
        self.log.event("instance-started", json!({"instance": self.id, "conn": self.members[0].member.conn()}));
        // Building the first collision tree for a map can take longer than the transport timeout.
        // Keep processing admissions while it builds. The match tick starts once collision is available.
        let host = &self.members[0].member;
        let mut collision_load = host.match_plan().and_then(|plan| collision::warm(host.build, plan.map));
        let mut _collision_hold = if collision_load.is_none() {
            host.match_plan().and_then(|plan| collision::for_map(host.build, plan.map, 0))
        } else {
            None
        };
        let tick = if host.world.kind == WorldKind::Menu { Duration::from_secs(1) } else { self.tick };
        let mut ticks = tokio::time::interval(tick);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let (mut window, mut busy, mut slowest) = (Instant::now(), Duration::ZERO, Duration::ZERO);
        let mut reported = Instant::now();
        loop {
            tokio::select! {
                input = inputs.recv() => {
                    let Some(input) = input else { break };
                    let started = Instant::now();
                    self.handle(input);
                    busy += started.elapsed();
                }
                result = async { collision_load.as_mut().expect("pending collision load").await }, if collision_load.is_some() => {
                    collision_load = None;
                    match result {
                        Ok(held) => _collision_hold = held,
                        Err(error) => {
                            self.log.event("match-collision-load-failed", json!({"instance": self.id, "error": error.to_string()}));
                            self.instances.running.lock().expect("instances").remove(&self.id);
                            break;
                        }
                    }
                }
                _ = ticks.tick(), if collision_load.is_none() => {
                    let started = Instant::now();
                    // A tick that overran is followed by the next at once, which let about one input through per tick.
                    // Clients leave with DELTA-42 when a second of everyone's movement then reaches them together.
                    for _ in 0..inputs.len() {
                        let Ok(input) = inputs.try_recv() else { break };
                        self.handle(input);
                    }
                    self.on_tick();
                    let elapsed = started.elapsed();
                    busy += elapsed;
                    slowest = slowest.max(elapsed);
                }
            }
            self.publish_members();
            if self.members.is_empty() && self.instances.retire(self.id) {
                break;
            }
            if window.elapsed() >= LOAD_WINDOW {
                if self.instances.netcode_debug {
                    self.log_netcode_window();
                }
                let scoreboard = self.scoreboard();
                let mut status = self.status.lock().expect("instance status");
                status.scoreboard = scoreboard;
                status.load = busy.as_secs_f64() / window.elapsed().as_secs_f64();
                status.slowest_tick = slowest;
                (window, busy, slowest) = (Instant::now(), Duration::ZERO, Duration::ZERO);
            }
            if reported.elapsed() >= PROGRESS_INTERVAL {
                self.report_progress();
                reported = Instant::now();
            }
        }
        self.log.event("instance-ended", json!({"instance": self.id}));
    }

    /// Tells the server what each player earned so far, in case this PC leaves before the match is recorded.
    fn report_progress(&self) {
        let Some(proxy) = &self.instances.proxy else { return };
        let Some(plan) = self.members.iter().find_map(|seat| seat.member.match_plan()) else { return };
        let players = self.members.iter().map(|seat| &seat.member).filter(|member| member.brain.is_none() && !member.match_persisted)
            .map(|member| (member.admission.player.profile.clone(), member.earned())).collect::<serde_json::Map<_, _>>();
        if !players.is_empty() { proxy.report_progress(&plan.instance(), players.into()); }
    }

    fn publish_members(&self) {
        let mut status = self.status.lock().expect("instance status");
        status.members = self.members.iter().filter(|seat| seat.member.brain.is_none()).map(|seat| seat.member.conn()).collect();
        let Status { members, joining, profiles, .. } = &mut *status;
        joining.retain(|conn| !members.contains(conn));
        profiles.retain(|conn, _| members.contains(conn) || joining.contains(conn));
    }

    fn team_command(&mut self, index: usize, command: admin::Command) -> anyhow::Result<Value> {
        ensure!(self.members[index].member.world.kind != WorldKind::Menu, "teams belong to a gameplay world");
        if let admin::Command::Team(team) = command {
            let member = &mut self.members[index].member;
            if member.team == team { return Ok(json!({"team": team, "changed": false, "bytes": 0})); }
            member.team = team;
            self.log.event("team-assigned", json!({"instance": self.id, "conn": member.conn(), "team": team}));
        }
        let bytes = self.sync_teams();
        Ok(json!({"team": self.members[index].member.team, "instance": self.id, "bytes": bytes}))
    }

    /// Resend authoritative membership and the native local teammate list in each client's IDs.
    fn sync_teams(&self) -> usize {
        let mut bytes = 0;
        for seat in &self.members {
            let member = &seat.member;
            if !member.ready || member.world.kind == WorldKind::Menu { continue; }
            let mut frames = team::message(member.build, LOCAL_PLAYER, member.team, &member.ids);
            if let Some(deployment) = member.gameplay.as_ref().and_then(|practice| practice.player.abilities.deployment)
                .and_then(|deployment| deployment.created()) {
                frames.extend(team::message(member.build, deployment.entity, deployment.team(member.team), &member.ids));
            }
            let mut teammates = Vec::new();
            for other in &self.members {
                if let Some(Some(remote)) = member.remotes.get(&other.member.conn()) {
                    frames.extend(remote.sync_team(member.build, other.member.team, &member.ids));
                    if member.team.is_some() && member.team == other.member.team { teammates.push(remote.entity); }
                }
            }
            frames.extend(team::teammates(member.build, &teammates, &member.ids));
            bytes += frames.len();
            seat.send(("teams", frames), &self.log);
        }
        bytes
    }

    fn sync_match_roster(&mut self, resend: bool) {
        let now = crate::game::time::now();
        let roster = self.members.iter_mut().map(|seat| {
            let ping = seat.member.reported_ping(now);
            let gameplay = seat.member.gameplay.as_ref();
            // One-life players are out after death or while waiting to join the next round.
            let respawn_restricted = seat.member.match_plan().filter(|plan| plan.rules.one_life())
                .map(|_| gameplay.is_some_and(|gameplay| gameplay.dead() || gameplay.waiting_for_round()));
            (seat.member.conn(), seat.slot, seat.member.admission.player.clone(), seat.member.team, seat.member.stats,
                gameplay.is_some_and(|gameplay| gameplay.equipment_needs_respawn()), respawn_restricted,
                respawn_restricted.map(|_| seat.member.spectatable()), ping)
        }).collect::<Vec<_>>();
        for seat in &mut self.members {
            let member = &mut seat.member;
            if !member.ready || member.gameplay.is_none() { continue; }
            let entries = roster.iter()
                .map(|(conn, slot, player, team, stats, equipment_needs_respawn, respawn_restricted, spectatable, ping)| super::match_roster::Entry {
                    entity: if *conn == member.conn() { LOCAL_PLAYER } else { Id { low: FIRST_REMOTE + slot, ..LOCAL_PLAYER } },
                    profile: player.profile.clone(), name: player.name.clone(), team: *team, stats: *stats,
                    equipment_needs_respawn: *equipment_needs_respawn, respawn_restricted: *respawn_restricted,
                    spectatable: spectatable.filter(|_| member.build.events.spectator_target.is_some()), ping: *ping,
                }).collect();
            let frames = super::match_roster::sync(member.build, entries, &mut member.match_roster, resend, &mut member.ids);
            if !frames.is_empty() { seat.send(("match-roster", frames), &self.log); }
        }
        self.sync_spectators();
    }

    /// Refreshes each match player's visibility sensor: teammates are visible, enemies while they are in sight and
    /// no smoke cloud hides them. Only changes are sent; a dead observer or target keeps what the sensor last held.
    /// A soldier whose unsuppressed shot is still heard also shows as firing on the minimaps of their team and,
    /// unless Low Profile hides them, of their enemies.
    fn sense(&mut self) {
        let opened = self.opened_checkpoints();
        let clouds: Vec<_> = self.members.iter_mut().flat_map(|seat| {
            let (build, now) = (seat.member.build, seat.member.server_clock());
            let clouds = seat.member.gameplay.as_mut().map_or_else(Vec::new, |gameplay| gameplay.player.abilities.smoke_clouds(now));
            clouds.into_iter().map(move |(at, item, _)| (at, build.smoke_clouds[&item]))
        }).collect();
        let soldiers: Vec<_> = self.members.iter().map(|seat| {
            let now = seat.member.server_clock();
            (seat.member.conn(), seat.member.team, seat.member.gameplay.as_ref().map(|gameplay| {
                let player = &gameplay.player;
                let alive = player.alive();
                let audible = alive && now < player.audible_until;
                let hidden = player.applied.and_then(|applied| crate::content::get().faction(applied.faction))
                    .is_some_and(|faction| faction.talents.iter().any(|talent| talent.id == LOW_PROFILE));
                (player.position.position, alive, audible, audible && !hidden)
            }))
        }).collect();
        let log = &self.log;
        for seat in &mut self.members {
            let member = &mut seat.member;
            let now = member.server_clock();
            let (Some(plan), Some(gameplay)) = (member.match_plan(), member.gameplay.as_ref()) else { continue };
            if !member.ready || member.brain.is_some() || member.build.events.agent_visibility.is_none()
                || member.sensor.refreshed.is_some_and(|refreshed| now < refreshed + SENSOR_INTERVAL_MS) { continue; }
            member.sensor.refreshed = Some(now);
            if gameplay.player.incarnation != member.sensor.incarnation {
                member.sensor.incarnation = gameplay.player.incarnation;
                member.sensor.targets.clear();
            }
            let collision = collision::for_map(member.build, plan.map, opened);
            let collision = collision.as_ref();
            let (observer, observer_alive) = (gameplay.player.position.position, gameplay.player.alive());
            let mut heard = Vec::new();
            let seen: Vec<_> = soldiers.iter().filter_map(|&(conn, team, soldier)| {
                let remote = member.remotes.get(&conn)?.as_ref()?;
                let teammate = member.team.is_some() && team == member.team;
                let revealed = soldier.is_some_and(|(_, _, _, revealed)| revealed);
                heard.push((remote.entity, revealed && !teammate && team.is_some() && member.team.is_some()));
                let flags = if teammate {
                    let audible = soldier.is_some_and(|(_, _, audible, _)| audible);
                    Some(team::VISIBLE | if audible { team::AUDIBLE_TEAMMATE } else { 0 })
                } else {
                    match soldier {
                        Some((target, true, ..)) if observer_alive => Some(
                            if collision.is_some_and(|collision| sees(collision, &clouds, observer, target)) { team::VISIBLE } else { 0 }),
                        _ => None,
                    }
                };
                Some((remote.entity, flags))
            }).collect();
            let changed = member.sensor.update(seen);
            let mut audible = Vec::new();
            for (enemy, heard) in heard {
                if member.sensor.hear(enemy, heard) {
                    audible.extend(super::events::enemy_audible(member.build, enemy, heard, &member.ids));
                }
            }
            if !changed.is_empty() {
                let frames = team::sensor(member.build, LOCAL_PLAYER, &changed, &member.ids);
                seat.send(("sensor", frames), log);
            }
            if !audible.is_empty() { seat.send(("enemies-heard", audible), log); }
        }
    }

    /// The winners and every player's result, before the post-game screens show them.
    fn send_results(&mut self) {
        let flow = self.match_flow.as_ref().expect("a match world");
        let (winners, scores) = (flow.winners(), flow.scores());
        let players = self.members.iter().filter_map(|seat| Some((
            seat.member.conn(),
            seat.slot,
            seat.member.admission.player.clone(),
            seat.member.team?,
            seat.member.stats,
            seat.member.levels().player,
            seat.member.levels().prestige,
            seat.member.player.progression.prestige.is_prestiging,
            seat.member.appearance(),
        ))).collect::<Vec<_>>();
        let mvp_conn = players.iter().min_by_key(|(_, _, _, _, stats, _, _, _, _)| super::match_info::rank(stats)).map(|(conn, ..)| *conn);
        let cfg = super::progression::config();
        let backend = self.instances.backend.clone();
        let log = self.log.clone();
        let match_factors: Vec<f32> = self.members.iter().map(|seat| self.match_xp_factor(seat.member.team)).collect();
        for (seat, match_factor) in self.members.iter_mut().zip(match_factors) {
            let member = &mut seat.member;
            let Some(plan) = member.match_plan().filter(|_| member.ready) else { continue; };
            let won = member.team.is_some_and(|t| winners.contains(&t));
            let lost = !winners.is_empty() && !won;
            let end_bonus = scale_xp_i32((cfg.player_xp.match_completion_bonus
                + if won { cfg.player_xp.match_win_bonus } else { 0 }).max(0), match_factor);
            let bonus_frames = member.award_player_xp(end_bonus);
            let xp_before = member.match_start_xp;
            let level_before = member.match_start_level;
            let xp_after = member.player.progression.xp.max(xp_before);
            let level_after = member.player.progression.level.max(1);
            let xp_gained = (xp_after - xp_before).max(0);

            let mut weapon_xp_delta = HashMap::new();
            for (&weapon_uid, &gained) in &member.match_weapon_xp {
                if gained == 0 { continue; }
                weapon_xp_delta.insert(weapon_uid.to_guid(), gained);
            }
            tick::save_booster_usage(member, backend.as_ref(), &log);
            member.match_persisted = true;

            let prestige_level_after = if member.player.progression.prestige.is_prestiging
                || member.player.progression.prestige_level > 1
            {
                member.player.progression.prestige_level.max(1)
            } else {
                0
            };
            let is_prestiging_after = member.player.progression.prestige.is_prestiging;
            let rows = players.iter().map(|(conn, slot, player, team, stats, level, prestige_level, is_prestiging, appearance)| super::match_info::ResultRow {
                entity: if *conn == member.conn() { LOCAL_PLAYER } else { Id { low: FIRST_REMOTE + slot, ..LOCAL_PLAYER } },
                profile: &player.profile, name: &player.name, team: *team, stats: *stats,
                faction: appearance.as_ref().map_or(member.build.layout.faction_none, |appearance| appearance.faction),
                level: if *conn == member.conn() { level_after } else { *level },
                prestige_level: if *conn == member.conn() { prestige_level_after } else { *prestige_level },
                is_prestiging: if *conn == member.conn() { is_prestiging_after } else { *is_prestiging },
                outfit: appearance.as_ref().and_then(|appearance| appearance.outfit),
                weapon: appearance.as_ref().map(|appearance| &appearance.loadout.primary),
            }).collect::<Vec<_>>();
            let mut frames = super::match_info::player_presentation_transforms(member.build, &plan.loading.player_presentation_transforms);
            if member.brain.is_none() {
                let draw = winners.is_empty() || winners.len() > 1;
                let best_on_team = member.stats.score > 0 && member.team.is_some_and(|own| players.iter()
                    .filter(|(_, _, _, team, ..)| *team == own)
                    .min_by_key(|(_, _, _, _, stats, ..)| super::match_info::rank(stats))
                    .is_some_and(|(conn, ..)| *conn == member.conn()));
                let medals = super::progression::match_medals(plan.mode.base(), won, draw, best_on_team, plan.party);
                frames.extend(super::progression::match_medal_completions(member.build, &mut member.ids, &medals));
            }
            frames.extend(super::match_info::match_winners(member.build, &winners));
            let items = std::iter::once(plan.id).chain(rows.iter().flat_map(|row| row.items())).collect::<Vec<_>>();
            frames.extend(super::events::announce(member.build, &mut member.ids, &items));
            frames.extend(plan.results(member.build, &member.ids, scores, &winners, member.team,
                (xp_before, xp_after, level_before, level_after), &rows));
            if member.brain.is_none() {
                frames.extend(bonus_frames);
                frames.extend(super::progression::weapon_xp_sync(member.build, &mut member.ids, LOCAL_PLAYER, &member.player.progression));
                if let Some(backend) = backend.clone() {
                    let saved_rows = rows.iter().map(|r| crate::backend::SavedResultRow {
                        profile: r.profile.to_owned(),
                        name: r.name.to_owned(),
                        team: r.team as usize,
                        faction: Some(r.faction),
                        level: r.level,
                        prestige_level: r.prestige_level,
                        is_prestiging: r.is_prestiging,
                        outfit: r.outfit,
                        weapon_item: r.weapon.map(|w| w.item_type),
                        weapon_modifiers: r.weapon.map(|w| w.modifiers.clone()).unwrap_or_default(),
                        kills: r.stats.kills,
                        deaths: r.stats.deaths,
                        assists: r.stats.assists,
                        score: r.stats.score,
                        damage: r.stats.damage,
                        damage_received: r.stats.damage_received,
                        headshot_kills: r.stats.headshot_kills,
                        healing_done: r.stats.healing_done,
                        captures: r.stats.captures,
                        objective_score: r.stats.objective_score,
                    }).collect();
                    let last_match_result = crate::backend::SavedMatchResult {
                        match_id: Some(plan.id),
                        map_key: plan.map.key.clone(),
                        mode_key: plan.mode.key.clone(),
                        score_limit: plan.rules.score_limit,
                        capacity: plan.capacity,
                        scores,
                        winners: winners.iter().map(|&t| t as usize).collect(),
                        local_team: member.team.map(|t| t as usize),
                        xp_before,
                        xp_after,
                        level_before,
                        level_after,
                        rows: saved_rows,
                    };
                    let (playtime_seconds, faction_playtime) = member.playtime();
                    member.badges.finish(super::badges::Finish {
                        kills: member.stats.kills,
                        objective_seconds: member.stats.capturing_time + member.stats.escorting,
                        contesting_seconds: member.stats.contesting_time,
                        top_objective_score: member.stats.objective_score > 0
                            && players.iter().all(|(_, _, _, _, stats, ..)| stats.objective_score <= member.stats.objective_score),
                        won: won && winners.len() == 1, scores, score_limit: plan.rules.score_limit,
                    });
                    let request = crate::backend::MatchCompleteRequest {
                        xp_gained,
                        kills: member.stats.kills,
                        deaths: member.stats.deaths,
                        assists: member.stats.assists,
                        headshots: member.stats.headshot_kills,
                        score: member.stats.score,
                        damage: member.stats.damage,
                        healing: member.stats.healing_done,
                        captures: member.stats.captures,
                        best_streak: member.stats.longest_streak,
                        playtime_seconds: playtime_seconds.max(1),
                        won,
                        lost,
                        mvp: mvp_conn == Some(member.conn()),
                        faction_playtime,
                        weapon_xp: weapon_xp_delta,
                        stat_deltas: {
                            let mut deltas = super::progression::match_badge_deltas(&member.stats, member.match_badge_stats.iter().chain(member.badges.counts()));
                            super::progression::add_match_challenge_deltas(&mut deltas, &member.stats, won, plan.mode.base());
                            deltas
                        },
                        stat_bests: member.badges.bests().clone(),
                        character_xp: member.match_character_xp.iter().map(|(id, &xp)| (id.to_guid(), xp)).collect(),
                        last_match_result,
                    };
                    let profile = member.admission.player.profile.clone();
                    let conn = member.conn();
                    let log = log.clone();
                    let anticheat = anticheat_report(member);
                    tokio::spawn(async move {
                        if let Err(error) = backend.record_match(&profile, &request).await {
                            log.event("progression-save-failed", json!({"conn": conn, "profile": profile, "error": format!("{error:#}")}));
                        }
                        if let Some(report) = anticheat
                            && let Err(error) = backend.report_anticheat(&profile, &report).await
                        {
                            log.event("anticheat-report-failed", json!({"conn": conn, "profile": profile, "error": format!("{error:#}")}));
                        }
                    });
                }
            }
            seat.send(("match-results", frames), &self.log);
        }
    }

    /// Creates the MVP's stand-in in every client when the victory screen starts, so it stands there
    /// before the presentation's cutscene binds it: the best player, as the results rank them.
    fn prepare_mvp(&mut self) {
        let Some(scene) = self.members.first().and_then(|seat| seat.member.build.mvp_scene.as_ref()) else { return };
        let Some(best) = self.members.iter().filter(|seat| seat.member.team.is_some())
            .min_by_key(|seat| super::match_info::rank(&seat.member.stats)) else { return };
        let Some(appearance) = best.member.appearance() else { return };
        let pose = super::equipped_cosmetic(best.member.build, &best.member.player.cosmetics, super::Slot::Pose);
        let female = appearance.character.and_then(|character| crate::content::get().character(character)).is_some_and(|character| character.female);
        let cutscene = scene.cutscene(pose, female);
        for seat in &mut self.members {
            let member = &mut seat.member;
            // The client plays the cutscene on the stage nearest its own soldier, so the stand-in waits there.
            let Some(stage) = member.match_plan().filter(|_| member.ready).and_then(|plan| {
                let at = member.gameplay.as_ref()?.player.position.position;
                plan.map.loading.as_ref()?.mvp_stages.iter().copied()
                    .min_by(|a, b| distance(a.position, at).total_cmp(&distance(b.position, at)))
            }) else { continue };
            let Ok(stand_in) = member.remote_npcs.allocate() else { continue };
            match super::mvp::stand_in(member.build, stage, &appearance, stand_in, member.server_clock(), &mut member.ids) {
                Ok(frames) => {
                    member.mvp_stand_in = Some((stand_in, cutscene));
                    seat.send(("mvp-stand-in", frames), &self.log);
                }
                Err(error) => self.log.event("mvp-scene-failed", json!({"instance": self.id, "conn": member.conn(), "error": format!("{error:#}")})),
            }
        }
    }

    /// Plays the MVP scene in every client with its stand-in. Without it the presentation state shows a black screen.
    fn show_mvp(&mut self) {
        for seat in &mut self.members {
            let member = &mut seat.member;
            let Some((stand_in, cutscene)) = member.mvp_stand_in else { continue };
            let frames = super::mvp::play(member.build, cutscene, stand_in, &mut member.ids);
            seat.send(("mvp-scene", frames), &self.log);
        }
    }

    fn hide_mvp(&mut self) {
        for seat in &mut self.members {
            let member = &mut seat.member;
            let Some((stand_in, cutscene)) = member.mvp_stand_in.take() else { continue };
            let frames = super::mvp::hide(member.build, cutscene, stand_in, &member.ids);
            seat.send(("mvp-scene-end", frames), &self.log);
        }
    }

    /// Answers Ultra008's target request: the first hostile, living soldier the aim names within range and sight is
    /// valid; the user dashes to it, so the movement check allows the distance, and the target takes the damage.
    fn teleport(&mut self, index: usize, targets: &super::skills::Targets, teleport: crate::content::Teleport) {
        let opened = self.opened_checkpoints();
        let user = &self.members[index].member;
        let (conn, team, now) = (user.conn(), user.team, user.server_clock());
        let collision = user.match_plan().and_then(|plan| collision::for_map(user.build, plan.map, opened));
        let collision = collision.as_ref();
        let player = &user.gameplay.as_ref().expect("a teleporter plays").player;
        let eye = above(player.position.position, EYE_HEIGHT);
        let able = team.is_some() && player.alive() && !player.abilities.locked(now);
        let chosen = if !able { None } else {
            targets.entities.iter().find_map(|&(entity, position)| {
                self.members.iter().enumerate().find_map(|(victim, seat)| {
                    let player = &seat.member.gameplay.as_ref()?.player;
                    let viewed = user.remotes.get(&seat.member.conn())?.as_ref()?.entity;
                    let at = player.position.position;
                    let body = above(at, BODY_HEIGHT);
                    (victim != index && viewed == entity && player.alive() && seat.member.team.is_some_and(|other| Some(other) != team)
                        && distance(eye, body) <= teleport.range + AIM_ALLOWANCE
                        && collision.is_none_or(|map| !map.blocked(eye, body, Query::Sight)))
                        .then_some((victim, (entity, position), at))
                })
            })
        };
        // `scr_pvp_gm_017` drops the detonator where a teleport starts.
        if chosen.is_some() { self.lose_detonator(conn, [eye[0], eye[1] - EYE_HEIGHT, eye[2]]); }
        let member = &mut self.members[index].member;
        if let Some((_, _, at)) = chosen {
            let gameplay = member.gameplay.as_mut().expect("a teleporter plays");
            let from = gameplay.player.position.position;
            gameplay.grant_teleport(distance(from, at) + 2.);
            // The user lands `TeleportOffset` (1 m) short of the target on the line between them, looking where they did.
            let (dx, dz) = (at[0] - from[0], at[2] - from[2]);
            let flat = (dx * dx + dz * dz).sqrt();
            if flat > TELEPORT_OFFSET {
                let (ux, uz) = (dx / flat, dz / flat);
                let position = [at[0] - ux * TELEPORT_OFFSET, at[1], at[2] - uz * TELEPORT_OFFSET];
                gameplay.teleport_to(crate::content::Spawn { position, angle: gameplay.player.position.angle });
            }
        }
        // The reply names no target, also for an accepted one: a named one starts the client's DashToTarget,
        // which turns the camera onto the target and leaves it there.
        if let Some(event) = member.build.events.validate_targets {
            let mut frames = super::events::announce(member.build, &mut member.ids, &[targets.instance]);
            frames.extend(targets.reply(event, &[], &member.ids));
            self.members[index].send(("teleport-targets", frames), &self.log);
        }
        self.log.event("teleport-targets", json!({"instance": self.id, "conn": conn, "candidates": targets.entities.len(),
            "valid": usize::from(chosen.is_some())}));
        if let Some((victim, (_, position), at)) = chosen {
            let victim = self.members[victim].member.conn();
            let gameplay = self.members[index].member.gameplay.as_mut().expect("a teleporter plays");
            let weapon = gameplay.player.inventory.skill_items().map(|items| items[0].1);
            if let Some(weapon) = weapon {
                let travel = distance(gameplay.player.position.position, at) / teleport.dash_speed.max(1.);
                let due = now + (travel * 1000.) as u64 + TELEPORT_STRIKE_MARGIN_MS;
                gameplay.teleport_strikes.push(super::gameplay::TeleportStrike { victim, weapon, origin: eye, impact: position,
                    amount: teleport.damage, due });
            }
        }
    }

    /// Lands accepted teleports' damage once their dash has had time to arrive; a user who died meanwhile deals none.
    fn teleport_strikes(&mut self) {
        for index in 0..self.members.len() {
            let member = &mut self.members[index].member;
            let now = member.server_clock();
            let Some(gameplay) = member.gameplay.as_mut() else { continue };
            if gameplay.teleport_strikes.is_empty() { continue; }
            let alive = gameplay.player.alive();
            let (due, waiting): (Vec<_>, Vec<_>) = gameplay.teleport_strikes.drain(..).partition(|strike| now >= strike.due);
            gameplay.teleport_strikes = if alive { waiting } else { Vec::new() };
            if !alive { continue; }
            for strike in due {
                let Some(victim) = self.index_of(strike.victim) else { continue };
                let living = self.members[victim].member.gameplay.as_ref().is_some_and(|practice| practice.player.alive());
                if !living { continue; }
                self.damage_player(index, victim, strike.weapon, PlayerHit { origin: strike.origin, impact: strike.impact,
                    part: TargetPart::Body, amount: strike.amount, rewind: 0, melee: false, hard_headed: false });
            }
        }
    }

    /// An unsuppressed shot is heard: `sense` shows its shooter on minimaps until it fades.
    fn hear_shots(&mut self, index: usize, shots: &[super::gameplay::AcceptedShot]) {
        let member = &mut self.members[index].member;
        let now = member.server_clock();
        let Some(player) = member.gameplay.as_mut().map(|gameplay| &mut gameplay.player) else { return };
        if shots.iter().any(|shot| !player.inventory.suppressed(shot.action.item)) { player.audible_until = now + AUDIBLE_SHOT_MS; }
    }

    /// Answers Hijack's candidate list. A hostile standing device the aim names changes to the
    /// hijacker's team and healer when it lies within the aim's range and sight; a hijacker under a
    /// disruption or still on cooldown takes nothing.
    fn hijack(&mut self, index: usize, targets: &super::skills::Targets, hijack: &crate::content::Hijack) {
        let opened = self.opened_checkpoints();
        #[derive(Clone, Copy)]
        enum HijackTarget {
            Deployment { kill: bool },
            ShockWire(Id),
        }
        let hijacker = &self.members[index].member;
        let (conn, team, now) = (hijacker.conn(), hijacker.team, hijacker.server_clock());
        let collision = hijacker.match_plan().and_then(|plan| collision::for_map(hijacker.build, plan.map, opened));
        let collision = collision.as_ref();
        let player = &hijacker.gameplay.as_ref().expect("a hijacker plays").player;
        let able = team.is_some() && player.alive() && !player.abilities.locked(now) && player.abilities.hijack_ready(now);
        // The hostile devices standing now, under the IDs the hijacker's own world gives them.
        let mut standing: Vec<(usize, HijackTarget, Id, [f32; 3])> = Vec::new();
        for (owner, seat) in self.members.iter().enumerate().filter(|_| able) {
            let Some(abilities) = seat.member.gameplay.as_ref().map(|gameplay| &gameplay.player.abilities) else { continue };
            let remote = hijacker.remotes.get(&seat.member.conn()).and_then(Option::as_ref);
            if let Some(deployment) = abilities.deployment.filter(|deployment| deployment.linked() && deployment.alive()
                && !deployment.expired(seat.member.server_clock())
                && deployment.team(seat.member.team).is_some_and(|device| Some(device) != team))
                && let Some(entity) = if owner == index { Some(deployment.entity) }
                    else { remote.and_then(|remote| remote.deployment_entity(deployment.instance)) }
            {
                standing.push((owner, HijackTarget::Deployment { kill: deployment.kill_on_hijack() }, entity, deployment.position()));
            }
            if seat.member.team.is_some_and(|wire_team| Some(wire_team) != team) {
                for wire in abilities.active_shock_wires() {
                    let viewed = if owner == index { Some(wire.object) }
                        else { remote.and_then(|remote| remote.shock_wire_entity(wire.object)) };
                    if let Some(entity) = viewed {
                        standing.push((owner, HijackTarget::ShockWire(wire.object), entity, wire.position));
                    }
                }
            }
        }
        let mut taken: Vec<(usize, HijackTarget, (Id, [f32; 3]))> = Vec::new();
        for &(entity, position) in &targets.entities {
            let Some(&(owner, kind, _, device)) = standing.iter().find(|candidate| candidate.2 == entity) else { continue };
            match hijack_reach(collision, player.position.position, device, Some(position), hijack.range) {
                Ok(()) => taken.push((owner, kind, (entity, position))),
                Err(reason) => self.log.event("hijack-refused", json!({"instance": self.id, "conn": conn, "owner": self.members[owner].member.conn(), "reason": reason,
                    "hijacker": player.position.position, "device": device, "reported": position})),
            }
        }
        // The client names only what its crosshair held at one instant, so a soldier crossing it or a ray that
        // just misses the device names nothing: the device under the aim counts then.
        let mut aimed = false;
        if taken.is_empty() {
            let aim = (player.position.angle, player.pitch);
            let nearest = standing.iter().filter(|candidate| hijack_reach(collision, player.position.position, candidate.3, None, hijack.range).is_ok())
                .filter_map(|candidate| off_aim(player.position.position, aim, candidate.3).map(|off| (off, candidate)))
                .filter(|&(off, _)| off <= HIJACK_AIM_RADIUS)
                .min_by(|a, b| a.0.total_cmp(&b.0));
            if let Some((_, &(owner, kind, entity, device))) = nearest {
                taken.push((owner, kind, (entity, above(device, DEVICE_SIGHT_POINTS[1]))));
                aimed = true;
            }
        }
        let mut sync_teams = false;
        let mut wires_swapped = false;
        for (owner, kind, _) in &taken {
            let owner = *owner;
            match kind {
                HijackTarget::Deployment { kill: true } => {
                    let member = &mut self.members[owner].member;
                    let now = member.server_clock();
                    let gameplay = member.gameplay.as_mut().expect("device owner");
                    if let Some(frames) = gameplay.player.abilities.cancel_hijacked_ads(member.build, &mut gameplay.player.inventory, &member.ids, now) {
                        self.members[owner].send(("hijacked-ads-cancelled", frames), &self.log);
                        self.show(owner);
                    }
                }
                HijackTarget::Deployment { kill: false } => {
                    sync_teams = true;
                    let member = &mut self.members[owner].member;
                    let now = member.server_clock();
                    let owner_conn = member.conn();
                    let gameplay = member.gameplay.as_mut().expect("device owner");
                    let (deployment, cooldown) = gameplay.player.abilities.take_over_deployment(conn, team, now);
                    let mut frames = Vec::new();
                    // Stop the original owner's deploy graph so their HUD immediately stops showing the hijacked
                    // turret as their active friendly device, and start their ability cooldown if applicable.
                    if let Some((script, delay)) = cooldown {
                        frames.extend(super::skills::stop(member.build, LOCAL_PLAYER, deployment.instance, &member.ids));
                        let seq = gameplay.player.inventory.sequence();
                        frames.extend(super::actions::SkillCooldownAction::start(member.build, LOCAL_PLAYER, seq, script, delay as f32 / 1000., &member.ids).unwrap_or_default());
                    }
                    // The owner's client takes a device's side from its owner: it is created again under the controller.
                    if gameplay.player.abilities.view_change(owner_conn, conn, now) {
                        frames.extend(super::events::remove_entity(member.build, deployment.entity, &member.ids));
                    }
                    frames.extend(team::message(member.build, deployment.entity, team, &member.ids));
                    self.members[owner].send(("hijacked-device", frames), &self.log);
                    self.show(owner);
                }
                HijackTarget::ShockWire(wire_object) => {
                    wires_swapped = true;
                    let taken_wire = {
                        let member = &mut self.members[owner].member;
                        let now = member.server_clock();
                        let gameplay = member.gameplay.as_mut().expect("wire owner");
                        gameplay.player.abilities.take_shock_wire(member.build, *wire_object, &member.ids, now)
                    };
                    if let Some((wire, lost_frames)) = taken_wire {
                        self.members[owner].send(("hijacked-wire-lost", lost_frames), &self.log);
                        self.show(owner);
                        let member = &mut self.members[index].member;
                        let gameplay = member.gameplay.as_mut().expect("a hijacker plays");
                        let new_object = gameplay.player.inventory.instance();
                        let new_source = gameplay.player.inventory.instance();
                        let gained_frames = gameplay.player.abilities.insert_hijacked_shock_wire(member.build, wire, new_object, new_source, &mut member.ids);
                        self.members[index].send(("hijacked-wire-gain", gained_frames), &self.log);
                        self.show(index);
                    }
                }
            }
        }
        if sync_teams { self.sync_teams(); }
        if wires_swapped { self.shock_wires(); }
        let valid: Vec<_> = taken.iter().map(|&(_, _, target)| target).collect();
        let member = &mut self.members[index].member;
        member.count_stat(super::progression::challenge_stat::HIJACKED_DEVICES, valid.len() as u32);
        member.badges.hijacked(valid.len() as u32);
        member.gameplay.as_mut().expect("a hijacker plays").player.abilities.hijack_answered(hijack, !valid.is_empty(), now);
        let Some(event) = member.build.events.validate_targets else { return };
        let mut frames = super::events::announce(member.build, &mut member.ids, &[targets.instance]);
        frames.extend(targets.reply(event, &valid, &member.ids));
        self.log.event("hijack-targets", json!({"instance": self.id, "conn": conn, "candidates": targets.entities.len(), "valid": valid.len(),
            "aimed": aimed, "able": able}));
        self.members[index].send(("hijack-targets", frames), &self.log);
    }

    fn damage_deployments(&mut self, shooter: usize, shot: &super::gameplay::AcceptedShot) {
        let sender = &self.members[shooter].member;
        let Some(team) = sender.team else { return; };
        let Some(weapon) = sender.build.combat.weapons.get(&shot.action.item_type) else { return; };
        if shot.action.rays.len() > shot.rounds as usize * weapon.bullets_per_round as usize { return; }
        let max_distance = weapon.ranges[2] * (1. + shot.bonus.ranges[2]);
        let mut damage = HashMap::<usize, (f32, [f32; 3])>::new();
        for ray in shot.action.rays.iter().filter(|ray| ray.shot.is_some()) {
            let hit = self.members.iter().enumerate().filter_map(|(index, seat)| {
                let deployment = seat.member.gameplay.as_ref()?.player.abilities.deployment?;
                // The authored shield body part is HostileOnly / AllyOnly penetration.
                if deployment.team(seat.member.team).is_none_or(|device_team| device_team == team) { return None; }
                let entity = if index == shooter { deployment.entity } else {
                    sender.remotes.get(&seat.member.conn())?.as_ref()?.deployment_entity(deployment.instance)?
                };
                // A blocking contact ends before the server's panels, so a named device gets the
                // weapon's range; a shot that did not name it must reach it on its own path.
                let reach = if ray.agents.contains(&entity) { max_distance } else {
                    super::skills::Deployment::reported_distance(ray)?.min(max_distance)
                };
                let (fraction, distance) = deployment.hit(ray, reach)?;
                Some((index, fraction, distance))
            }).min_by(|a, b| a.1.total_cmp(&b.1));
            if let Some((index, _, distance)) = hit {
                let amount = super::practice_targets::damage(weapon, shot.bonus, distance, crate::content::TargetPart::Body);
                if amount > 0. {
                    let hit = damage.entry(index).or_default();
                    *hit = (hit.0 + amount, along(ray.origin.unwrap_or(ray.end), ray.end, distance));
                }
            }
        }
        for (index, (amount, at)) in damage { self.damage_deployment(shooter, index, amount, shot.action.item_type, Some(at)); }
    }

    /// Bullets the shooter's client stopped at a hostile field's object (Drone Swarm's spike): the client names
    /// the object, under its own ID, in the round's contacts. The contact must lie at the object and in range.
    fn damage_field_objects(&mut self, shooter: usize, shot: &super::gameplay::AcceptedShot) {
        let sender = &self.members[shooter].member;
        let Some(team) = sender.team else { return; };
        let Some(weapon) = sender.build.combat.weapons.get(&shot.action.item_type) else { return; };
        if shot.action.rays.len() > shot.rounds as usize * weapon.bullets_per_round as usize { return; }
        let max_distance = weapon.ranges[2] * (1. + shot.bonus.ranges[2]);
        let mut damage = HashMap::<usize, (f32, [f32; 3])>::new();
        for ray in shot.action.rays.iter().filter(|ray| ray.shot.is_some()) {
            let Some(origin) = ray.origin else { continue; };
            let hit = self.members.iter().enumerate().find_map(|(index, seat)| {
                if index == shooter || seat.member.team.is_none_or(|owner| owner == team) { return None; }
                let field = seat.member.gameplay.as_ref()?.player.abilities.field?;
                let object = field.object()?;
                let entity = sender.remotes.get(&seat.member.conn())?.as_ref()?.field_object_entity(field.instance)?;
                let contact = ray.hits.iter().find(|hit| hit.entity == entity)?;
                (distance(contact.impact, object.position) <= FIELD_OBJECT_REACH).then(|| (index, distance(origin, contact.impact), contact.impact))
            });
            if let Some((index, range, impact)) = hit.filter(|&(_, range, _)| range <= max_distance) {
                let amount = super::practice_targets::damage(weapon, shot.bonus, range, crate::content::TargetPart::Body);
                if amount > 0. {
                    let hit = damage.entry(index).or_default();
                    *hit = (hit.0 + amount, impact);
                }
            }
        }
        for (index, (amount, at)) in damage { self.damage_field_object(Some(shooter), index, amount, shot.action.item_type, Some(at)); }
    }

    /// Bullets stopped at a hostile ultimate's object (the Aegis dome). A player's client names the dome, under its own
    /// ID, in the round's contacts; a bot's round ends on the dome's surface. Either must lie at the dome and in range.
    fn damage_skill_objects(&mut self, shooter: usize, shot: &super::gameplay::AcceptedShot) {
        let sender = &self.members[shooter].member;
        let Some(team) = sender.team else { return; };
        let Some(weapon) = sender.build.combat.weapons.get(&shot.action.item_type) else { return; };
        if shot.action.rays.len() > shot.rounds as usize * weapon.bullets_per_round as usize { return; }
        let max_distance = weapon.ranges[2] * (1. + shot.bonus.ranges[2]);
        let bot = sender.brain.is_some();
        // The dome moves with its owner: a player shot at it where their client showed it, up to this long ago.
        let rewind = match sender.gameplay.as_ref() {
            Some(gameplay) if !bot => plausibility::lag_comp_window(sender.latency.rtt(), gameplay.player.arrivals.jitter()).1,
            _ => 0,
        };
        let mut damage = HashMap::<usize, (f32, [f32; 3])>::new();
        let mut missed = None;
        for ray in shot.action.rays.iter().filter(|ray| ray.shot.is_some()) {
            let Some(origin) = ray.origin else { continue; };
            let hit = self.members.iter().enumerate().find_map(|(index, seat)| {
                if index == shooter || seat.member.team.is_none_or(|owner| owner == team) { return None; }
                let player = &seat.member.gameplay.as_ref()?.player;
                let skill = player.abilities.equipped?;
                skill.object()?;
                let entity = sender.remotes.get(&seat.member.conn())?.as_ref()?.skill_object_entity(skill.instance);
                let impact = if bot { ray.end } else { ray.hits.iter().find(|hit| Some(hit.entity) == entity)?.impact };
                let owner = seat.member.conn();
                let off = dome_offset(player.positions(seat.member.server_clock()).filter(|&(age, _)| age <= rewind)
                    .map(|(_, feet)| feet), origin, impact);
                if off.is_none_or(|off| off > AEGIS_DOME_TOLERANCE) {
                    if !bot { missed = Some((owner, off)); }
                    return None;
                }
                Some((index, distance(origin, impact), impact))
            });
            if let Some((index, range, impact)) = hit.filter(|&(_, range, _)| range <= max_distance) {
                let amount = super::practice_targets::damage(weapon, shot.bonus, range, crate::content::TargetPart::Body);
                if amount > 0. {
                    let hit = damage.entry(index).or_default();
                    *hit = (hit.0 + amount, impact);
                }
            }
        }
        if let Some((owner, off)) = missed {
            self.log.event("skill-object-rejected", json!({"instance": self.id, "attacker": self.members[shooter].member.conn(),
                "owner": owner, "offset": off, "rewindMs": rewind}));
        }
        for (index, (amount, at)) in damage { self.damage_skill_object(shooter, index, amount, shot.action.item_type, Some(at)); }
    }

    /// Tells every client that sees it about damage to a skill object of `owner`; the object's graph plays the hit.
    /// `object` is the owner's ID for it and `known` finds another client's.
    fn show_object_hit(&mut self, attacker: Option<usize>, owner: usize, object: Id, known: impl Fn(&remote_player::Remote) -> Option<Id>,
        weapon: Id, position: [f32; 3], damage: f32) {
        let owner_conn = self.members[owner].member.conn();
        let attacker_conn = attacker.map(|index| self.members[index].member.conn());
        for index in 0..self.members.len() {
            let member = &mut self.members[index].member;
            if member.brain.is_some() { continue; }
            let remote = |conn: usize| member.remotes.get(&conn).and_then(Option::as_ref);
            let Some(object) = (if index == owner { Some(object) } else { remote(owner_conn).and_then(&known) }) else { continue };
            let attacker = if attacker == Some(index) { LOCAL_PLAYER } else {
                attacker_conn.and_then(remote).map_or(Id::NULL, |remote| remote.entity)
            };
            let frames = super::damage_feedback::ObjectHit { attacker, object, weapon, position, damage }.message(member.build, &mut member.ids);
            if !frames.is_empty() { self.members[index].send(("object-hit", frames), &self.log); }
        }
    }

    /// Damages the ultimate's object of `owner` (the Aegis dome); its destroyer gets Skill Destroyed.
    /// `at` is where it was hit; None for its middle.
    fn damage_skill_object(&mut self, attacker: usize, owner: usize, amount: f32, weapon: Id, at: Option<[f32; 3]>) {
        let member = &self.members[owner].member;
        let Some(player) = member.gameplay.as_ref().map(|gameplay| &gameplay.player) else { return; };
        if let Some((mut skill, object)) = player.abilities.equipped.and_then(|skill| Some((skill, skill.object()?))) {
            let (instance, applied) = (skill.instance, skill.damage_object(0.).unwrap_or(0.).min(amount));
            let at = at.unwrap_or_else(|| above(player.position.position, 1.));
            self.show_object_hit(Some(attacker), owner, object, |remote| remote.skill_object_entity(instance), weapon, at, applied);
        }
        let member = &mut self.members[owner].member;
        let now = member.server_clock();
        let Some(gameplay) = member.gameplay.as_mut() else { return; };
        let ultra = gameplay.player.abilities.active_ultimate(&gameplay.player.inventory, now);
        let before = gameplay.player.abilities.equipped.and_then(|mut skill| skill.damage_object(0.)).unwrap_or(0.);
        let Some((frames, destroyed)) = gameplay.player.abilities.damage_skill_object(member.build, &mut gameplay.player.inventory, &member.ids, amount, now) else { return; };
        let owner_conn = member.conn();
        member.badges.blocked(super::badges::stat::HOME_DEFENDER, before.min(amount));
        self.count_device_damage(attacker, weapon, before.min(amount));
        self.log.event("skill-object-damaged", json!({"instance": self.id, "attacker": self.members[attacker].member.conn(),
            "owner": owner_conn, "amount": amount, "destroyed": destroyed}));
        self.members[owner].send(("skill-object-health", frames), &self.log);
        self.show(owner);
        if destroyed {
            let target = self.members[attacker].member.remotes.get(&owner_conn).and_then(|remote| Some(remote.as_ref()?.entity));
            self.credit_score_event(attacker, score_feedback::Kind::Destroyed(crate::content::DestroyedScore::SkillDestroyed),
                Some(super::abilities::ChargeEvent::SkillDestroyed), target, ultra, "skill-object-destroyed");
        }
    }

    /// Damages the field object of `owner` (Drone Swarm's spike); its destroyer gets Skill Destroyed.
    /// `at` is where it was hit; None for its base.
    fn damage_field_object(&mut self, attacker: Option<usize>, owner: usize, amount: f32, weapon: Id, at: Option<[f32; 3]>) {
        let field = self.members[owner].member.gameplay.as_ref().and_then(|gameplay| gameplay.player.abilities.field);
        if let Some((mut field, object)) = field.and_then(|field| Some((field, field.object()?))) {
            let (instance, applied) = (field.instance, field.damage_object(0.).unwrap_or(0.).min(amount));
            self.show_object_hit(attacker, owner, object.object, |remote| remote.field_object_entity(instance), weapon,
                at.unwrap_or(object.position), applied);
        }
        let member = &mut self.members[owner].member;
        let now = member.server_clock();
        let Some(practice) = member.gameplay.as_mut() else { return; };
        let before = practice.player.abilities.field.and_then(|mut field| field.damage_object(0.)).unwrap_or(0.);
        let ultra = practice.player.abilities.field.map(super::skills::Field::item_type);
        let Some((frames, destroyed)) = practice.player.abilities.damage_field_object(member.build, &practice.player.inventory, &member.ids, amount, now) else { return; };
        let owner_conn = member.conn();
        if let Some(attacker) = attacker { self.count_device_damage(attacker, weapon, before.min(amount)); }
        self.log.event("field-object-damaged", json!({"instance": self.id, "attacker": attacker.map(|index| self.members[index].member.conn()),
            "owner": owner_conn, "amount": amount, "destroyed": destroyed}));
        self.members[owner].send(("field-object-health", frames), &self.log);
        self.show(owner);
        if let Some(attacker) = attacker.filter(|_| destroyed) {
            let target = self.members[attacker].member.remotes.get(&owner_conn).and_then(|remote| Some(remote.as_ref()?.entity));
            self.credit_score_event(attacker, score_feedback::Kind::Destroyed(crate::content::DestroyedScore::SkillDestroyed),
                Some(super::abilities::ChargeEvent::SkillDestroyed), target, ultra, "field-object-destroyed");
        }
    }

    /// Damages a hostile device of `index` on the shooter's behalf with `weapon` and credits the blocker and the destroyer.
    /// `at` is where it was hit; None for its base.
    pub(super) fn damage_deployment(&mut self, shooter: usize, index: usize, amount: f32, weapon: Id, at: Option<[f32; 3]>) {
        let member = &mut self.members[index].member;
        let now = member.server_clock();
        let practice = member.gameplay.as_mut().expect("deployment owner");
        let before = practice.player.abilities.deployment.expect("hit deployment").remaining_health();
        let destroyed = practice.player.abilities.damage_deployment(amount, now);
        let applied = before.min(amount.max(0.));
        let deployment = practice.player.abilities.deployment.expect("hit deployment");
        let frames = if deployment.linked() {
            deployment.health(member.build, practice.player.snapshot_clock(member.build, now), &member.ids)
        } else { Vec::new() };
        let blocker = deployment.blocking().then(|| deployment.taken_by().map_or(member.conn(), |(conn, _)| conn));
        let owner_conn = member.conn();
        if !frames.is_empty() { self.members[index].send(("deployment-health", frames), &self.log); }
        if applied > 0. {
            self.confirm_deployment_hit(shooter, owner_conn, deployment, weapon, at.unwrap_or(deployment.position()), applied, destroyed);
        }
        self.show(index);
        self.count_device_damage(shooter, weapon, applied);
        if let Some(blocker) = blocker && applied > 0. {
            if super::progression::is_skill(deployment.weapon(), super::progression::skill_item::MAG_BARRIER)
                && let Some(seat) = self.members.iter_mut().find(|seat| seat.member.conn() == blocker) {
                seat.member.count_stat(super::progression::challenge_stat::MAG_BARRIER_BLOCKED, applied.round() as u32);
                seat.member.badges.blocked(super::badges::stat::BRICK_WALL, applied);
            }
            let shooter_conn = self.members[shooter].member.conn();
            let savior = self.index_of(blocker)
                .is_some_and(|blocker| self.saved_teammate(blocker, shooter_conn));
            self.credit_support(blocker, score_feedback::Kind::Blocking, shooter_conn, applied, savior);
        }
        if destroyed { self.credit_destroyed(shooter, index, deployment); }
    }

    /// The shooter's hit marker for a device. Devices are agents (NPCs), so the soldiers' damage notification serves them.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn confirm_deployment_hit(&mut self, shooter: usize, owner: usize, deployment: super::skills::Deployment, weapon: Id,
        position: [f32; 3], damage: f32, killed: bool) {
        let member = &mut self.members[shooter].member;
        if member.brain.is_some() { return; }
        let target = if member.conn() == owner { Some(deployment.entity) } else {
            member.remotes.get(&owner).and_then(|remote| remote.as_ref()?.deployment_entity(deployment.instance))
        };
        let (Some(target), Some(origin)) = (target, member.gameplay.as_ref().map(|gameplay| above(gameplay.player.position.position, 1.5))) else { return };
        let frames = super::damage_feedback::Hit { source: LOCAL_PLAYER, target, weapon, origin, position,
            part: crate::content::TargetPart::Body, damage, health_lost: (damage.round() as i32).max(1), killed }.message(member.build, &mut member.ids);
        self.members[shooter].send(("deployment-hit", frames), &self.log);
    }

    /// Damage the attacker's `weapon` did to a hostile device (deployment, Shock Wire, Aegis dome, Drone Swarm spike):
    /// the "damage enemy equipment" statistics. `applied` is what the device lost, not the overkill.
    pub(super) fn count_device_damage(&mut self, attacker: usize, weapon: Id, applied: f32) {
        if !applied.is_finite() || applied <= 0. { return; }
        self.members[attacker].member.count_medal(super::progression::ActionMedal::Demolish, applied.round() as u32);
        for (stat, amount) in super::progression::device_damage_stats(weapon, applied.round() as u32) {
            self.members[attacker].member.count_stat(stat, amount);
        }
    }

    /// The destroyer of `owner`'s device gets the device's score popup (stacking like kills) and ultimate charge.
    pub(super) fn credit_destroyed(&mut self, shooter: usize, owner: usize, deployment: super::skills::Deployment) {
        let owner_conn = self.members[owner].member.conn();
        let target = if owner == shooter { Some(deployment.entity) }
            else { self.members[shooter].member.remotes.get(&owner_conn).and_then(|remote| remote.as_ref()?.deployment_entity(deployment.instance)) };
        self.credit_score_event(shooter, score_feedback::Kind::Destroyed(deployment.destroyed_score()),
            Some(super::abilities::ChargeEvent::SkillDestroyed), target, None, "device-destroyed");
    }

    pub(super) fn credit_grenade_defuse(&mut self, ads_owner: usize, target_owner: usize) {
        let target_conn = self.members[target_owner].member.conn();
        let player = &mut self.members[target_owner].member.gameplay.as_mut().expect("a thrower plays").player;
        player.ads_destroyed_gadgets += 1;
        let count = player.ads_destroyed_gadgets;
        for index in 0..self.members.len() {
            let member = &self.members[index].member;
            let metadata = member.build.ads_destroyed_gadget_metadata;
            let entity = if index == target_owner { LOCAL_PLAYER } else {
                let Some(remote) = member.remotes.get(&target_conn).and_then(|remote| remote.as_ref()) else { continue; };
                remote.entity
            };
            let frames = super::events::metadata_sync(member.build, entity,
                &[(metadata, super::events::MetaValue::Int(count))], &member.ids);
            self.members[index].send(("ads-blocked", frames), &self.log);
        }
        let creditee = self.members[ads_owner].member.gameplay.as_ref()
            .and_then(|g| g.player.abilities.deployment)
            .and_then(|d| d.taken_by())
            .and_then(|(conn, _)| self.index_of(conn))
            .unwrap_or(ads_owner);
        let target = self.members[creditee].member.remotes.get(&target_conn).and_then(|r| Some(r.as_ref()?.entity));
        self.members[creditee].member.count_stat(super::progression::challenge_stat::ADS_INTERCEPTIONS, 1);
        self.members[creditee].member.badges.intercepted();
        self.credit_score_event(creditee, score_feedback::Kind::GrenadeDefuse, None, target, None, "ads-defuse");
    }

    fn credit_score_event(&mut self, receiver: usize, kind: score_feedback::Kind, charge: Option<super::abilities::ChargeEvent>,
        target: Option<Id>, source_item: Option<Id>, tag: &'static str) {
        let member = &mut self.members[receiver].member;
        let now = member.server_clock();
        member.stats.score += kind.score(member.build);
        let gameplay = member.gameplay.as_mut().expect("a scorer plays");
        let mut frames = charge.map_or_else(Vec::new, |event| {
            gameplay.player.abilities.add_charge(member.build, &gameplay.player.inventory, event, &member.ids)
        });
        if let Some(target) = target {
            if gameplay.destroyed_popup.kind() != kind { gameplay.destroyed_popup = score_feedback::Popup::new(kind); }
            let source = source_item.and_then(|item| member.build.event_sources.weapons.get(&item)).copied().unwrap_or_default();
            let record = score_feedback::Record { target, source, clock: gameplay.player.snapshot_clock(member.build, now),
                streak: 0, kill_assist: false, savior: false, objective: None };
            frames.extend(gameplay.destroyed_popup.add(member.build, record, now, &member.ids));
        }
        if !frames.is_empty() { self.members[receiver].send((tag, frames), &self.log); }
        self.sync_match_roster(false);
    }

    /// RShared_MeleePushNetworkEvent: the client names the soldier its melee reached. This is also
    /// Blitz Shield's bash; `myCanImpact` is off, so the shield adds no impact damage of its own.
    fn melee(&mut self, index: usize, body: &[u8]) {
        let opened = self.opened_checkpoints();
        let sender = &self.members[index].member;
        let season3 = sender.build.codec == crate::build::Codec::Season3;
        // S3 follows the swing direction with its kind: 1 a tap (MeleePush), 2 a held swing (MeleeSpecial).
        let parsed = (|| -> anyhow::Result<(Id, bool)> {
            let mut r = crate::wire::Reader::new(body);
            let target = r.raw_id()?;
            r.finite_vec3()?;
            let special = if season3 {
                match r.byte()? { 1 => false, 2 => true, kind => anyhow::bail!("melee kind {kind}") }
            } else { false };
            Ok((target, special))
        })();
        let Ok((target, special)) = parsed else {
            self.log.event("melee-rejected", json!({"conn": sender.conn(), "reason": "malformed"}));
            return;
        };
        let (Some(team), Some(gameplay), Some(melee)) = (sender.team, sender.gameplay.as_ref(), sender.build.combat.melee)
            else { return; };
        let player = &gameplay.player;
        if !player.alive() || gameplay.combat_statuses.iter().any(|status| status.kind.blocks_melee && sender.server_clock() < status.until) { return; }
        // Only a faction with `myMeleeSpecialEnabled` binds the held swing (Assassins' Hidden Blade).
        let damage = if special {
            let Some(damage) = player.melee_special_damage() else {
                self.log.event("melee-rejected", json!({"conn": sender.conn(), "reason": "special"}));
                return;
            };
            damage
        } else { melee.damage };
        let origin = player.position.position;
        let collision = sender.match_plan().and_then(|plan| collision::for_map(sender.build, plan.map, opened));
        let collision = collision.as_ref();
        enum MeleeTarget {
            Soldier(usize, [f32; 3]),
            Deployment(usize, [f32; 3]),
            ShockWire(usize, Id, [f32; 3]),
        }
        let Some(hit) = self.members.iter().enumerate().find_map(|(other, seat)| {
            let remote = sender.remotes.get(&seat.member.conn())?.as_ref()?;
            let other_gameplay = seat.member.gameplay.as_ref()?;
            let victim = &other_gameplay.player;
            if remote.entity == target && victim.alive() && seat.member.team.is_some_and(|other| other != team) {
                return Some(MeleeTarget::Soldier(other, victim.position.position));
            }
            if let Some(deployment) = other_gameplay.player.abilities.deployment
                && deployment.linked() && deployment.alive() && !deployment.expired(seat.member.server_clock())
                && deployment.team(seat.member.team).is_some_and(|d_team| d_team != team)
                && remote.deployment_entity(deployment.instance) == Some(target)
            {
                return Some(MeleeTarget::Deployment(other, deployment.position()));
            }
            if seat.member.team.is_some_and(|w_team| w_team != team) {
                for wire in other_gameplay.player.abilities.active_shock_wires() {
                    if remote.shock_wire_entity(wire.object) == Some(target) {
                        return Some(MeleeTarget::ShockWire(other, wire.object, wire.position));
                    }
                }
            }
            None
        }) else {
            let wires: Vec<String> = self.members.iter().filter_map(|seat| {
                let remote = sender.remotes.get(&seat.member.conn())?.as_ref()?;
                let gameplay = seat.member.gameplay.as_ref()?;
                Some(gameplay.player.abilities.active_shock_wires().iter()
                    .map(|wire| format!("{:?}", remote.shock_wire_entity(wire.object))).collect::<Vec<_>>())
            }).flatten().collect();
            self.log.event("melee-unmatched", json!({"conn": sender.conn(), "target": format!("{target:?}"), "wires": wires}));
            return;
        };
        let impact_current = match hit {
            MeleeTarget::Soldier(_, at) | MeleeTarget::Deployment(_, at) | MeleeTarget::ShockWire(_, _, at) => at,
        };
        let attacker_rtt = sender.latency.rtt();
        let attacker_jitter = player.arrivals.jitter();
        let lag_comp = self.instances.lag_compensation;
        let netcode_debug = self.instances.netcode_debug && sender.brain.is_none();
        let (target_rewind, max_rewind) = if lag_comp {
            plausibility::lag_comp_window(attacker_rtt, attacker_jitter)
        } else {
            (0, 0)
        };
        let (impact, melee_rewind) = match hit {
            MeleeTarget::Soldier(victim, _) if lag_comp => {
                let target = &self.members[victim].member;
                let target_clock = target.server_clock();
                let target_player = &target.gameplay.as_ref().expect("victim plays").player;
                let current_pose = target_player.current_pose(target_clock);
                let (age, pose, _) = target_player.trail.closest_interpolated(target_clock, current_pose, origin, max_rewind);
                (pose.position, age)
            }
            _ => (impact_current, 0),
        };
        let range_current = distance(origin, impact_current);
        let range = match hit {
            MeleeTarget::ShockWire(_, _, _) => {
                let d = distance(origin, impact);
                (d - 0.5).max(0.)
            }
            _ => distance(origin, impact),
        };
        let reason = if range > melee.range + MELEE_TOLERANCE { Some("range") }
            else if collision.is_some_and(|collision| !in_sight(collision, origin, above(impact, 0.25))
                && !in_sight(collision, origin, above(impact_current, 0.25))) { Some("sight") } else { None };
        if netcode_debug && let MeleeTarget::Soldier(victim, _) = hit {
            let target = &self.members[victim].member;
            self.log.event("netcode-melee", json!({
                "instance": self.id, "lagComp": lag_comp,
                "attacker": sender.conn(), "attackerName": sender.admission.player.name,
                "victim": target.conn(), "victimName": target.admission.player.name,
                "attackerRttMs": attacker_rtt, "attackerJitterMs": attacker_jitter,
                "victimRttMs": target.latency.rtt(),
                "targetRewindMs": target_rewind, "matchedRewindMs": melee_rewind, "maxRewindMs": max_rewind,
                "rangeCurrent": range_current, "rangeRewound": range,
                "accepted": reason.is_none(), "rejectReason": reason,
            }));
        }
        if let Some(reason) = reason {
            self.log.event("melee-rejected", json!({"conn": sender.conn(), "reason": reason, "range": range}));
            return;
        }
        let member = &mut self.members[index].member;
        let now = member.server_clock();
        let player = &mut member.gameplay.as_mut().expect("the attacker plays").player;
        if !player.take_melee(now, melee.interval_ms) { return; }
        // A bash credits the held shield (`70` dmg for Flash Shield `ultra005`, base melee for Blitz Shield), not the stowed weapon.
        let (bash_damage, weapon) = player.abilities.shield_melee(damage, player.inventory.ability().map(|(_, item_type)| item_type));
        let frames = player.abilities.end_status(member.build, &member.ids, now);
        if !frames.is_empty() { self.members[index].send(("melee-end-status", frames), &self.log); }
        match hit {
            MeleeTarget::Soldier(victim, _) => {
                self.damage_player(index, victim, weapon, PlayerHit { origin, impact, part: TargetPart::Body, amount: bash_damage, rewind: melee_rewind, melee: true, hard_headed: false });
            }
            MeleeTarget::Deployment(owner, _) => self.damage_deployment(index, owner, damage, weapon, None),
            MeleeTarget::ShockWire(owner, object, _) => self.damage_shock_wire_by(index, owner, object, damage, weapon),
        }
    }

    /// Adds a reveal to hostile players in range, or with no duration removes the group's reveal.
    fn reveal(&mut self, index: usize, group: Id, detection: crate::content::Detection, duration_ms: Option<u64>) {
        let sender = &self.members[index].member;
        let (Some(team), Some(gameplay)) = (sender.team, sender.gameplay.as_ref()) else { return };
        let (at, conn) = (gameplay.player.position.position, sender.conn());
        let log = &self.log;
        for seat in &mut self.members {
            let member = &mut seat.member;
            if member.team.is_none_or(|other| other == team) { continue; }
            let Some(Some(source)) = member.remotes.get(&conn).map(|remote| remote.as_ref().map(|remote| remote.entity)) else { continue };
            let build = member.build;
            let Some(gameplay) = member.gameplay.as_mut() else { continue };
            let player = &mut gameplay.player;
            let revealed = player.revealed_by.iter().any(|&(g, _)| g == group);
            match duration_ms {
                Some(_) if revealed || !player.alive() || distance(at, player.position.position) > detection.radius as f32 => continue,
                Some(_) => player.revealed_by.push((group, conn)),
                None if !revealed => continue,
                None => player.revealed_by.retain(|&(g, _)| g != group),
            }
            let mut frames = super::events::announce(build, &mut member.ids, &[group]);
            frames.extend(super::skills::pulse_state(build, LOCAL_PLAYER, group, source, duration_ms, detection.pulse_type, &member.ids));
            seat.send(("pulse-state", frames), log);
        }
        if duration_ms.is_some() {
            let revealed = self.members.iter().filter(|seat| seat.member.gameplay.as_ref().is_some_and(|gameplay|
                gameplay.player.alive() && gameplay.player.revealed_by.iter().any(|&(_, by)| by == conn))).count();
            self.members[index].member.badges.revealed(revealed);
        }
    }

    /// Starts the native "you were detected" warning on hostile players in range.
    fn warn_detected(&mut self, index: usize, script: Id, radius: f32) {
        let sender = &self.members[index].member;
        let (Some(team), Some(gameplay)) = (sender.team, sender.gameplay.as_ref()) else { return };
        let at = gameplay.player.position.position;
        let log = &self.log;
        for seat in &mut self.members {
            let member = &mut seat.member;
            if member.team.is_none_or(|other| other == team) { continue; }
            let build = member.build;
            let Some(gameplay) = member.gameplay.as_mut() else { continue };
            let player = &mut gameplay.player;
            if !player.alive() || distance(at, player.position.position) > radius { continue; }
            // The graph allows one instance, so the previous warning must go for this one to show.
            let previous = player.warning_graph.replace(player.inventory.instance());
            let graph = player.warning_graph.expect("just replaced");
            let mut frames = previous.map_or_else(Vec::new, |previous| super::skills::stop(build, LOCAL_PLAYER, previous, &member.ids));
            frames.extend(super::events::announce(build, &mut member.ids, &[script, graph]));
            frames.extend(super::skills::start(build, LOCAL_PLAYER, script, graph, &member.ids));
            seat.send(("pulse-warning", frames), log);
        }
    }

    /// The shooter's hit marker for a shot its target's shield stopped.
    fn confirm_shield_hit(&mut self, shooter: usize, victim: usize, action: &super::actions::WeaponAction, hit: PlayerHit) {
        let victim_conn = self.members[victim].member.conn();
        let member = &mut self.members[shooter].member;
        let Some(Some(remote)) = member.remotes.get(&victim_conn) else { return; };
        let feedback = super::damage_feedback::Hit { source: LOCAL_PLAYER, target: remote.entity, weapon: action.item_type, origin: hit.origin,
            position: hit.impact, part: hit.part, damage: hit.amount, health_lost: 0, killed: false };
        let frames = feedback.message(member.build, &mut member.ids);
        self.members[shooter].send(("shield-hit", frames), &self.log);
    }

    /// Whether a round from `origin` reached `impact` through cover: a surface that stops sight but not shots.
    fn through_cover(&self, shooter: usize, origin: [f32; 3], impact: [f32; 3]) -> bool {
        let member = &self.members[shooter].member;
        member.match_plan().and_then(|plan| collision::for_map(member.build, plan.map, self.opened_checkpoints()))
            .is_some_and(|collision| collision.blocked_beyond_panes(origin, impact, Query::Sight))
    }

    /// The match medals a kill counts for. Runs before the kill changes the shooter's streak.
    fn count_kill_medals(&mut self, shooter: usize) {
        use super::progression::ActionMedal::*;
        let first = !std::mem::replace(&mut self.first_blood, true);
        let one_life = self.match_flow.as_ref().is_some_and(|flow| flow.elimination());
        let team = self.members[shooter].member.team;
        let alive = |seat: &Seat| seat.member.gameplay.as_ref().is_some_and(|gameplay| gameplay.player.alive());
        let last = one_life && alive(&self.members[shooter]) && self.members.iter().filter(|seat| seat.member.team == team).count() > 1
            && self.members.iter().filter(|seat| seat.member.team == team && alive(seat)).count() == 1;
        let member = &mut self.members[shooter].member;
        let now = member.server_clock();
        let multikill = member.last_kill_at.replace(now).is_some_and(|at| now.saturating_sub(at) <= MULTIKILL_MS);
        // The kill about to be counted for a living shooter is the `streak + 1`th of this life.
        let spree = member.gameplay.as_ref().is_some_and(|gameplay| gameplay.player.alive() && (gameplay.player.streak + 1) % 3 == 0);
        if first { member.count_medal(FirstBlood, 1); }
        if last { member.count_medal(LastOneStanding, 1); }
        if multikill { member.count_medal(Multikill, 1); }
        if spree { member.count_medal(Killstreak, 3); }
    }

    /// Savior: the killed enemy damaged one of the shooter's living teammates within `SAVIOR_WINDOW_MS`.
    fn saved_teammate(&self, shooter: usize, enemy: usize) -> bool {
        let shooter = &self.members[shooter].member;
        let Some(team) = shooter.team else { return false };
        self.members.iter().map(|seat| &seat.member).filter(|member| member.conn() != shooter.conn() && member.team == Some(team))
            .any(|member| {
                let now = member.server_clock();
                member.gameplay.as_ref().is_some_and(|gameplay| gameplay.player.alive() && gameplay.player.attackers.iter()
                    .any(|attacker| attacker.conn == enemy && now.saturating_sub(attacker.at) <= SAVIOR_WINDOW_MS))
            })
    }

    /// Host changes to the whole match: time left and team scores.
    fn match_command(&mut self, command: admin::Command) -> anyhow::Result<Value> {
        let flow = self.match_flow.as_mut().expect("a match world");
        match command {
            admin::Command::FastMatch => {
                flow.fast_start();
                Ok(json!({"instance": self.id, "fast": true}))
            }
            admin::Command::TimeLeft(left) => {
                let snapshot = flow.set_time_left(crate::game::time::now(), left)?;
                for seat in &mut self.members {
                    if !seat.member.ready { continue; }
                    let frames = seat.member.match_state(&snapshot);
                    seat.send(frames, &self.log);
                }
                Ok(json!({"instance": self.id, "timeLeft": left.as_secs()}))
            }
            admin::Command::Score(alpha, bravo) => {
                flow.set_scores([alpha, bravo]);
                self.send_scores([alpha, bravo]);
                Ok(json!({"instance": self.id, "alpha": alpha, "bravo": bravo}))
            }
            admin::Command::BotAmmo(enabled) => {
                let mut count = 0usize;
                for seat in &mut self.members {
                    if seat.member.brain.is_none() { continue; }
                    if let Some(gameplay) = seat.member.gameplay.as_mut() {
                        gameplay.player.set_infinite_ammo(seat.member.build, enabled, &seat.member.ids);
                        count += 1;
                    }
                }
                Ok(json!({"instance": self.id, "bots": count, "infiniteAmmo": enabled}))
            }
            admin::Command::Bots(command) => {
                // A bot has no client: its own replies are dropped, and observers follow its respawn and kit as usual.
                let mut bots = Vec::new();
                for seat in self.members.iter_mut().filter(|seat| seat.member.brain.is_some()) {
                    let clock = seat.member.server_clock();
                    let (answer, _) = seat.member.admin(&command, clock)?;
                    bots.push(json!({"conn": seat.member.conn(), "answer": answer}));
                }
                Ok(json!({"instance": self.id, "bots": bots}))
            }
            admin::Command::BotControl { target, action } => {
                let matches_target = |seat: &Seat| -> bool {
                    if seat.member.brain.is_none() { return false; }
                    match &target {
                        admin::BotTarget::All => true,
                        admin::BotTarget::Team(team) => seat.member.team == Some(*team),
                        admin::BotTarget::Conn(conn) => seat.member.conn() == *conn,
                        admin::BotTarget::Name(name) => {
                            let lower = name.to_ascii_lowercase();
                            let player_name = seat.member.admission.player.name.to_ascii_lowercase();
                            player_name == lower || player_name.contains(&lower)
                        }
                    }
                };
                if matches!(action, admin::BotAction::List) {
                    let mut bots = Vec::new();
                    for seat in self.members.iter().filter(|seat| seat.member.brain.is_some()) {
                        let brain = seat.member.brain.as_ref().expect("bot brain");
                        let gameplay = seat.member.gameplay.as_ref();
                        let player = gameplay.map(|g| &g.player);
                        let weapon = player.and_then(|p| p.inventory.held_weapon());
                        let (ability, ultimate) = player.and_then(|p| p.inventory.skill_items())
                            .map_or((None, None), |[(_, u), (_, a)]| (Some(a.to_guid()), Some(u.to_guid())));
                        let active_skill = player.and_then(|p| p.abilities.equipped)
                            .and_then(|skill| player?.inventory.skill_items()?.into_iter().find(|(id, _)| *id == skill.item).map(|(_, t)| t.to_guid()));
                        bots.push(json!({
                            "conn": seat.member.conn(),
                            "name": seat.member.admission.player.name,
                            "team": seat.member.team,
                            "alive": player.is_some_and(|p| p.alive()),
                            "health": player.map(|p| p.health),
                            "faction": player.and_then(|p| p.applied).map(|a| a.faction),
                            "ability": ability,
                            "ultimate": ultimate,
                            "ultimateCharge": player.map(|p| p.abilities.charge()),
                            "weapon": weapon.map(|w| json!({"itemType": w.item_type.to_guid(), "clip": w.ammo.clip, "reserve": w.ammo.reserve})),
                            "activeSkill": active_skill,
                            "brain": brain.debug_state(),
                        }));
                    }
                    return Ok(json!({"instance": self.id, "bots": bots}));
                }
                let mut results = Vec::new();
                for seat in self.members.iter_mut().filter(|seat| matches_target(seat)) {
                    let conn = seat.member.conn();
                    let name = seat.member.admission.player.name.clone();
                    let answer = match &action {
                        admin::BotAction::List => unreachable!(),
                        admin::BotAction::Player(cmd) => {
                            let clock = seat.member.server_clock();
                            seat.member.admin(cmd, clock)?.0
                        }
                        admin::BotAction::Mode(mode) => {
                            seat.member.brain.as_mut().expect("bot brain").set_control_mode(*mode);
                            json!({"mode": format!("{mode:?}").to_lowercase()})
                        }
                        admin::BotAction::Move(goal) => {
                            seat.member.brain.as_mut().expect("bot brain").set_move_goal(*goal);
                            json!({"moveGoal": goal})
                        }
                        admin::BotAction::Use(kind) => {
                            seat.member.brain.as_mut().expect("bot brain").force_use(*kind);
                            json!({"forceUse": format!("{kind:?}").to_lowercase()})
                        }
                    };
                    results.push(json!({"conn": conn, "name": name, "answer": answer}));
                }
                anyhow::ensure!(!results.is_empty(), "no matching bot found for {target:?}");
                Ok(json!({"instance": self.id, "bots": results}))
            }
            _ => unreachable!("only match commands"),
        }
    }

    fn send_scores(&self, scores: [i32; 2]) {
        for seat in &self.members {
            if seat.member.ready && seat.member.match_plan().is_some() {
                seat.send(("team-scores", super::match_info::team_scores(seat.member.build, scores)), &self.log);
            }
        }
    }

    /// A member who helped kill a player another member killed: a Kill Assist counts as a kill ("Assist Counts as Kill")
    /// in the popup, the statistics and for weapon XP; a Damage Assist has its own.
    fn credit_assist(&mut self, conn: usize, victim_conn: usize, kill_assist: bool) {
        let victim_is_bot = self.members.iter().any(|s| s.member.conn() == victim_conn && s.member.brain.is_some());
        let xp_factor = if victim_is_bot { self.instances.bot_xp_multiplier } else { 1.0 };
        let Some(seat) = self.members.iter_mut().find(|seat| seat.member.conn() == conn) else { return; };
        let member = &mut seat.member;
        let now = member.server_clock();
        let Some(gameplay) = member.gameplay.as_mut() else { return; };
        let kind = if kill_assist { score_feedback::Kind::Kill } else { score_feedback::Kind::DamageAssist };
        let assist_score = kind.score(member.build);
        if kill_assist {
            member.stats.kills += 1;
            member.stats.player_kills += i32::from(!victim_is_bot);
        } else {
            member.stats.assists += 1;
        }
        member.stats.score += assist_score;
        let assist_weapon = gameplay.player.inventory.equipped_item();
        let events = &super::progression::config().weapon_xp.events;
        let assist_xp = if kill_assist { events.kill } else { events.damage_assist };
        let Some(Some(remote)) = member.remotes.get(&victim_conn) else { return; };
        let record = score_feedback::Record { target: remote.entity, source: 0, clock: gameplay.player.snapshot_clock(member.build, now),
            streak: 0, kill_assist, savior: false, objective: None };
        let popup = if kill_assist { &mut gameplay.popup } else { &mut gameplay.assist_popup };
        let mut frames = popup.add(member.build, record, now, &member.ids);
        let event = if kill_assist { super::abilities::ChargeEvent::KillAssist } else { super::abilities::ChargeEvent::DamageAssist };
        frames.extend(gameplay.player.abilities.add_charge(member.build, &gameplay.player.inventory, event, &member.ids));
        frames.extend(member.award_player_xp(scale_xp_i32(assist_score, xp_factor)));
        if let Some(weapon) = assist_weapon {
            frames.extend(member.award_weapon_xp(weapon, scale_xp_u32(assist_xp, xp_factor)));
        }
        seat.send(("player-assist", frames), &self.log);
    }

    /// Support ability assists on a kill: Intel Suit for each teammate whose pulse revealed the victim,
    /// and Shock Wire for the teammate whose wire was actively shocking the victim.
    fn count_kill_support_skill_stats(&mut self, shooter_conn: usize, revealers: &[usize], shock_wire_owner: Option<usize>) {
        use super::progression::{challenge_stat, is_skill, skill_item};
        let mut counted_revealers = Vec::new();
        for &conn in revealers {
            if conn == shooter_conn || counted_revealers.contains(&conn) { continue; }
            counted_revealers.push(conn);
            let Some(seat) = self.members.iter_mut().find(|seat| seat.member.conn() == conn) else { continue; };
            let Some(ability) = seat.member.gameplay.as_ref().and_then(|gameplay| gameplay.player.applied).map(|applied| applied.ability) else { continue; };
            if is_skill(ability, skill_item::INTEL_SUIT) {
                seat.member.count_stat(challenge_stat::INTEL_SUIT_ASSISTS, 1);
            }
        }
        if let Some(owner_conn) = shock_wire_owner.filter(|&conn| conn != shooter_conn)
            && let Some(seat) = self.members.iter_mut().find(|seat| seat.member.conn() == owner_conn) {
            seat.member.count_stat(challenge_stat::SHOCK_WIRE_KILLS_OR_ASSISTS, 1);
        }
    }

    /// Healing or blocking by `conn` for `other` (the teammate healed, the enemy blocked): each completed interval
    /// scores a record that names `other`, with the type's Savior bonus when `savior`.
    fn credit_support(&mut self, conn: usize, kind: score_feedback::Kind, other: usize, amount: f32, savior: bool) {
        let xp_factor = if kind == score_feedback::Kind::Blocking {
            if self.members.iter().any(|s| s.member.conn() == other && s.member.brain.is_some()) {
                self.instances.bot_xp_multiplier
            } else {
                1.0
            }
        } else {
            let team = self.members.iter().find(|s| s.member.conn() == conn).and_then(|s| s.member.team);
            self.match_xp_factor(team)
        };
        let Some(seat) = self.members.iter_mut().find(|seat| seat.member.conn() == conn) else { return; };
        let member = &mut seat.member;
        if kind == score_feedback::Kind::Blocking {
            member.count_stat(super::progression::challenge_stat::DAMAGE_BLOCKED, amount.round() as u32);
            member.count_medal(super::progression::ActionMedal::Block, amount.round() as u32);
        }
        let now = member.server_clock();
        let Some(gameplay) = member.gameplay.as_mut() else { return; };
        let Some(Some(remote)) = member.remotes.get(&other) else { return; };
        let record = score_feedback::Record { target: remote.entity, source: 0, clock: gameplay.player.snapshot_clock(member.build, now),
            streak: 0, kill_assist: false, savior, objective: None };
        let popup = if kind == score_feedback::Kind::Heal { &mut gameplay.heal_popup } else { &mut gameplay.blocking_popup };
        let (score, mut frames) = popup.accumulate(member.build, other, amount, record, now, &member.ids);
        if score == 0 { return; }
        member.stats.score += score;
        frames.extend(member.award_player_xp(scale_xp_i32(score, xp_factor)));
        seat.send(("support-score", frames), &self.log);
        self.sync_match_roster(false);
    }

    /// Objective score event (Capturing, Clearing, Captured, Cleared, Assist, Contesting, Re-Capturing).
    fn credit_objective(&mut self, conn: usize, kind: score_feedback::Kind, target: Id) {
        let team = self.members.iter().find(|s| s.member.conn() == conn).and_then(|s| s.member.team);
        let xp_factor = self.match_xp_factor(team);
        let Some(seat) = self.members.iter_mut().find(|seat| seat.member.conn() == conn) else { return; };
        let member = &mut seat.member;
        let now = member.server_clock();
        let Some(gameplay) = member.gameplay.as_mut() else { return; };
        let points = kind.score(member.build);
        member.stats.score += points;
        member.stats.objective_score += points;
        member.badges.objective(kind);
        let obj_weapon = gameplay.player.inventory.equipped_item();
        let record = score_feedback::Record { target, source: 0, clock: gameplay.player.snapshot_clock(member.build, now),
            streak: 0, kill_assist: false, savior: false, objective: None };
        let popup = if let Some(popup) = gameplay.objective_popups.iter_mut().find(|p| p.kind() == kind) {
            popup
        } else {
            gameplay.objective_popups.push(score_feedback::Popup::new(kind));
            gameplay.objective_popups.last_mut().expect("pushed popup")
        };
        let mut frames = super::events::announce(member.build, &mut member.ids, &[target]);
        frames.extend(popup.add(member.build, record, now, &member.ids));
        frames.extend(member.award_player_xp(scale_xp_i32(points, xp_factor)));
        if let Some(weapon) = obj_weapon {
            frames.extend(member.award_weapon_xp(weapon, scale_xp_u32(points.max(0) as u32, xp_factor)));
        }
        seat.send(("objective-score", frames), &self.log);
    }

    /// Scales match-wide and objective XP by the ratio of bot opponents: 1.0 with all human opponents,
    /// `bot_xp_multiplier` with all bot opponents, linearly interpolated in mixed lobbies.
    fn match_xp_factor(&self, team: Option<super::team::Team>) -> f32 {
        let (mut total, mut bots) = (0usize, 0usize);
        for seat in &self.members {
            if team.is_some() && seat.member.team == team { continue; }
            total += 1;
            if seat.member.brain.is_some() { bots += 1; }
        }
        if total == 0 || bots == 0 { return 1.0; }
        let bot_ratio = bots as f32 / total as f32;
        (1.0 - bot_ratio) + bot_ratio * self.instances.bot_xp_multiplier
    }

    fn award_medals(&mut self) {
        if self.match_flow.is_none() { return; }
        for index in 0..self.members.len() {
            if self.members[index].member.brain.is_some() || self.members[index].member.match_persisted { continue; }
            let factor = self.match_xp_factor(self.members[index].member.team);
            let seat = &mut self.members[index];
            let frames = seat.member.award_action_medals(factor);
            if !frames.is_empty() { seat.send(("match-medals", frames), &self.log); }
        }
    }

    fn later_round(&self) -> bool {
        self.match_flow.as_ref().is_some_and(|flow| flow.round() > 0 && (self.zone_control.is_some() || self.escort.is_some() || flow.elimination()))
    }

    /// Moves every player to their initial spawn for the next round's faction selection, alive. Zone Control also
    /// resets capture progress and Escort the payload. These modes swap initial sectors between rounds.
    fn start_round(&mut self) {
        let flow = self.match_flow.as_ref().expect("a match world");
        let (scores, zone_control) = (flow.scores(), self.zone_control.is_some());
        let attacker = flow.attacker();
        if let Some(zones) = self.zone_control.as_mut() { zones.start_round(attacker); }
        self.send_escort("escort-finish-end", |escort, member| {
            let mut frames = escort.stop_finish(member.build, &member.ids);
            frames.extend(escort.stop_arrival(member.build, &member.ids));
            frames
        });
        if let Some(escort) = self.escort.as_mut() { escort.start_round(attacker); }
        self.start_bomb_round(attacker);
        let piles = self.weapon_drops.clear();
        self.publish_weapon_loot(&[], &piles);
        for index in 0..self.members.len() {
            let seat = &mut self.members[index];
            let member = &mut seat.member;
            let now = member.server_clock();
            if let Some(gameplay) = &mut member.gameplay {
                let player = &mut gameplay.player;
                let frames = player.abilities.end_round_uses(member.build, &mut player.inventory, &member.ids, now);
                if !frames.is_empty() { seat.send(("round-skill-cleanup", frames), &self.log); }
            }
            self.show(index);
        }
        let flow = self.match_flow.as_ref().expect("a match world");
        let zones = self.zone_control.as_ref();
        for seat in &mut self.members {
            let member = &mut seat.member;
            let (Some(plan), Some(team)) = (member.match_plan(), member.team) else { continue };
            let (now, conn, build) = (member.server_clock(), member.conn(), member.build);
            let announce = member.ready && member.brain.is_none();
            let spawn = plan.round_spawn(team == attacker, plan.slot);
            if announce {
                let mut frames = flow.round_info(build);
                if let Some(zones) = zones {
                    frames.extend(zones.roles(build));
                    frames.extend(zones.reset_doors(build, &member.ids));
                    frames.extend(zones.barriers(build, &member.ids));
                }
                if let Some(escort) = &self.escort {
                    frames.extend(super::zone_control::roles(build, escort.attacker()));
                    frames.extend(escort.reset_doors(build, &member.ids));
                    frames.extend(escort.barriers(build, &member.ids));
                }
                seat.send(("round-roles", frames), &self.log);
            }
            let member = &mut seat.member;
            if let Some(rules) = flow.round_rules().filter(|_| member.ready) {
                let mut frames = member.enter_round(rules, team == attacker);
                if flow.half_time() {
                    let abilities = &mut member.gameplay.as_mut().expect("a match member plays").player.abilities;
                    frames.extend(abilities.drain_charge(build, &member.ids));
                }
                if announce { seat.send(("round-rules", frames), &self.log); }
            }
            let member = &mut seat.member;
            let gameplay = member.gameplay.as_mut().expect("a match member plays");
            if flow.elimination() { gameplay.elimination_spawn(spawn, false); }
            if !flow.elimination() || gameplay.spawned() {
                match gameplay.respawn(build, spawn, &mut member.ids, now) {
                    Ok(frames) => { seat.send(("round-respawn", frames), &self.log); }
                    Err(error) => self.log.event("round-respawn-failed", json!({"conn": conn, "error": format!("{error:#}")})),
                }
            }
        }
        self.send_scores(scores);
        if zone_control { self.send_zones(true); }
        // The payload and its HUD marker both go back to the start of the route.
        self.send_escort("escort-round", |escort, member| {
            let mut frames = Vec::new();
            if !member.escort_spline_pending {
                frames.extend(escort.spline(member.build, &member.ids));
            }
            frames.extend(escort.track_position(member.build, &member.ids));
            frames.extend(escort.tracked(member.build, &member.ids, |conn| agent_in_view(member, conn)));
            frames
        });
    }

    /// A Team Elimination round ends when every player of a team is down.
    fn check_knockout(&mut self) {
        if !self.match_flow.as_ref().is_some_and(|flow| flow.elimination() && flow.round_open()) { return; }
        let mut standing = [(0, 0); 2];
        let mut knocked_out = [None; 2];
        for seat in &self.members {
            let (Some(team), Some(gameplay)) = (seat.member.team, seat.member.gameplay.as_ref()) else { continue };
            if !gameplay.spawned() { continue; }
            let entry = &mut standing[team as usize];
            entry.0 += 1;
            if gameplay.player.alive() {
                entry.1 += 1;
            } else if gameplay.died_at.is_none() {
                // force_respawns stamps deaths after knockout checks.
                knocked_out[team as usize] = Some(seat.member.conn());
            }
        }
        if standing.iter().any(|&(players, _)| players == 0) { return; }
        let winner = match (standing[0].1 == 0, standing[1].1 == 0) {
            (false, false) => return,
            (true, true) => None,
            (true, false) => Some(team::Team::Bravo),
            (false, true) => Some(team::Team::Alpha),
        };
        let winner = if self.bomb.is_some() {
            let Some(winner) = self.bomb_knockout(standing.map(|(_, alive)| alive)) else { return };
            Some(winner)
        } else { winner };
        let flow = self.match_flow.as_mut().expect("a match world");
        flow.knock_out(winner);
        self.log.event("round-knockout", json!({"instance": self.id, "winner": winner, "round": flow.round()}));
        // Bomb! announces how its round ended once play stops.
        if let Some(team) = winner && self.bomb.is_none() {
            let victim = knocked_out[team.opponent() as usize];
            self.notify_elimination(|member| {
                use super::match_info::EliminationNotice::*;
                victim.and_then(|conn| agent_in_view(member, conn)).map_or(RoundEnd, Knockout)
            });
        }
    }

    /// Team Elimination's trophy: the warning and the trophy itself at their round times. A living soldier within its
    /// radius wins the round; a trophy still standing when its round ends some other way goes.
    fn trophy(&mut self, now: Instant) {
        use super::match_info::EliminationNotice::*;
        let Some(flow) = self.match_flow.as_mut() else { return };
        match flow.trophy_step(now) {
            Some(super::match_world::TrophyStep::Warning) => self.notify_elimination(|_| TrophyWarning),
            Some(super::match_world::TrophyStep::Spawn) => {
                self.notify_elimination(|_| TrophySpawn);
                self.show_trophy(now);
            }
            None => {}
        }
        let flow = self.match_flow.as_mut().expect("a match world");
        let Some((trophy, radius)) = flow.trophy_out() else { return };
        if !flow.round_open() {
            if flow.clear_trophy() { self.hide_trophy(); }
            return;
        }
        let carrier = self.members.iter().find_map(|seat| {
            let gameplay = seat.member.gameplay.as_ref().filter(|gameplay| gameplay.spawned() && gameplay.player.alive())?;
            let [x, y, z] = gameplay.player.position.position;
            let (dx, dz) = (x - trophy[0], z - trophy[2]);
            // A cylinder of the trophy radius, as tall as it is wide, around the trophy's base.
            (dx * dx + dz * dz <= radius * radius && (y - trophy[1]).abs() <= radius).then_some((seat.member.team?, seat.member.conn()))
        });
        let Some((team, carrier)) = carrier else { return };
        flow.take_trophy(team);
        self.log.event("trophy-taken", json!({"instance": self.id, "team": team, "conn": carrier, "round": flow.round()}));
        self.notify_elimination(|member| agent_in_view(member, carrier).map_or(RoundEnd, RoundEndTrophy));
        self.hide_trophy();
    }

    fn show_trophy(&mut self, now: Instant) {
        let flow = self.match_flow.as_ref().expect("a match world");
        let (Some((position, _)), round) = (flow.trophy_out(), flow.round()) else { return };
        let seconds_left = flow.seconds_left(now);
        for seat in &mut self.members {
            let member = &mut seat.member;
            if !member.ready || member.brain.is_some() { continue; }
            let mut frames = super::events::announce(member.build, &mut member.ids, &super::trophy::ids(round));
            frames.extend(super::trophy::spawn(member.build, position, &member.ids));
            frames.extend(super::trophy::dynamic_prop(member.build, true, seconds_left, &member.ids));
            frames.extend(super::trophy::show_marker(member.build, LOCAL_PLAYER, round, position, &member.ids));
            seat.send(("trophy", frames), &self.log);
        }
    }

    fn hide_trophy(&mut self) {
        let round = self.match_flow.as_ref().expect("a match world").round();
        for seat in &mut self.members {
            let member = &mut seat.member;
            if !member.ready || member.brain.is_some() { continue; }
            let mut frames = super::events::announce(member.build, &mut member.ids, &super::trophy::ids(round));
            frames.extend(super::trophy::remove(member.build, &member.ids));
            frames.extend(super::trophy::dynamic_prop(member.build, false, 0, &member.ids));
            frames.extend(super::trophy::hide_marker(member.build, LOCAL_PLAYER, round, &member.ids));
            seat.send(("trophy-gone", frames), &self.log);
        }
    }

    /// Opens the defenders' first spawn doors for player preparation, the attackers' when play starts.
    fn open_spawns(&mut self, attackers: bool) {
        if attackers { self.open_bomb_sites(crate::game::time::now()); }
        if let Some(escort) = &mut self.escort {
            let create = if attackers { escort.open_attackers(crate::game::time::now()); false } else { escort.open_defenders() };
            if attackers { self.send_best_time(); }
            self.send_escort("escort-doors", |escort, member| {
                let mut frames = escort.doors(member.build, &member.ids);
                if create { frames.extend(Self::show_escort_payload(escort, member)); }
                frames.extend(escort.tracked(member.build, &member.ids, |conn| agent_in_view(member, conn)));
                frames
            });
        }
        if let Some(points) = &mut self.domination {
            // Like Zone Control's, the points are first published at player preparation, and capture starts at InGame.
            if attackers { points.activate(); } else { points.publish(); }
            self.send_points();
        }
        if let Some(occupy) = &mut self.occupy {
            if attackers { occupy.activate(crate::game::time::now()); } else { occupy.publish(); }
            self.send_occupy_points();
            if attackers { self.send_occupy_timer(); }
        }
        let Some(zones) = &mut self.zone_control else { return };
        if attackers { zones.open_attackers(); } else { zones.open_defenders(); }
        self.send_zones(true);
    }

    fn send_round_info(&mut self) {
        let Some(flow) = &self.match_flow else { return };
        for seat in &mut self.members {
            if !seat.member.ready || seat.member.brain.is_some() { continue; }
            let frames = flow.round_info(seat.member.build);
            if !frames.is_empty() { seat.send(("round-info", frames), &self.log); }
        }
    }

    fn notify_elimination(&self, notice: impl Fn(&Member) -> super::match_info::EliminationNotice) {
        for seat in &self.members {
            let member = &seat.member;
            if !member.ready || member.brain.is_some() { continue; }
            let frames = super::match_info::elimination_notification(member.build, &member.ids, notice(member));
            seat.send(("elimination-notification", frames), &self.log);
        }
    }

    /// The announcer's line for the second attack. Its conditions read the match state, so that goes first.
    fn announce_second_attack(&self) {
        let Some(flow) = self.match_flow.as_ref().filter(|flow| self.zone_control.is_some() && flow.round() > 0) else { return };
        self.notify_zones(ZoneNotice::SecondAttack { full_clear: flow.time_to_beat().is_some() });
    }

    fn notify_zones(&self, notice: ZoneNotice) {
        for seat in &self.members {
            let member = &seat.member;
            if !member.ready || member.brain.is_some() { continue; }
            seat.send(("zone-notification", super::match_info::zone_notification(member.build, &member.ids, notice)), &self.log);
        }
    }

    /// Plays the capture sound of `team`'s objective to every player, each hearing their own side's.
    fn play_capture_sound(&mut self, team: team::Team) {
        for seat in &mut self.members {
            let member = &mut seat.member;
            if !member.ready || member.brain.is_some() { continue; }
            let frames = super::events::capture_sound(member.build, member.team == Some(team), &mut member.ids);
            if !frames.is_empty() { seat.send(("capture-sound", frames), &self.log); }
        }
    }

    /// Advances capture progress from the living soldiers; captured zones score for the attackers.
    fn capture_zones(&mut self, now: Instant) {
        let Some(zones) = &mut self.zone_control else { return };
        if let Some(roam) = &mut self.roam { roam.get().set_objectives(zones.objectives()); }
        if !self.match_flow.as_ref().is_some_and(|flow| flow.in_game()) { return; }
        let soldiers: Vec<_> = self.members.iter().filter_map(|seat| {
            let gameplay = seat.member.gameplay.as_ref().filter(|gameplay| gameplay.player.alive())?;
            Some((seat.member.conn(), seat.member.team?, gameplay.player.position.position))
        }).collect();
        let update = zones.tick(now, &soldiers);
        let (phase, attacker) = (zones.phase(), zones.attacker());
        let notice = (update.captured > 0).then(|| zones.capture_notice(update.opened_phase.is_some()));
        self.match_flow.as_mut().expect("a match world").observe_objective(now, update.objective_active);
        if let Some(roam) = &mut self.roam { roam.get().set_objectives(zones.objectives()); }
        for conn in update.capturing_seconds {
            if let Some(seat) = self.members.iter_mut().find(|seat| seat.member.conn() == conn) {
                seat.member.stats.linear_capturing_time += 1;
                seat.member.stats.capturing_time += 1;
            }
        }
        for conn in update.contesting_seconds {
            if let Some(seat) = self.members.iter_mut().find(|seat| seat.member.conn() == conn) {
                seat.member.stats.contesting_time += 1;
            }
        }
        for conn in update.captors {
            if let Some(seat) = self.members.iter_mut().find(|seat| seat.member.conn() == conn) {
                seat.member.stats.captures += 1;
                seat.member.badges.objective(score_feedback::Kind::Captured);
            }
        }
        if let Some(score) = update.score {
            let flow = self.match_flow.as_mut().expect("a match world");
            let mut scores = flow.scores();
            let near = scores[attacker.opponent() as usize] - flow.score_limit() / 20;
            let nearing = flow.round() > 0 && (scores[attacker as usize] + 1..=score).contains(&near);
            scores[attacker as usize] = score;
            flow.set_scores(scores);
            self.send_scores(scores);
            if nearing { self.notify_zones(ZoneNotice::NearScoreToBeat); }
        }
        if update.captured > 0 {
            self.log.event("zone-captured", json!({"instance": self.id, "zones": update.captured, "phase": phase}));
            self.play_capture_sound(attacker);
            let flow = self.match_flow.as_mut().expect("a match world");
            let bonus = Duration::from_millis(flow.capture_bonus_ms()) * update.captured;
            if !bonus.is_zero() && !flow.attack_won() {
                let snapshot = flow.extend(now, bonus);
                for seat in &mut self.members {
                    if !seat.member.ready { continue; }
                    let frames = seat.member.match_state(&snapshot);
                    seat.send(frames, &self.log);
                }
            }
        }
        if update.points_changed || update.opened_phase.is_some() { self.send_zones(update.opened_phase.is_some()); }
        // The announcer's conditions read the points, so they go first.
        let won = self.match_flow.as_ref().expect("a match world").attack_won();
        if let Some(notice) = notice.filter(|_| !won) { self.notify_zones(notice); }
    }

    /// Advances Domination capture from the living soldiers and scores the owned points.
    fn hold_points(&mut self, now: Instant) {
        let Some(points) = &mut self.domination else { return };
        if !self.match_flow.as_ref().is_some_and(|flow| flow.in_game()) { return; }
        let soldiers: Vec<_> = self.members.iter().filter_map(|seat| {
            let gameplay = seat.member.gameplay.as_ref().filter(|gameplay| gameplay.player.alive())?;
            Some((seat.member.conn(), seat.member.team?, gameplay.player.position.position))
        }).collect();
        let update = points.tick(now, &soldiers);
        if let Some(roam) = &mut self.roam { roam.get().set_objectives(points.objectives()); }
        let holder = if update.captured.is_empty() { None } else { points.sole_owner() };
        for (label, team) in &update.captured {
            self.log.event("point-captured", json!({"instance": self.id, "label": label, "team": team}));
            self.play_capture_sound(*team);
        }
        if update.score != [0, 0] {
            let flow = self.match_flow.as_mut().expect("a match world");
            let limit = flow.score_limit();
            let scores = flow.scores();
            let scores = [0, 1].map(|team| (scores[team] + update.score[team]).min(limit));
            flow.set_scores(scores);
            self.send_scores(scores);
        }
        if update.points_changed { self.send_points(); }
        let had_events = !update.events.is_empty();
        for conn in update.contesting_seconds {
            if let Some(seat) = self.members.iter_mut().find(|seat| seat.member.conn() == conn) {
                seat.member.stats.contesting_time += 1;
            }
        }
        for (conn, kind, target) in update.events {
            if let Some(seat) = self.members.iter_mut().find(|seat| seat.member.conn() == conn) {
                match kind {
                    score_feedback::Kind::Capturing | score_feedback::Kind::Clearing | score_feedback::Kind::ReCapturing => {
                        seat.member.stats.capturing_time += 1;
                    }
                    score_feedback::Kind::Captured => {
                        seat.member.stats.captures += 1;
                    }
                    _ => {}
                }
            }
            self.credit_objective(conn, kind, target);
        }
        if had_events { self.sync_match_roster(false); }
        if let Some(team) = holder {
            for seat in self.members.iter_mut().filter(|seat| seat.member.team == Some(team)) { seat.member.badges.holds_every_point(); }
        }
    }

    fn send_points(&mut self) {
        let Some(points) = &self.domination else { return };
        for seat in &mut self.members {
            let member = &mut seat.member;
            if !member.ready || member.brain.is_some() { continue; }
            let mut frames = super::events::announce(member.build, &mut member.ids, &points.ids());
            frames.extend(points.points(member.build, &member.ids));
            seat.send(("domination", frames), &self.log);
        }
    }

    /// Advances Occupy hill rotation, capture, contest, scoring and match-timer pause state.
    fn occupy_hill(&mut self, now: Instant) {
        let Some(occupy) = &mut self.occupy else { return };
        if !self.match_flow.as_ref().is_some_and(|flow| flow.in_game()) { return; }
        let soldiers: Vec<_> = self.members.iter().filter_map(|seat| {
            let gameplay = seat.member.gameplay.as_ref().filter(|gameplay| gameplay.player.alive())?;
            Some((seat.member.conn(), seat.member.team?, gameplay.player.position.position))
        }).collect();
        let update = occupy.tick(now, &soldiers);
        if let Some(roam) = &mut self.roam {
            let roam = roam.get();
            roam.set_objectives(occupy.objectives());
            roam.set_post(Some(occupy.post()), &living_bots(&self.members));
        }
        if let Some((hill, team)) = update.captured {
            self.log.event("occupy-captured", json!({"instance": self.id, "hill": hill, "team": team}));
        }
        if let Some(hill) = update.rotated {
            self.log.event("occupy-rotated", json!({"instance": self.id, "hill": hill}));
        }
        let flow = self.match_flow.as_mut().expect("a match world");
        flow.set_paused(now, update.pause_match_timer);
        if update.score != [0, 0] {
            let limit = flow.score_limit();
            let scores = flow.scores();
            let scores = [0, 1].map(|team| (scores[team] + update.score[team]).min(limit));
            flow.set_scores(scores);
            self.send_scores(scores);
        }
        if update.points_changed { self.send_occupy_points(); }
        if update.timer_changed { self.send_occupy_timer(); }
        let had_events = !update.events.is_empty();
        for conn in update.contesting_seconds {
            if let Some(seat) = self.members.iter_mut().find(|seat| seat.member.conn() == conn) {
                seat.member.stats.contesting_time += 1;
            }
        }
        for (conn, kind, target) in update.events {
            if let Some(seat) = self.members.iter_mut().find(|seat| seat.member.conn() == conn) {
                match kind {
                    score_feedback::Kind::Capturing => seat.member.stats.capturing_time += 1,
                    score_feedback::Kind::Captured => seat.member.stats.captures += 1,
                    _ => {}
                }
            }
            self.credit_objective(conn, kind, target);
        }
        if had_events { self.sync_match_roster(false); }
    }

    fn send_occupy_points(&mut self) {
        let Some(occupy) = &self.occupy else { return };
        for seat in &mut self.members {
            let member = &mut seat.member;
            if !member.ready || member.brain.is_some() { continue; }
            let mut frames = super::events::announce(member.build, &mut member.ids, &occupy.ids());
            frames.extend(occupy.points(member.build, &member.ids));
            seat.send(("occupy", frames), &self.log);
        }
    }

    fn send_occupy_timer(&mut self) {
        let Some(occupy) = &self.occupy else { return };
        for seat in &mut self.members {
            let member = &seat.member;
            if !member.ready || member.brain.is_some() { continue; }
            let frames = occupy.secondary_timer(member.build);
            if !frames.is_empty() { seat.send(("occupy-timer", frames), &self.log); }
        }
    }

    /// The Escort checkpoint doors that stand open, which sight and hit checks pass, and the spawn areas in use, whose
    /// barriers sight passes.
    fn opened_checkpoints(&self) -> super::collision::Openings {
        let escort = self.escort.as_ref().map(|escort| escort.opened(crate::game::time::now()));
        let spawns = escort.map(|checkpoints| checkpoints + 1)
            .or_else(|| self.zone_control.as_ref().map(|zones| zones.phase() + 1)).unwrap_or(0);
        // Checkpoint doors are Escort's: the other modes on its maps have none.
        super::collision::Openings { checkpoints: escort.unwrap_or(usize::MAX), spawns }
    }

    /// Living match soldiers: connection, team and feet.
    fn living_soldiers(&self) -> Vec<(usize, team::Team, [f32; 3])> {
        self.members.iter().filter_map(|seat| {
            let gameplay = seat.member.gameplay.as_ref().filter(|gameplay| gameplay.player.alive())?;
            Some((seat.member.conn(), seat.member.team?, gameplay.player.position.position))
        }).collect()
    }

    /// Hot Shot: a soldier killed during play, or leaving it alive, drops bounties on the ground below them.
    fn drop_bounties(&mut self, victim_conn: usize, team: Option<team::Team>, killer: Option<usize>, feet: [f32; 3]) {
        use super::match_info::HotShotNotice;
        self.lose_detonator(victim_conn, feet);
        self.charge_victim(victim_conn);
        if self.hot_shot.is_none() || !self.match_flow.as_ref().is_some_and(|flow| flow.in_game()) { return; }
        let Some(team) = team else { return };
        let (soldiers, scores) = (self.living_soldiers(), self.match_flow.as_ref().expect("a match world").scores());
        let opened = self.opened_checkpoints();
        let collision = self.members.iter().find_map(|seat| Some((seat.member.build, seat.member.match_plan()?.map)))
            .and_then(|(build, map)| super::collision::for_map(build, map, opened));
        let hot_shot = self.hot_shot.as_mut().expect("a Hot Shot match");
        let mut drop = hot_shot.died(crate::game::time::now(), victim_conn, team, feet, killer, &soldiers, scores);
        if let Some(collision) = collision {
            hot_shot.settle(&mut drop.bounties, |[x, y, z]| collision.obstacle([x, y + 0.5, z], [x, y - BOUNTY_FALL, z]));
        }
        let seconds_left = self.match_flow.as_ref().expect("a match world").seconds_left(crate::game::time::now());
        self.log.event("bounties-dropped", json!({"instance": self.id, "conn": victim_conn, "count": drop.bounties.len(),
            "hotShot": drop.defeated, "position": feet}));
        for seat in &mut self.members {
            let member = &mut seat.member;
            if !member.ready || member.brain.is_some() { continue; }
            let mut frames = self.hot_shot.as_ref().expect("a Hot Shot match").show(member.build, &drop.bounties, seconds_left, &mut member.ids);
            if let Some(agent) = agent_in_view(member, victim_conn) {
                frames.extend(super::match_info::hot_shot_notification(member.build, &member.ids, HotShotNotice::BountyDropped(agent)));
            }
            seat.send(("bounties-dropped", frames), &self.log);
        }
        self.hot_shot_changed(drop.defeated.then_some(victim_conn), drop.update);
    }

    fn publish_weapon_loot(&mut self, landed: &[super::weapon_drops::Loot], removed: &[Id]) {
        if landed.is_empty() && removed.is_empty() { return; }
        for seat in &mut self.members {
            let member = &mut seat.member;
            if !member.ready || member.brain.is_some() || member.build.events.weapon_pickup.is_none() { continue; }
            let mut frames = super::weapon_drops::remove_loot(member.build, &member.ids, removed);
            for &loot in landed { frames.extend(loot.show(member.build, &mut member.ids)); }
            if !frames.is_empty() { seat.send(("weapon-loot", frames), &self.log); }
        }
    }

    fn swap_weapon(&mut self, index: usize, body: &[u8]) {
        if !self.match_flow.as_ref().is_some_and(|flow| flow.in_game()) { return; }
        let now = crate::game::time::now();
        let seat = &mut self.members[index];
        let member = &mut seat.member;
        let clock = member.server_clock();
        let conn = member.conn();
        let Ok(request) = super::weapon_drops::SwapRequest::read(body) else { return };
        let Some(gameplay) = member.gameplay.as_mut() else { return };
        let player = &mut gameplay.player;
        if !player.alive() || player.abilities.flash_shield_active(clock) { return; }
        let position = player.position.position;
        let Some(weapon) = self.weapon_drops.swap_target(request, &member.ids, position, now) else {
            let reply = request.response(member.build, &member.ids, false);
            if !reply.is_empty() { seat.send(("weapon-swap-denied", reply), &self.log); }
            return;
        };
        let Some(loadout) = player.loadout_contents.as_mut() else { return };
        let (old, equipment) = match player.inventory.swap_weapon(member.build, request.item, weapon, &mut member.ids) {
            Ok(Some(swap)) => swap,
            Ok(None) => return,
            Err(error) => {
                self.log.event("weapon-swap-failed", json!({"instance": self.id, "conn": conn, "error": error.to_string()}));
                return;
            }
        };
        if player.inventory.selected_weapon == 0 {
            loadout.primary = weapon.loadout.clone();
        } else {
            loadout.secondary = weapon.loadout.clone();
        }
        let mut frames = request.response(member.build, &member.ids, true);
        frames.extend(equipment);
        frames.extend(request.claim(member.build, &member.ids));
        let held = player.inventory.held_weapon().expect("swapped weapon");
        frames.extend(player.abilities.on_equip(member.build, held.item, held.item_type,
            &mut player.inventory, &member.ids, clock));
        self.log.event("weapon-swapped", json!({"instance": self.id, "conn": conn,
            "weapon": weapon.loadout.item_type.to_guid(), "pile": request.pile.to_guid()}));
        self.weapon_drops.remove(request.pile);
        self.weapon_drops.add(super::weapon_drops::Thrown { position, flight: Duration::ZERO, weapon: old }, now, true);
        if !seat.send(("weapon-swap", frames), &self.log) {
            let mut left = self.members.remove(index);
            log_conduct(&mut left.member, &self.log);
            self.forget(conn, departure(&left.member));
        }
        let (landed, mut removed) = self.weapon_drops.tick(now);
        removed.push(request.pile);
        self.publish_weapon_loot(&landed, &removed);
        if let Some(index) = self.index_of(conn) {
            self.show(index);
        }
        self.share();
    }

    /// Living soldiers restock when they reach a drop of the same ammunition group.
    fn collect_weapon_drops(&mut self, now: Instant) {
        if !self.match_flow.as_ref().is_some_and(|flow| flow.in_game()) {
            let piles = self.weapon_drops.clear();
            self.publish_weapon_loot(&[], &piles);
            return;
        }
        let (landed, expired) = self.weapon_drops.tick(now);
        self.publish_weapon_loot(&landed, &expired);
        fn living(seat: &Seat) -> Option<&super::player::Player> {
            seat.member.gameplay.as_ref().map(|gameplay| &gameplay.player).filter(|player| player.alive())
        }
        let soldiers: Vec<_> = self.members.iter()
            .filter_map(|seat| Some((seat.member.conn(), living(seat)?.position.position))).collect();
        let members = &self.members;
        let pickups = self.weapon_drops.collect(now, &soldiers, |conn, group| members.iter()
            .find(|seat| seat.member.conn() == conn).and_then(living).map_or(0, |player| player.inventory.reserve_room(group)));
        for pickup in pickups {
            let Some(seat) = self.members.iter_mut().find(|seat| seat.member.conn() == pickup.conn) else { continue };
            let member = &mut seat.member;
            let gameplay = member.gameplay.as_mut().expect("a collecting soldier plays");
            gameplay.player.inventory.take_rounds(pickup.group, pickup.rounds);
            self.log.event("weapon-picked-up", json!({"instance": self.id, "conn": pickup.conn, "rounds": pickup.rounds}));
            if member.brain.is_none() {
                let frames = gameplay.player.inventory.snapshot(member.build, LOCAL_PLAYER, &member.ids);
                seat.send(("weapon-pickup", frames), &self.log);
            }
        }
    }

    /// Hot Shot: living soldiers collect the bounties they reach; the Hot Shot scores each interval.
    fn collect_bounties(&mut self, now: Instant) {
        if self.hot_shot.is_none() || !self.match_flow.as_ref().is_some_and(|flow| flow.in_game()) { return; }
        // The Hot Shot's status graph starts once the client has processed its rule, a tick after it.
        for seat in &mut self.members {
            let member = &mut seat.member;
            let Some(gameplay) = member.gameplay.as_mut() else { continue };
            let Some(mut status) = gameplay.hot_shot.filter(|status| status.graph.is_none()) else { continue };
            let frames = status.start_graph(member.build, LOCAL_PLAYER, gameplay.player.inventory.instance(), &mut member.ids);
            gameplay.hot_shot = Some(status);
            seat.send(("hot-shot-graph", frames), &self.log);
        }
        let (soldiers, scores) = (self.living_soldiers(), self.match_flow.as_ref().expect("a match world").scores());
        self.play_power_ups(now, &soldiers);
        let update = self.hot_shot.as_mut().expect("a Hot Shot match").tick(now, &soldiers, scores);
        if let Some(roam) = &mut self.roam { roam.get().set_pickups(self.hot_shot.as_ref().expect("a Hot Shot match").pickups()); }
        self.hot_shot_changed(None, update);
        // Streak overtime: an expired match goes on while the Hot Shot's team does not lead.
        let (flow, hot_shot) = (self.match_flow.as_mut().expect("a match world"), self.hot_shot.as_mut().expect("a Hot Shot match"));
        flow.hold_expiry(hot_shot.holds_overtime(flow.scores()));
        if flow.streak_overtime() && !hot_shot.in_overtime() {
            hot_shot.start_overtime();
            self.log.event("hot-shot-overtime", json!({"instance": self.id}));
            for seat in &self.members {
                let member = &seat.member;
                if !member.ready || member.brain.is_some() { continue; }
                let frames = super::match_info::hot_shot_notification(member.build, &member.ids, super::match_info::HotShotNotice::Overtime);
                seat.send(("hot-shot-overtime", frames), &self.log);
            }
        }
    }

    /// Presents a Hot Shot update: collected bounties, team score, held counts and the Hot Shot's role.
    fn hot_shot_changed(&mut self, defeated: Option<usize>, update: super::hot_shot::Update) {
        use super::{hot_shot::{HotShot, Pickup}, match_info::HotShotNotice, score_feedback::Kind};
        let Some(rules) = self.hot_shot.as_ref().map(|hot_shot| hot_shot.rules()) else { return };
        if !update.lums.is_empty() {
            let seconds_left = self.match_flow.as_ref().map_or(0, |flow| flow.seconds_left(crate::game::time::now()));
            let hot_shot = self.hot_shot.as_ref().expect("a Hot Shot match");
            for seat in &mut self.members {
                let member = &mut seat.member;
                if !member.ready || member.brain.is_some() { continue; }
                let frames = hot_shot.show(member.build, &update.lums, seconds_left, &mut member.ids);
                seat.send(("lums", frames), &self.log);
            }
        }
        if !update.collected.is_empty() {
            let bounties: Vec<_> = update.collected.iter().map(|&(bounty, _)| bounty).collect();
            for seat in &mut self.members {
                let member = &mut seat.member;
                if !member.ready || member.brain.is_some() { continue; }
                let mut frames = HotShot::hide(member.build, &bounties, &member.ids);
                for &(_, pickup) in &update.collected {
                    let notice = match pickup {
                        Pickup::Secured { collector, points, .. } => agent_in_view(member, collector).map(|agent| HotShotNotice::Secured(agent, points)),
                        Pickup::Denied { collector } => agent_in_view(member, collector).map(HotShotNotice::Denied),
                    };
                    if let Some(notice) = notice { frames.extend(super::match_info::hot_shot_notification(member.build, &member.ids, notice)); }
                }
                seat.send(("bounties-collected", frames), &self.log);
            }
            for &(bounty, pickup) in &update.collected {
                self.log.event("bounty-collected", json!({"instance": self.id, "pickup": format!("{pickup:?}"), "team": bounty.team,
                    "position": bounty.position}));
                match pickup {
                    Pickup::Secured { collector, assist, .. } => {
                        if let Some(seat) = self.members.iter_mut().find(|seat| seat.member.conn() == collector) {
                            seat.member.stats.tokens_collected += 1;
                        }
                        self.credit_bounty(collector, Kind::BountyPickUp, bounty.prop, rules.pickup_charge);
                        if let Some(killer) = assist { self.credit_bounty(killer, Kind::PickUpAssist, bounty.prop, 0); }
                    }
                    Pickup::Denied { collector } => {
                        if let Some(seat) = self.members.iter_mut().find(|seat| seat.member.conn() == collector) {
                            seat.member.stats.token_denials += 1;
                        }
                        self.credit_bounty(collector, Kind::BountyDenied, bounty.prop, 0);
                    }
                }
            }
        }
        if let Some((conn, seconds)) = update.hvt_seconds
            && let Some(seat) = self.members.iter_mut().find(|seat| seat.member.conn() == conn) {
            seat.member.stats.time_as_hvt += seconds;
        }
        if update.score != [0, 0] {
            let flow = self.match_flow.as_mut().expect("a match world");
            let (limit, scores) = (flow.score_limit(), flow.scores());
            let scores = [0, 1].map(|team| (scores[team] + update.score[team]).min(limit));
            flow.set_scores(scores);
            self.send_scores(scores);
        }
        for &(conn, held) in &update.held { self.send_held(conn, held, rules.metadata.held); }
        if let Some(conn) = defeated {
            self.notify_hot_shot(conn, HotShotNotice::Defeated);
            self.set_hot_shot_status(conn, None);
        }
        if let Some(conn) = update.assigned {
            self.log.event("hot-shot-assigned", json!({"instance": self.id, "conn": conn}));
            self.set_hot_shot_status(conn, Some(rules.status));
            self.notify_hot_shot(conn, HotShotNotice::Assigned);
        }
        if defeated.is_some() || update.assigned.is_some() { self.send_hot_shot(); }
        if let Some(conn) = update.on_deck { self.notify_hot_shot(conn, HotShotNotice::OnDeck); }
        if let Some(conn) = update.crowned { self.credit_bounty(conn, Kind::HotShot, LOCAL_PLAYER, 0); }
        if !update.collected.is_empty() || update.crowned.is_some() { self.sync_match_roster(false); }
    }

    /// A Hot Shot score event, with the mode's Ultra charge when it has one.
    fn credit_bounty(&mut self, conn: usize, kind: score_feedback::Kind, target: Id, charge: i32) {
        self.credit_objective(conn, kind, target);
        if charge == 0 { return; }
        let Some(seat) = self.members.iter_mut().find(|seat| seat.member.conn() == conn) else { return };
        let member = &mut seat.member;
        let Some(gameplay) = member.gameplay.as_mut() else { return };
        let frames = gameplay.player.abilities.add_charge(member.build, &gameplay.player.inventory,
            super::abilities::ChargeEvent::Objective(charge), &member.ids);
        if !frames.is_empty() { seat.send(("bounty-charge", frames), &self.log); }
    }

    /// A soldier's enemy bounties this life, on their agent in every world that has it.
    fn send_held(&mut self, conn: usize, held: i32, metadata: i32) {
        for seat in &mut self.members {
            let member = &seat.member;
            if !member.ready || member.brain.is_some() { continue; }
            let Some(agent) = agent_in_view(member, conn) else { continue };
            let frames = super::events::metadata_sync(member.build, agent, &[(metadata, super::events::MetaValue::Int(held))], &member.ids);
            seat.send(("bounties-held", frames), &self.log);
        }
    }

    fn notify_hot_shot(&self, conn: usize, notice: fn(Id) -> super::match_info::HotShotNotice) {
        for seat in &self.members {
            let member = &seat.member;
            if !member.ready || member.brain.is_some() { continue; }
            let Some(agent) = agent_in_view(member, conn) else { continue };
            seat.send(("hot-shot-notification", super::match_info::hot_shot_notification(member.build, &member.ids, notice(agent))), &self.log);
        }
    }

    /// Starts the Hot Shot's status on `conn` (shown to everyone who sees them) or ends it.
    fn set_hot_shot_status(&mut self, conn: usize, status: Option<crate::content::SelfStatus>) {
        use super::{remote_player::Shown, skills::UserStatus};
        let Some(seat) = self.members.iter_mut().find(|seat| seat.member.conn() == conn) else { return };
        let member = &mut seat.member;
        let (now, build) = (member.server_clock(), member.build);
        let Some(gameplay) = member.gameplay.as_mut() else { return };
        let frames = match status {
            Some(kind) => {
                let status = UserStatus { kind, rule: gameplay.player.inventory.instance(), item: Id::NULL, refill_ms: 0, graph: None,
                    remaining_ms: HOT_SHOT_STATUS_MS, until: now + HOT_SHOT_STATUS_MS };
                gameplay.hot_shot = Some(status);
                member.shown.push(Shown::Status(status));
                status.activate(build, LOCAL_PLAYER, &mut member.ids)
            }
            None => {
                let Some(status) = gameplay.hot_shot.take() else { return };
                member.shown.push(Shown::StatusEnded { rule: status.rule });
                status.end(build, LOCAL_PLAYER, &member.ids)
            }
        };
        seat.send(("hot-shot-status", frames), &self.log);
    }

    /// The Hot Shot as every world's tracked entity.
    fn send_hot_shot(&mut self) {
        let Some(hot_shot) = &self.hot_shot else { return };
        for seat in &mut self.members {
            let member = &seat.member;
            if !member.ready || member.brain.is_some() { continue; }
            let frames = hot_shot.tracked(member.build, &member.ids, |conn| agent_in_view(member, conn));
            seat.send(("hot-shot-tracked", frames), &self.log);
        }
    }

    /// Moves the payload from the living soldiers' feet. Checkpoints add round time and open the next spawn areas;
    /// the attackers score the payload's current progress.
    fn push_payload(&mut self, now: Instant) {
        let Some(escort) = &mut self.escort else { return };
        if !self.match_flow.as_ref().is_some_and(|flow| flow.in_game()) {
            if let Some(roam) = &mut self.roam {
                let roam = roam.get();
                roam.set_objectives(escort.objectives());
                roam.set_post(None, &[]);
            }
            return;
        }
        let soldiers: Vec<_> = self.members.iter().filter_map(|seat| {
            let gameplay = seat.member.gameplay.as_ref().filter(|gameplay| gameplay.player.alive())?;
            Some((seat.member.conn(), seat.member.team?, gameplay.player.position.position))
        }).collect();
        let update = escort.tick(now, &soldiers);
        let attacker = escort.attacker();
        let bonus = update.reached.map(|checkpoint| escort.bonus(checkpoint));
        if let Some(speed) = update.speed {
            self.log.event("escort-motion", json!({"instance": self.id, "distance": escort.distance(), "speed": speed,
                "attackers": update.objective_active, "occupants": escort.occupancy()}));
        }
        if let Some(roam) = &mut self.roam {
            let roam = roam.get();
            roam.set_objectives(escort.objectives());
            roam.set_post(escort.post(now), &living_bots(&self.members));
        }
        let flow = self.match_flow.as_mut().expect("a match world");
        flow.observe_objective(now, update.objective_active);
        if let Some(score) = update.score {
            let mut scores = flow.scores();
            scores[attacker as usize] = score;
            flow.set_scores(scores);
            self.send_scores(scores);
        }
        if let Some(checkpoint) = update.reached {
            self.log.event("escort-checkpoint", json!({"instance": self.id, "checkpoint": checkpoint, "delivered": update.delivered}));
            // Bots never have the Escort IDs announced; `send_escort` skips them and announces before encoding.
            let delivered = update.delivered;
            self.send_escort("escort-checkpoint-notice", |_, member| {
                super::match_info::escort_checkpoint_notification(member.build, &member.ids, checkpoint, delivered)
            });
            let flow = self.match_flow.as_mut().expect("a match world");
            if let Some(bonus) = bonus.filter(|bonus| !bonus.is_zero() && !flow.attack_won()) {
                let snapshot = flow.extend(now, bonus);
                for seat in &mut self.members {
                    if !seat.member.ready { continue; }
                    let frames = seat.member.match_state(&snapshot);
                    seat.send(frames, &self.log);
                }
            }
        }
        let had_events = !update.events.is_empty();
        for &(conn, kind) in &update.events {
            if let Some(seat) = self.members.iter_mut().find(|seat| seat.member.conn() == conn) {
                match kind {
                    score_feedback::Kind::EscortingPayload => seat.member.stats.escorting += 1,
                    score_feedback::Kind::DefendingPayload => seat.member.stats.contesting_time += 1,
                    _ => {}
                }
            }
            self.credit_objective(conn, kind, super::escort::PAYLOAD);
        }
        if had_events { self.sync_match_roster(false); }
        if update.motion || update.reached.is_some() || update.occupants {
            let reached = update.reached.is_some();
            self.send_escort("escort", |escort, member| {
                let mut frames = Vec::new();
                if reached { frames.extend(escort.doors(member.build, &member.ids)); }
                if !member.escort_spline_pending {
                    if update.speed.is_some() || reached {
                        frames.extend(escort.spline_speed(member.build, &member.ids));
                    }
                    if update.motion || reached { frames.extend(escort.progress_message(member.build, &member.ids)); }
                }
                if update.motion || reached { frames.extend(escort.track_position(member.build, &member.ids)); }
                if update.occupants { frames.extend(escort.tracked(member.build, &member.ids, |conn| agent_in_view(member, conn))); }
                frames
            });
        }
    }

    /// After a delivered first attack, the second attack's HUD counts down the time to beat.
    fn send_best_time(&mut self) {
        let Some(flow) = self.match_flow.as_ref().filter(|flow| flow.round() > 0 && flow.in_game()) else { return };
        let Some(total) = flow.time_to_beat() else { return };
        let snapshot = flow.current(crate::game::time::now());
        let remaining = total.saturating_sub(snapshot.elapsed);
        self.send_escort("escort-best-time", |_, member| super::escort::best_time(member.build, &member.ids, total, remaining));
    }

    fn show_escort_payload(escort: &super::escort::Escort, member: &mut Member) -> Vec<u8> {
        member.escort_spline_pending = true;
        escort.show(member.build, &member.ids)
    }

    fn attach_escort_spline(&mut self) {
        let Some(escort) = &self.escort else { return };
        for seat in &mut self.members {
            let member = &mut seat.member;
            // PlayerReady and the match clock can both arrive before the client's NPC registry is ready.
            if member.escort_spline_pending && member.native_spawn_confirmed {
                member.escort_spline_pending = false;
                let mut frames = super::events::health_snapshot(member.build, super::escort::PAYLOAD, member.server_clock() as i64, 100, &member.ids);
                frames.extend(escort.spline(member.build, &member.ids));
                seat.send(("escort-spline-start", frames), &self.log);
            }
        }
    }

    /// Sends every ready player the Escort frames `build` makes for them, after announcing the mode's IDs.
    fn send_escort(&mut self, label: &'static str, build: impl Fn(&super::escort::Escort, &mut Member) -> Vec<u8>) {
        let Some(escort) = &self.escort else { return };
        for seat in &mut self.members {
            let member = &mut seat.member;
            if !member.ready || member.brain.is_some() { continue; }
            let mut frames = super::events::announce(member.build, &mut member.ids, &escort.ids());
            frames.extend(build(escort, member));
            seat.send((label, frames), &self.log);
        }
    }

    fn send_zones(&mut self, doors: bool) {
        let Some(zones) = &self.zone_control else { return };
        for seat in &mut self.members {
            let member = &mut seat.member;
            if !member.ready || member.brain.is_some() { continue; }
            let mut frames = super::events::announce(member.build, &mut member.ids, &zones.ids());
            if doors { frames.extend(zones.doors(member.build, &member.ids)); }
            frames.extend(zones.points(member.build, &member.ids));
            seat.send(("zone-control", frames), &self.log);
        }
    }

    fn score_kill(&mut self, shooter: usize) {
        let Some(team) = self.members[shooter].member.team else { return; };
        let Some(scores) = self.match_flow.as_mut().and_then(|flow| flow.score_kill(team)) else { return; };
        self.send_scores(scores);
    }

    /// Every member who sees both players learns of the death in their own IDs.
    fn report_death(&mut self, shooter: usize, victim: usize, weapon: Id, hit: &PlayerHit, kind: DamageKind, incarnation: u64, position: [f32; 3]) {
        use super::damage_feedback::{COMBAT_SOURCE_ENVIRONMENT, COMBAT_SOURCE_INVALID, COMBAT_SOURCE_MELEE,
            COMBAT_SOURCE_SKILLSCRIPT, DAMAGE_TYPE_BURN, DAMAGE_TYPE_FALL, DAMAGE_TYPE_INVALID};
        use crate::content::WeaponGroup::*;
        // One death per life: the victim's place and life name the record.
        let record = Id { low: 0x6_0000_0000 | self.members[victim].slot << 20 | incarnation & 0xF_FFFF, ..LOCAL_PLAYER };
        self.members[victim].member.death_record = Some(record);
        let (attacker, victim) = (&self.members[shooter].member, &self.members[victim].member);
        let (attacker_conn, victim_conn) = (attacker.conn(), victim.conn());
        let (attacker_team, victim_team) = (attacker.team, victim.team);
        let (attacker_profile, victim_profile) = (attacker.admission.player.profile.clone(), victim.admission.player.profile.clone());
        let firearm = matches!(crate::content::get().weapon_group(weapon),
            Some(Pistol | AssaultRifle | SubMachinegun | LightMachinegun | Shotgun | SniperRifle | Rifle));
        let (death_weapon, skill, combat_source, damage_type) = if hit.melee {
            (weapon, Id::NULL, COMBAT_SOURCE_MELEE, DAMAGE_TYPE_INVALID)
        } else if let DamageKind::Burn { death_weapon } = kind {
            let skill = match crate::content::get().ability(weapon).and_then(|ability| ability.mechanic) {
                Some(crate::content::Mechanic::DeployedNpc(npc)) => npc.incinerator.map_or(Id::NULL, |drone| drone.patch_script),
                Some(crate::content::Mechanic::ThrownScript(thrown)) if thrown.firebomb.is_some() => thrown.equip_script,
                Some(crate::content::Mechanic::EquippedTimed(timed)) if timed.flame.is_some() => timed.equip_script,
                _ => Id::NULL,
            };
            // The native kill feed uses the skill's icon before the generic burn icon; when `skill` is null
            // (Incendiary Rounds), `bc_deathscreen` N317565 shows `Loc_Incendiary` ("Incendiary Rounds") and
            // `bc_kill_screen` N317068 keeps firearm-ignited burns on the 3D weapon preview.
            (death_weapon, skill, COMBAT_SOURCE_SKILLSCRIPT, DAMAGE_TYPE_BURN)
        } else if weapon == Id::NULL && attacker_conn == victim_conn {
            (Id::NULL, Id::NULL, COMBAT_SOURCE_ENVIRONMENT, DAMAGE_TYPE_FALL)
        } else if firearm || weapon == Id::NULL {
            (weapon, Id::NULL, COMBAT_SOURCE_INVALID, DAMAGE_TYPE_INVALID)
        } else if let Some(crate::content::Mechanic::ThrownImpact(grenade)) = crate::content::get().ability(weapon).and_then(|a| a.mechanic) {
            // Grenades carry their native impact SkillScript UID so `bc_deathscreen` N317565 resolves their
            // localized name and N303474 skips `bc_weapon_group_name(Grenade)` ("Empty") in favor of `DEVICE`.
            (weapon, grenade.impact_script, COMBAT_SOURCE_SKILLSCRIPT, DAMAGE_TYPE_INVALID)
        } else if let Some(crate::content::Mechanic::EquippedTimed(timed)) = crate::content::get().ability(weapon).and_then(|a| a.mechanic)
            && timed.flame.is_some() {
            (weapon, timed.equip_script, COMBAT_SOURCE_SKILLSCRIPT, DAMAGE_TYPE_INVALID)
        } else {
            (weapon, Id::NULL, COMBAT_SOURCE_SKILLSCRIPT, DAMAGE_TYPE_INVALID)
        };
        let log = &self.log;
        for seat in &mut self.members {
            let member = &mut seat.member;
            if !member.playing() { continue; }
            let entity = |conn| if conn == member.conn() { Some(LOCAL_PLAYER) } else {
                member.remotes.get(&conn).and_then(Option::as_ref).map(|remote| remote.entity)
            };
            let (Some(attacker), Some(victim)) = (entity(attacker_conn), entity(victim_conn)) else {
                if member.conn() == victim_conn {
                    let clock = member.server_clock() as i64;
                    let mut killed = super::damage_feedback::KillSync { victim: LOCAL_PLAYER, attacker: Id::NULL, weapon, clock, position }.message(member.build, &mut member.ids);
                    if member.gameplay.as_ref().is_some_and(|gameplay| gameplay.plan.is_some() && gameplay.spawned()) {
                        killed.extend(super::events::finish_spawn_loading(member.build, LOCAL_PLAYER, &member.ids));
                    }
                    seat.send(("player-killed", killed), log);
                }
                continue;
            };
            let frames = super::damage_feedback::Death { record, attacker, victim, attacker_profile: &attacker_profile,
                victim_profile: &victim_profile, attacker_team, victim_team, skill, weapon: death_weapon, position,
                combat_source, damage_type, melee: hit.melee, headshot: hit.part == TargetPart::Head }.message(member.build, &mut member.ids);
            // Send `KillSync` (mask 0x14: death-info group + health 0) to every playing member including
            // the victim so the victim's own `AgentKilledListener` scripts (e.g. Revved Reload) fire on death.
            let clock = member.server_clock() as i64;
            let mut killed = super::damage_feedback::KillSync { victim, attacker, weapon, clock, position }.message(member.build, &mut member.ids);
            // `KillSync` -> `RClient_Agent::OnKillerChanged` calls `SetStreamHintPoint(slot=2)` which turns
            // global loading mode on and drops the death spot to low LOD until respawn; clear it immediately.
            if member.conn() == victim_conn
                && member.gameplay.as_ref().is_some_and(|gameplay| gameplay.plan.is_some() && gameplay.spawned())
            {
                killed.extend(super::events::finish_spawn_loading(member.build, LOCAL_PLAYER, &member.ids));
            }
            seat.send(("player-death", frames), log);
            seat.send(("player-killed", killed), log);
        }
    }

    fn share_mvp_emoji(&mut self, index: usize, body: &[u8]) {
        use super::match_info::GameModeState::{PostGamePlayerPresentation, PostGameResults};
        let Some(flow) = &self.match_flow else { return; };
        if !matches!(flow.current(crate::game::time::now()).state, PostGamePlayerPresentation | PostGameResults) { return; }
        let sender = &self.members[index].member;
        let Some(team) = sender.team else { return; };
        if !sender.ready || sender.mvp_emoji.is_some() { return; }
        let Ok(emoji) = super::mvp::Emoji::read(body) else { return; };
        if emoji.sender != LOCAL_PLAYER || emoji.item == Id::NULL || emoji.item.high == LOCAL_PLAYER.high { return; }
        let Some(target_conn) = sender.remotes.iter().find_map(|(&conn, remote)| {
            remote.as_ref().filter(|remote| remote.entity == emoji.target).map(|_| conn)
        }) else { return; };
        if !self.members.iter().any(|seat| seat.member.conn() == target_conn
            && seat.member.ready && seat.member.team == Some(team)) { return; }
        self.members[index].member.mvp_emoji = Some((target_conn, emoji.item));

        let mut votes = std::collections::BTreeMap::<usize, Vec<Id>>::new();
        for seat in &self.members {
            if seat.member.team == Some(team) && let Some((target, item)) = seat.member.mvp_emoji {
                votes.entry(target).or_default().push(item);
            }
        }
        let log = &self.log;
        for seat in &mut self.members {
            let member = &mut seat.member;
            if !member.ready || member.team != Some(team) || member.brain.is_some() { continue; }
            let tally: Vec<_> = votes.iter().filter_map(|(&target, emojis)| {
                let entity = if target == member.conn() { LOCAL_PLAYER } else {
                    member.remotes.get(&target)?.as_ref()?.entity
                };
                Some((entity, emojis.clone()))
            }).collect();
            let frames = super::mvp::emoji_update(member.build, &tally, &mut member.ids);
            seat.send(("mvp-emoji", frames), log);
        }
    }

    /// A victim's emoji reaction to their latest death reaches that kill feed entry everywhere, once.
    fn share_reaction(&mut self, index: usize, body: &[u8]) {
        let member = &mut self.members[index].member;
        let conn = member.conn();
        let reaction = super::damage_feedback::Reaction::read(body)
            .ok().filter(|reaction| reaction.victim == LOCAL_PLAYER && member.death_record == Some(reaction.record)
                && reaction.emoji != Id::NULL && reaction.emoji.high != LOCAL_PLAYER.high);
        let Some(reaction) = reaction else {
            self.log.event("kill-reaction-rejected", json!({"conn": conn, "bytes": body.len()}));
            return;
        };
        member.death_record = None;
        let log = &self.log;
        for seat in &mut self.members {
            let member = &mut seat.member;
            if !member.playing() { continue; }
            let victim = if member.conn() == conn { LOCAL_PLAYER } else {
                let Some(Some(remote)) = member.remotes.get(&conn) else { continue; };
                remote.entity
            };
            let frames = super::damage_feedback::Reaction { victim, ..reaction }.message(member.build, &mut member.ids);
            seat.send(("kill-reaction", frames), log);
        }
    }

    /// Passes a member's input batch to every member who sees them.
    fn relay(&mut self, index: usize, previous: Option<input::Checkpoint>, body: &[u8], origin: [f32; 3], was_correcting: bool) {
        let live = self.is_live(crate::game::time::now());
        let sender = &mut self.members[index].member;
        // Remote soldiers take their health from relayed records, never from the sender's input.
        // Do not stamp post-respawn positive health onto an in-flight pre-respawn batch that is
        // still at the old death position before the client applies the spawn position correction.
        let health = if was_correcting && sender.relayed_health == Some(0) && sender.health() > 0 {
            0
        } else {
            sender.health()
        };
        let conn = sender.conn();
        let mut relayed = match input::relay(sender.build, body, LOCAL_PLAYER, previous, health, &mut sender.relayed, input::RelayOrigin::sender(origin)) {
            Ok(Some(relayed)) => relayed,
            Ok(None) => return,
            Err(error) => {
                self.log.event("remote-input-unsupported", json!({"conn": conn, "error": format!("{error:#}")}));
                return;
            }
        };
        relayed.complete_from(&sender.gameplay.as_ref().expect("gameplay").player.input_history, health, origin);
        relayed.lead_with(&mut sender.late_actions);
        let clock = sender.server_clock();
        let refused = relayed.limit_actions(|fields| sender.relay_budget.take(fields, clock));
        if refused > 0 { self.log.event("relay-limited", json!({"conn": conn, "actions": refused})); }
        let basic = sender.build.actions.basic;
        if health > 0 { sender.laid_down = None; }
        if let Some(body) = &sender.laid_down && let Some(seq) = relayed.keep_down(body, basic) {
            sender.laid_down = None;
            sender.relayed_health_seq = Some(seq);
        }
        if sender.relayed_health != Some(health) {
            let player = &sender.gameplay.as_ref().expect("gameplay").player;
            let (now, dying) = (sender.server_clock(), player.last_action_sequence().wrapping_add(1));
            let since = now.saturating_sub(player.damaged_at());
            let carried = if let Some(seq) = relayed.carry_health(health, basic) {
                Some(seq)
            } else if health > 0 {
                None
            } else if sender.brain.is_none() && let Some((seq, body)) = relayed.lay_down(basic, LOCAL_PLAYER, dying) {
                // This player's client learns of the death half a round trip late; the others need not wait for its answer.
                sender.laid_down = Some(body);
                self.log.event("death-shown", json!({"conn": conn, "afterMs": since}));
                Some(seq)
            } else {
                let delay = if live { (u64::from(sender.latency.rtt()) + 100).clamp(150, 400) } else { 0 };
                (since >= delay).then(|| relayed.carry_dying_fallback(basic, LOCAL_PLAYER, dying)).flatten()
            };
            if let Some(seq) = carried {
                sender.relayed_health = Some(health);
                sender.relayed_health_seq = Some(seq);
            }
        }
        if let Some(health_seq) = sender.relayed_health_seq {
            relayed.preserve_health_since(health_seq);
        }
        let items = self.members[index].member.inventory().expect("a relaying member plays").clone();
        if self.instances.netcode_debug && self.members[index].member.brain.is_none() {
            self.members[index].member.netcode.observe_relay();
        }
        let deployment_ids = self.deployment_views(index);
        let log = &self.log;
        for seat in &mut self.members {
            // A bot's view needs no soldier animation.
            if seat.member.brain.is_some() { continue; }
            let Some(Some(remote)) = seat.member.remotes.get(&conn) else { continue };
            let view = relayed.translated(|id| counterpart(id, seat, remote, &items, &deployment_ids));
            let Some(Some(remote)) = seat.member.remotes.get_mut(&conn) else { continue };
            let entity = remote.entity;
            let mut next = remote.playback;
            let Some(played) = view.play(&mut next) else { continue };
            match remote_player::relayed_frames(seat.member.build, entity, &played, &mut seat.member.ids, seat.member.packets) {
                Ok(frames) => {
                    remote.playback = next;
                    seat.deliver(("remote-input", frames), log);
                }
                Err(error) => log.event("remote-input-unsupported", json!({"conn": seat.member.conn(), "error": format!("{error:#}")})),
            }
        }
    }

    /// Each receiver has a different NPC handle, including the deployment's owner.
    fn deployment_views(&self, sender: usize) -> Vec<DeploymentView> {
        let sender = &self.members[sender].member;
        self.members.iter().filter_map(|seat| {
            let owner = &seat.member;
            let deployment = owner.gameplay.as_ref()?.player.abilities.deployment?.created()?;
            let sender_entity = if owner.conn() == sender.conn() { deployment.entity } else {
                sender.remotes.get(&owner.conn())?.as_ref()?.deployment_entity(deployment.instance)?
            };
            Some(DeploymentView { owner: owner.conn(), instance: deployment.instance,
                owner_entity: deployment.entity, sender_entity })
        }).collect()
    }

    /// Shows a member's uses beyond their input, such as throws and aiming, to every member who sees them.
    fn show(&mut self, index: usize) {
        let sender = &mut self.members[index].member;
        let shown = sender.take_shown();
        for use_ in &shown {
            match use_ {
                remote_player::Shown::Pulse { kind, .. } => {
                    self.warn_detected(index, kind.warning_script, kind.radius);
                }
                remote_player::Shown::Detected { group, detection, duration_ms, .. } => self.reveal(index, *group, *detection, Some(*duration_ms)),
                remote_player::Shown::SkillStopped(skill) => {
                    if let Some(detection) = skill.detection() { self.reveal(index, skill.instance, detection, None); }
                }
                _ => {}
            }
        }
        let sender = &mut self.members[index].member;
        let deployments = shown.iter().any(|shown| matches!(shown, remote_player::Shown::Deployment(_)));
        let Some(items) = sender.inventory().cloned().filter(|_| !shown.is_empty()) else { return };
        let conn = sender.conn();
        let deployment_ids = self.deployment_views(index);
        let log = &self.log;
        for seat in &mut self.members {
            let Some(Some(remote)) = seat.member.remotes.get(&conn) else { continue };
            let views: Vec<_> = shown.iter().map(|shown| shown.translated(|id| counterpart(id, seat, remote, &items, &deployment_ids))).collect();
            let mut frames = Vec::new();
            for view in views {
                let rendered = view.context("the use names an object this member does not know")
                    .and_then(|view| seat.member.render_shown(conn, &view));
                match rendered {
                    Ok(rendered) => frames.extend(rendered),
                    Err(error) => log.event("remote-use-unsupported", json!({"conn": seat.member.conn(), "other": conn,
                        "error": format!("{error:#}")})),
                }
            }
            if !frames.is_empty() {
                let soldier = seat.member.remotes[&conn].as_ref().expect("a shown soldier").entity;
                seat.send_about("remote-use", frames, Note::About, soldier, log);
            }
        }
        if deployments { self.sync_teams(); }
    }

    /// Shows every deployed member to every other playing member, and their changes to those who see them.
    fn share(&mut self) {
        if self.members.len() < 2 {
            return;
        }
        let mut shared = Vec::new();
        for seat in &mut self.members {
            let member = &mut seat.member;
            // The pre-match lineup shows teammates' soldiers, so they exist from placement on.
            let Some(gameplay) = member.gameplay.as_ref().filter(|gameplay| gameplay.placed()) else { continue };
            let deployed = gameplay.spawned();
            let Some(appearance) = member.appearance() else { continue };
            let Some(sequence) = member.relayed.or_else(|| member.input_checkpoint().map(|checkpoint| checkpoint.sequence)) else { continue };
            member.relayed = Some(sequence);
            let player = &member.gameplay.as_ref().expect("playing member").player;
            shared.push(Shared { conn: member.conn(), slot: seat.slot, appearance, sequence, spawn: player.position, incarnation: player.incarnation, deployed,
                selected_weapon: player.inventory.selected_weapon, team: member.team, state: member.state, ongoing: member.ongoing(),
                profile: member.admission.player.profile.clone(), human: member.brain.is_none(), name: member.admission.player.name.clone(),
                pose: super::equipped_cosmetic(member.build, &member.player.cosmetics, super::Slot::Pose),
                card: super::equipped_cosmetic(member.build, &member.player.cosmetics, super::Slot::PlayerCard),
                score: member.stats.score, xp: member.player.progression.xp, levels: member.levels() });
        }
        let mut changed = false;
        let log = &self.log;
        for seat in &mut self.members {
            if !seat.member.playing() {
                continue;
            }
            let (human, clock) = (seat.member.brain.is_none(), seat.member.server_clock());
            let mut party_records = Vec::new();
            for other in &shared {
                if other.conn == seat.member.conn() {
                    continue;
                }
                let Member { remotes, build, ids, .. } = &mut seat.member;
                if let Some(Some(remote)) = remotes.get_mut(&other.conn) {
                    remote.inventory.selected_weapon = other.selected_weapon;
                    if human && other.human && (remote.level != other.levels.player
                        || remote.party_record_at.is_none_or(|sent| clock.saturating_sub(sent) >= PARTY_RECORD_INTERVAL_MS)) {
                        remote.party_record_at = Some(clock);
                        party_records.extend(super::match_roster::party_member(build, remote.entity, &other.profile, other.levels.player, ids));
                    }
                    if remote.level != other.levels.player {
                        remote.level = other.levels.player;
                        let frames = super::progression::xp_update(build, ids, remote.entity, 0, 0, other.xp, remote.level,
                            super::progression::config().player_xp.xp_type_index as i32);
                        seat.send(("remote-level", frames), log);
                    }
                }
                match seat.member.remotes.get(&other.conn) {
                    None => {}
                    // A soldier created before its owner deploys keeps a broken pose until it respawns (S2, live).
                    Some(Some(remote)) if remote.incarnation != other.incarnation || remote.deployed != other.deployed => {
                        match seat.member.respawn_remote(other) {
                            Ok(frames) => {
                                let soldier = seat.member.remotes[&other.conn].as_ref().expect("a shown soldier").entity;
                                seat.send_about("remote-respawn", frames, Note::Resets, soldier, log);
                            }
                            Err(error) => log.event("remote-respawn-failed", json!({"conn": seat.member.conn(), "other": other.conn,
                                "error": format!("{error:#}")})),
                        }
                        continue;
                    }
                    Some(Some(remote)) if remote.appearance != other.appearance => {
                        match seat.member.update_remote(other.conn, &other.appearance) {
                            Ok(frames) => {
                                log.event("remote-player-changed", json!({"conn": seat.member.conn(), "other": other.conn}));
                                seat.send(("remote-player-changed", frames), log);
                            }
                            Err(error) => log.event("remote-player-change-failed", json!({"conn": seat.member.conn(), "other": other.conn,
                                "error": format!("{error:#}")})),
                        }
                        continue;
                    }
                    Some(_) => continue,
                }
                let entity = Id { low: FIRST_REMOTE + other.slot, ..LOCAL_PLAYER };
                match seat.member.show_remote(other, entity) {
                    Ok((mut frames, inventory)) => {
                        changed = true;
                        frames.extend(other.state.snapshot(seat.member.build, entity, &seat.member.ids));
                        let mut remote = Remote::new(entity, inventory, other.appearance.clone(), other.sequence);
                        remote.incarnation = other.incarnation;
                        remote.deployed = other.deployed;
                        remote.level = other.levels.player;
                        seat.member.remotes.insert(other.conn, Some(remote));
                        for ongoing in &other.ongoing {
                            match seat.member.render_shown(other.conn, ongoing) {
                                Ok(rendered) => frames.extend(rendered),
                                Err(error) => log.event("remote-use-unsupported", json!({"conn": seat.member.conn(), "other": other.conn,
                                    "error": format!("{error:#}")})),
                            }
                        }
                        log.event("remote-player-shown", json!({"conn": seat.member.conn(), "other": other.conn, "entity": entity.to_guid()}));
                        seat.send_about("remote-player", frames, |soldier| Note::Creates(soldier, other.sequence), entity, log);
                    }
                    Err(error) => {
                        // Without player creation for this build the others stay hidden; trying again would repeat the error.
                        seat.member.remotes.insert(other.conn, None);
                        log.event("remote-player-unsupported", json!({"conn": seat.member.conn(), "error": format!("{error:#}")}));
                    }
                }
            }
            if !party_records.is_empty() { seat.send(("party-member", party_records), log); }
        }
        if changed {
            self.sync_teams();
            // The roster links agent IDs to the profile cache used by the kill feed.
            self.sync_match_roster(true);
            if self.escort.as_ref().is_some_and(|escort| escort.preparation_started()) {
                self.send_escort("escort-tracked", |escort, member| {
                    escort.tracked(member.build, &member.ids, |conn| agent_in_view(member, conn))
                });
            }
            self.send_hot_shot();
            self.send_bomb_carrier();
            // Soldiers that just became visible carry their collected points.
            if let Some(hot_shot) = &self.hot_shot {
                let metadata = hot_shot.rules().metadata.held;
                for (conn, held) in hot_shot.held_counts() { self.send_held(conn, held, metadata); }
            }
        }
    }

    /// Chooses where a dead player returns, among the sectors its team may use now.
    fn choose_respawn(&mut self, index: usize) {
        let Some((spawn, entry)) = self.pick_respawn(index) else { return; };
        self.use_respawn(spawn.position, entry);
        self.members[index].member.gameplay.as_mut().expect("a match member plays").respawn_at = Some(spawn);
    }

    fn use_respawn(&mut self, position: [f32; 3], entry: serde_json::Value) {
        self.log.event("respawn-chosen", entry);
        self.respawned_at.retain(|(used, _)| *used != position);
        self.respawned_at.push((position, crate::game::time::now()));
    }

    /// A player joining a running match appears where a respawn would, not at their team's start, which the
    /// enemy may hold by then. The choice is renewed until their character is ready.
    fn place_late_joiners(&mut self) {
        for index in 0..self.members.len() {
            let Some(gameplay) = self.members[index].member.gameplay.as_ref() else { continue; };
            if gameplay.awaits_placement() {
                if gameplay.placement.as_ref().is_some_and(|(at, _)| crate::game::time::since(*at) < PLACEMENT_RENEWAL) { continue; }
                let Some((spawn, entry)) = self.pick_respawn(index) else { continue; };
                let gameplay = self.members[index].member.gameplay.as_mut().expect("a match member plays");
                gameplay.respawn_at = Some(spawn);
                gameplay.placement = Some((crate::game::time::now(), entry));
            } else if gameplay.placement.is_some() {
                let gameplay = self.members[index].member.gameplay.as_mut().expect("a match member plays");
                let (_, entry) = gameplay.placement.take().expect("just checked");
                let position = gameplay.player.position.position;
                self.use_respawn(position, entry);
            }
        }
    }

    fn pick_respawn(&self, index: usize) -> Option<(crate::content::Spawn, serde_json::Value)> {
        let opened = self.opened_checkpoints();
        let member = &self.members[index].member;
        let (Some(plan), Some(team)) = (member.match_plan(), member.team) else { return None; };
        // One-life rounds only have initial sectors. The admin spawn uses the current round's spawn.
        if plan.rules.one_life() { return None; }
        let (conn, now) = (member.conn(), member.server_clock());
        let settings = &plan.loading.respawn_settings[plan.mode.base()];
        let preset = &member.build.matchmaking.respawn_presets[&settings.preset];
        // Zone Control and Escort respawn each team in its current phase's sector; Occupy restricts to the active hill's sectors.
        let sector = self.zone_control.as_ref().map(|zones| zones.respawn_sector(team))
            .or_else(|| self.escort.as_ref().map(|escort| escort.respawn_sector(team)));
        let eligible = sector.as_ref().map(std::slice::from_ref).or_else(|| self.occupy.as_ref().map(|occupy| occupy.respawn_sectors()))
            .filter(|sectors| !sectors.is_empty());
        let sectors: Vec<_> = plan.respawns.iter().zip(&settings.sectors).enumerate()
            .filter(|(sector, _)| eligible.is_none_or(|eligible| eligible.contains(sector)))
            .map(|(_, (points, &rule))| (&points[..], rule)).collect();

        let collision = collision::for_map(member.build, plan.map, opened);
        let sees = |from, to| collision.as_ref().is_some_and(|collision| in_sight(collision, from, to));
        let team_of = |allied: bool| self.members.iter().filter(move |seat| seat.member.team.is_some_and(|other| (other == team) == allied))
            .filter_map(|seat| Some((seat.member.conn(), seat.member.gameplay.as_ref()?)));
        let scene = respawn::Scene {
            team,
            enemies: team_of(false).filter(|(_, gameplay)| gameplay.player.alive())
                .map(|(_, gameplay)| (gameplay.player.position.position, gameplay.player.position.angle)).collect(),
            allies: team_of(true).filter(|&(other, gameplay)| other != conn && gameplay.player.alive())
                .map(|(_, gameplay)| gameplay.player.position.position).collect(),
            ally_deaths: team_of(true).filter_map(|(_, gameplay)| Some((gameplay.player.position.position, now.saturating_sub(gameplay.died_at?)))).collect(),
            points: self.domination.as_ref().map(|dom| dom.capture_points()).unwrap_or_default(),
            hills: self.occupy.as_ref().map(|occupy| occupy.shown_hills()).unwrap_or_default(),
            sees: &sees,
            since_used: &|at| self.respawned_at.iter().find(|(used, _)| *used == at).map(|(_, used)| crate::game::time::since(*used).as_secs_f32()),
        };
        let respawn::Choice { spawn, weight, safe, clearance } = respawn::choose(preset, &sectors, &scene, random_index);
        let nearest = scene.enemies.iter().map(|&(at, _)| distance(at, spawn.position)).min_by(f32::total_cmp);
        Some((spawn, json!({"instance": self.id, "conn": conn, "position": spawn.position, "weight": weight, "safe": safe, "clearance": clearance,
            "nearestEnemy": nearest, "inSight": scene.enemies.iter().any(|&(at, _)| distance(at, spawn.position) <= 90. && sees(at, spawn.position))})))
    }

    /// Dead match players respawn once the mode's respawn delay has passed if they asked during it,
    /// otherwise on their own after the forced respawn delay.
    fn force_respawns(&mut self) {
        if self.match_flow.as_ref().is_some_and(|flow| !flow.in_game()) { return; }
        self.place_late_joiners();
        for index in 0..self.members.len() {
            let member = &mut self.members[index].member;
            let Some(plan) = member.match_plan() else { continue; };
            let now = member.server_clock();
            let gameplay = member.gameplay.as_mut().expect("a match member plays");
            if !gameplay.dead() {
                gameplay.died_at = None;
                gameplay.respawn_requested = false;
                continue;
            }
            let Some(died_at) = gameplay.died_at else {
                gameplay.died_at = Some(now);
                // Deaths without a damage source (admin kill, falling) leave mines too.
                let mut frames = gameplay.player.abilities.clear_mines(member.build, &member.ids);
                if member.brain.is_some() {
                    let player = &mut gameplay.player;
                    frames.extend(player.abilities.end_bot_uses(member.build, &mut player.inventory, &member.ids, now));
                }
                // Team Elimination players stay down until the next round.
                if !plan.rules.one_life() {
                    frames.extend(super::events::respawn_timer(member.build, now, plan.rules, &member.ids));
                }
                self.members[index].send(("respawn-timer", frames), &self.log);
                self.show(index);
                continue;
            };
            if plan.rules.one_life() { continue; }
            let requested = gameplay.respawn_requested;
            let delay = if requested { plan.rules.respawn_delay_ms } else { plan.rules.forced_respawn_delay_ms };
            if now < died_at + delay { continue; }
            self.choose_respawn(index);
            let seat = &mut self.members[index];
            let member = &mut seat.member;
            let gameplay = member.gameplay.as_mut().expect("a match member plays");
            match gameplay.respawn_chosen(member.build, &mut member.ids, now) {
                Ok(frames) => { seat.send((if requested { "requested-respawn" } else { "forced-respawn" }, frames), &self.log); }
                Err(error) => self.log.event("forced-respawn-failed", json!({"conn": member.conn(), "error": format!("{error:#}")})),
            }
        }
    }

    /// `scr_LT_killVolume`: a living soldier whose feet enter one of the map's kill boxes dies, without kill credit.
    fn kill_volumes(&mut self) {
        for index in 0..self.members.len() {
            let member = &self.members[index].member;
            let Some(plan) = member.match_plan() else { continue; };
            let player = &member.gameplay.as_ref().expect("a match member plays").player;
            let feet = player.position.position;
            if !player.alive() || !plan.loading.kill_volumes.iter().any(|rows| super::zone_control::inside_box(rows, feet)) { continue; }
            self.log.event("kill-volume", json!({"instance": self.id, "conn": member.conn(), "position": feet}));
            // Boxes also lie above maps, where only a flying player gets.
            self.members[index].member.gameplay.as_mut().expect("a match member plays").conduct.unsupported(feet);
            self.damage_player(index, index, Id::NULL, PlayerHit { origin: feet, impact: feet, part: TargetPart::Body,
                amount: f32::INFINITY, rewind: 0, melee: false, hard_headed: false });
        }
    }

    /// Keeps a map volume's damaging status on the living players inside it. `combat_fields` starts its graph and ends it.
    fn damage_volumes(&mut self) {
        /// Status graphs read their duration once, when they start; leaving the volume ends the status.
        const STATUS_MS: u64 = 3_600_000;
        for index in 0..self.members.len() {
            let seat = &mut self.members[index];
            let member = &mut seat.member;
            let Some(damage) = member.match_plan().and_then(|plan| plan.loading.damage_volumes.as_ref()) else { return };
            let now = member.server_clock();
            let gameplay = member.gameplay.as_mut().expect("a match member plays");
            let player = &mut gameplay.player;
            let feet = player.position.position;
            let inside = player.alive() && damage.volumes.iter().any(|v| super::zone_control::inside_volume(&v.polygon, v.floor, v.height, feet));
            let status = gameplay.combat_statuses.iter_mut().find(|status| status.kind == damage.status);
            if !inside {
                if let Some(status) = status { status.until = now; }
                continue;
            }
            let hurts = now >= gameplay.volume_damage_at;
            if hurts { gameplay.volume_damage_at = now + damage.tick_ms; }
            if status.is_none() {
                let status = super::skills::UserStatus { kind: damage.status, rule: player.inventory.instance(), item: Id::NULL, refill_ms: 0,
                    graph: None, remaining_ms: STATUS_MS, until: now + STATUS_MS };
                let frames = status.activate(member.build, LOCAL_PLAYER, &mut member.ids);
                player.abilities.show_status(remote_player::Shown::Status(status));
                gameplay.combat_statuses.push(status);
                seat.send(("damage-volume", frames), &self.log);
            }
            if !hurts { continue; }
            self.damage_player(index, index, Id::NULL, PlayerHit { origin: feet, impact: feet, part: TargetPart::Body,
                amount: damage.tick_damage, rewind: 0, melee: false, hard_headed: false });
        }
    }

    /// Proximity Heal: living players with the talent heal living friendly players, themselves
    /// included, inside their cylinder (vertically centred on the healer, a server assumption).
    fn proximity_heal(&mut self) {
        use super::talents::*;
        let healers: Vec<(usize, Option<team::Team>, [f32; 3])> = self.members.iter().filter_map(|seat| {
            let player = &seat.member.gameplay.as_ref()?.player;
            (player.alive() && player.has_talent(PROXIMITY_HEAL)).then_some((seat.member.conn(), seat.member.team, player.position.position))
        }).collect();
        let log = &self.log;
        let mut healed = Vec::new();
        for seat in &mut self.members {
            let member = &mut seat.member;
            let (conn, team, now, build) = (member.conn(), member.team, member.server_clock(), member.build);
            let Some(gameplay) = member.gameplay.as_mut() else { continue; };
            let player = &mut gameplay.player;
            let position = player.position.position;
            if gameplay.area_healing.iter().any(|healing| healing.heal.suppresses_proximity_heal) {
                gameplay.proximity_healing = None;
                continue;
            }
            if let Some(healing) = gameplay.proximity_healing {
                let healer = healers.iter().find(|(healer, ..)| *healer == healing.source);
                let keeps = player.alive() && !player.at_full_health(build) && now < healing.started + PROXIMITY_DURATION_MS
                    && healer.is_some_and(|&(.., at)| distance(at, position) < PROXIMITY_RADIUS);
                if !keeps { gameplay.proximity_healing = None; }
            }
            if gameplay.proximity_healing.is_none() && player.alive() && !player.at_full_health(build) {
                let source = healers.iter().find(|&&(healer, healer_team, at)| (healer == conn || team.is_some() && healer_team == team)
                    && distance([at[0], 0., at[2]], [position[0], 0., position[2]]) <= PROXIMITY_RADIUS
                    && (at[1] - position[1]).abs() <= PROXIMITY_HEIGHT / 2.);
                gameplay.proximity_healing = source.map(|&(source, ..)| ProximityHealing { source, started: now, healed_until: now });
            }
            let Some(healing) = gameplay.proximity_healing.as_mut() else { continue; };
            let ticks = (now - healing.healed_until) / PROXIMITY_TICK_MS;
            healing.healed_until += ticks * PROXIMITY_TICK_MS;
            let before = player.health;
            if ticks > 0 && player.heal(build, ticks as f32 * PROXIMITY_HEAL_PER_TICK) {
                if healing.source != conn { healed.push((healing.source, conn, player.health - before, under_fire(player, now))); }
                let frames = player.health_snapshot(build, &member.ids, now);
                seat.send(("proximity-heal", frames), log);
            }
        }
        for (healer, patient, amount, savior) in healed {
            if let Some(seat) = self.members.iter_mut().find(|seat| seat.member.conn() == healer) {
                seat.member.stats.healing_done += amount.round() as i32;
            }
            self.credit_support(healer, score_feedback::Kind::Heal, patient, amount, savior);
        }
    }

    /// Applies independent healing statuses from friendly areas. Repeated areas of the same
    /// status renew one rule; a non-renewing area applies at most once to each player.
    fn area_heal(&mut self) {
        use super::{events::{self, TalentRuleState}, talents::AreaHealing};
        use crate::content::AreaHeal;
        struct HealingSource {
            key: (usize, Id),
            /// The player who heals: the owner, or whoever took the device over. None for a map volume,
            /// which heals everyone inside it and credits nobody.
            healer: Option<usize>,
            team: Option<team::Team>,
            position: [f32; 3],
            /// A map volume's extent; abilities heal in their cylinder around `position`.
            volume: Option<&'static crate::build::HealingVolume>,
            area: super::abilities::HealingArea,
        }
        /// A volume heals for as long as a player stays inside. Its rule claims an hour, as status graphs read
        /// their duration once when they start; leaving ends it.
        const VOLUME_STATUS_MS: u64 = 3_600_000;
        let map_volumes = self.members.iter().find_map(|seat| seat.member.match_plan()).map_or(&[][..], |plan| &plan.loading.healing_volumes[..]);
        let volume_sources = map_volumes.iter().enumerate().map(|(index, volume)| {
            let heal = crate::content::get().ability(volume.ability).and_then(|ability| ability.mechanic?.area_heal())
                .expect("checked at startup: healing volumes name an ability with a healing area");
            let instance = Id { low: index as u64, high: 0 };
            HealingSource { key: (usize::MAX, instance), healer: None, team: None, position: [0.; 3], volume: Some(volume),
                area: super::abilities::HealingArea { instance, heal, remaining_ms: VOLUME_STATUS_MS, position: None, taken_by: None } }
        });
        let sources: Vec<HealingSource> = volume_sources.chain(self.members.iter().flat_map(|seat| {
            let mut sources = Vec::new();
            if let Some(gameplay) = &seat.member.gameplay {
                let player = &gameplay.player;
                for area in player.abilities.healing_areas(seat.member.server_clock()) {
                    if area.position.is_none() && !player.alive() { continue; }
                    let (healer, team) = area.taken_by.unwrap_or((seat.member.conn(), seat.member.team));
                    sources.push(HealingSource { key: (seat.member.conn(), area.instance), healer: Some(healer), team,
                        position: area.position.unwrap_or(player.position.position), volume: None, area });
                }
            }
            sources
        })).collect();
        // The native status graph captures its buff duration on Init, before rule refreshes.
        let status_duration = |heal: AreaHeal, remaining: u64| {
            if heal.refreshes { remaining + heal.duration_ms } else { heal.duration_ms }
        };
        let log = &self.log;
        let mut healed = Vec::new();
        let mut changed_statuses = Vec::new();
        for (index, seat) in self.members.iter_mut().enumerate() {
            let member = &mut seat.member;
            let (conn, team, now, build) = (member.conn(), member.team, member.server_clock(), member.build);
            let Some(gameplay) = member.gameplay.as_mut() else { continue; };
            let player = &mut gameplay.player;
            let position = player.position.position;
            let covers = |source: &&HealingSource| {
                if let Some(volume) = source.volume {
                    return super::zone_control::inside_volume(&volume.polygon, volume.floor, volume.height, position);
                }
                let at = source.position;
                (source.healer == Some(conn) || team.is_some() && source.team == team)
                    && distance([at[0], 0., at[2]], [position[0], 0., position[2]]) <= source.area.heal.radius
                    && (at[1] - position[1]).abs() <= source.area.heal.height / 2.
            };
            let shown_before = member.shown.len();
            let end = |healing: &AreaHealing, player: &mut super::player::Player, ids: &crate::wire::IdTable, shown: &mut Vec<_>| {
                let mut frames = events::talent_rule(build, LOCAL_PLAYER, healing.instance, healing.heal.status_action, TalentRuleState::End, ids);
                if let Some(graph) = healing.graph { frames.extend(super::skills::stop(build, LOCAL_PLAYER, graph, ids)); }
                if let Some(bonus) = healing.heal.health_bonus { frames.extend(player.set_health_bonus(build, bonus, 0, ids, now)); }
                if healing.observed() { shown.push(remote_player::Shown::StatusEnded { rule: healing.instance }); }
                frames
            };
            let mut frames = Vec::new();
            // The disruption cures this healing status every tick, so it cannot be gained while it lasts.
            let cured = gameplay.disruption.map(|disruption| disruption.lockout.cures_healing);
            gameplay.applied_healing_areas.retain(|key| sources.iter().any(|source| source.key == *key));
            let mut active = Vec::new();
            for mut healing in std::mem::take(&mut gameplay.area_healing) {
                if !player.alive() || cured == Some(healing.heal.status_action)
                    || healing.heal.cancelled_by_damage && player.damage_sequence != healing.damage_sequence {
                    frames.extend(end(&healing, player, &member.ids, &mut member.shown));
                    continue;
                }
                if healing.heal.refreshes && let Some(source) = sources.iter().filter(covers)
                    .find(|source| source.area.heal.status_action == healing.heal.status_action) {
                    healing.until = now + healing.heal.duration_ms;
                    if now.saturating_sub(healing.healed_until) >= healing.heal.tick_ms {
                        let remaining_ms = status_duration(healing.heal, source.area.remaining_ms);
                        healing.claimed_until = now + remaining_ms;
                        frames.extend(events::talent_rule(build, LOCAL_PLAYER, healing.instance, healing.heal.status_action,
                            TalentRuleState::Refresh { remaining_ms }, &member.ids));
                        if let Some(status) = healing.observed_status(now) {
                            member.shown.push(remote_player::Shown::StatusRefreshed { rule: status.rule, remaining_ms: status.remaining_ms });
                        }
                    }
                }
                let ticks = (now.min(healing.until) - healing.healed_until.min(healing.until)) / healing.heal.tick_ms;
                healing.healed_until += ticks * healing.heal.tick_ms;
                let before = player.health;
                if ticks > 0 && player.heal(build, ticks as f32 * healing.heal.heal_per_tick) {
                    if healing.healer != conn { healed.push((healing.healer, conn, player.health - before, under_fire(player, now), healing.heal.status_action)); }
                    frames.extend(player.health_snapshot(build, &member.ids, now));
                }
                if healing.heal.ends_at_full_health && player.at_full_health(build) || now >= healing.until {
                    frames.extend(end(&healing, player, &member.ids, &mut member.shown));
                    continue;
                }
                if healing.graph.is_none() && build.events.talent_rule.is_some() {
                    // Rule records are queued by the client, so the graph starts on the next tick.
                    let graph = player.inventory.instance();
                    frames.extend(events::announce(build, &mut member.ids, &[healing.heal.status_script, graph]));
                    frames.extend(super::skills::start_for_rule(build, LOCAL_PLAYER, healing.heal.status_script, graph, healing.instance, &member.ids));
                    healing.graph = Some(graph);
                }
                active.push(healing);
            }
            for source in sources.iter().filter(covers) {
                if !player.alive() { break; }
                if cured == Some(source.area.heal.status_action) { continue; }
                let (key, area) = (source.key, source.area);
                let heal = area.heal;
                if !heal.refreshes {
                    if gameplay.applied_healing_areas.contains(&key) { continue; }
                    gameplay.applied_healing_areas.push(key);
                }
                if active.iter().any(|healing| healing.heal.status_action == heal.status_action)
                    || heal.ends_at_full_health && player.at_full_health(build) { continue; }
                let instance = player.inventory.instance();
                frames.extend(events::announce(build, &mut member.ids, &[heal.status_action, instance]));
                let claimed_ms = status_duration(heal, area.remaining_ms);
                frames.extend(events::talent_rule(build, LOCAL_PLAYER, instance, heal.status_action,
                    TalentRuleState::Activate { remaining_ms: claimed_ms }, &member.ids));
                if let Some(bonus) = heal.health_bonus {
                    frames.extend(events::announce(build, &mut member.ids, &[bonus.attribute]));
                    frames.extend(player.set_health_bonus(build, bonus, bonus.amount, &member.ids, now));
                }
                let before = player.health;
                if player.heal(build, heal.heal_per_tick) {
                    if let Some(healer) = source.healer.filter(|&healer| healer != conn) {
                        healed.push((healer, conn, player.health - before, under_fire(player, now), heal.status_action));
                    }
                    frames.extend(player.health_snapshot(build, &member.ids, now));
                }
                let healing = AreaHealing { heal, healer: source.healer.unwrap_or(conn), instance, graph: None, until: now + heal.duration_ms,
                    claimed_until: now + claimed_ms,
                    healed_until: now, damage_sequence: player.damage_sequence };
                if heal.ends_at_full_health && player.at_full_health(build) { frames.extend(end(&healing, player, &member.ids, &mut member.shown)); }
                else {
                    if let Some(status) = healing.observed_status(now) { member.shown.push(remote_player::Shown::Status(status)); }
                    active.push(healing);
                }
            }
            gameplay.area_healing = active;
            if member.shown.len() != shown_before { changed_statuses.push(index); }
            if !frames.is_empty() { seat.send(("area-heal", frames), log); }
        }
        for index in changed_statuses { self.show(index); }
        for (healer, patient, amount, savior, status_action) in healed {
            if let Some(seat) = self.members.iter_mut().find(|seat| seat.member.conn() == healer) {
                seat.member.stats.healing_done += amount.round() as i32;
                let (stat, amount) = (super::progression::healing_stat(status_action), amount.round() as u32);
                if let Some(stat) = stat { seat.member.count_stat(stat, amount); }
                let faction = seat.member.gameplay.as_ref().and_then(|gameplay| gameplay.player.applied).map(|applied| applied.faction);
                seat.member.badges.healed(seat.member.server_clock(), faction, patient, stat, amount);
            }
            self.credit_support(healer, score_feedback::Kind::Heal, patient, amount, savior);
        }
    }

    fn drones(&mut self) {
        let opened = self.opened_checkpoints();
        use super::skills::fire::FirePatch;
        for owner in 0..self.members.len() {
            let member = &mut self.members[owner].member;
            let now = member.server_clock();
            let (conn, build) = (member.conn(), member.build);
            let collision = member.match_plan().and_then(|plan| collision::for_map(build, plan.map, opened));
            let collision = collision.as_ref();
            let Some(gameplay) = member.gameplay.as_mut() else { continue; };
            let frames = gameplay.player.abilities.fly_turret(build, now, collision, &member.ids);
            if !frames.is_empty() { self.members[owner].send(("stolas-flight", frames), &self.log); }
            let member = &mut self.members[owner].member;
            let gameplay = member.gameplay.as_mut().expect("device owner");
            let (frames, update) = gameplay.player.abilities.fly_deployment(build, now, collision, &member.ids);
            if !frames.is_empty() { self.members[owner].send(("incinerator-flight", frames), &self.log); }
            let Some((deployment, patch, finished)) = update else { continue; };
            let drone = deployment.incinerator().expect("a flying drone");
            let source_conn = deployment.taken_by().map_or(conn, |(by, _)| by);
            if let Some(position) = patch {
                let gameplay = self.members[owner].member.gameplay.as_mut().expect("device owner");
                gameplay.fire_patches.retain(|patch| now < patch.until);
                gameplay.fire_patches.push(FirePatch { source: source_conn, weapon: deployment.weapon(), position,
                    until: now + drone.patch_duration_ms, next_tick: now, radius: drone.patch_radius,
                    damage: drone.patch_damage, tick_ms: drone.patch_tick_ms, burn_ms: drone.burn_ms });
                let seat = &mut self.members[owner];
                let build = seat.member.build;
                let mut frames = super::events::announce(build, &mut seat.member.ids, &[&[drone.patch_script][..], &deployment.patch_instances()].concat());
                frames.extend(deployment.fire_patch(build, position, &seat.member.ids));
                seat.send(("incinerator-fire", frames), &self.log);
            }
            if !finished { continue; }
            let Some(source) = self.index_of(source_conn) else { continue; };
            let team = self.members[source].member.team;
            let origin = deployment.position();
            let blast = build.blasts[&deployment.weapon()];
            let victims: Vec<_> = self.members.iter().enumerate().filter_map(|(index, seat)| {
                if index == source || team.is_none() || seat.member.team.is_none() || seat.member.team == team { return None; }
                let player = &seat.member.gameplay.as_ref()?.player;
                let impact = above(player.position.position, BODY_HEIGHT);
                if !player.alive() || collision.is_some_and(|map| map.blocked(origin, impact, Query::Shot)) { return None; }
                let feet = player.position.position;
                let nearest = [feet[0], origin[1].clamp(feet[1], feet[1] + SOLDIER_HEIGHT), feet[2]];
                let damage = blast.damage((distance(origin, nearest) - SOLDIER_RADIUS).max(0.));
                (damage > 0.).then_some((index, impact, damage))
            }).collect();
            self.log.event("drone-detonated", json!({"instance": self.id, "owner": conn, "position": origin, "victims": victims.len()}));
            for (victim, impact, amount) in victims {
                self.damage_player(source, victim, deployment.weapon(), PlayerHit { origin, impact,
                    part: TargetPart::Body, amount, rewind: 0, melee: false, hard_headed: false });
            }
        }
    }

    /// Sets a living victim on fire; a stronger or longer burn that is already running is kept.
    fn ignite(&mut self, source: usize, victim: usize, weapon: Id, death_weapon: Id, origin: [f32; 3], damage: u32, tick_ms: u64, burn_ms: u64) {
        use super::skills::fire::Burning;
        let conn = self.members[source].member.conn();
        let member = &mut self.members[victim].member;
        let now = member.server_clock();
        let Some(gameplay) = member.gameplay.as_mut().filter(|gameplay| gameplay.player.alive()) else { return; };
        match &mut gameplay.burning {
            Some(burn) if burn.incarnation == gameplay.player.incarnation => {
                if damage >= burn.damage { burn.weapon = weapon; burn.death_weapon = death_weapon; burn.damage = damage; }
                burn.incendiary = true;
                burn.source = conn;
                burn.origin = origin;
                burn.until = burn.until.max(now + burn_ms);
            }
            _ => gameplay.burning = Some(Burning { incendiary: true, source: conn, weapon, death_weapon, incarnation: gameplay.player.incarnation,
                origin, until: now + burn_ms, next_tick: now, damage, tick_ms, status: None }),
        }
    }

    fn burn_status(&mut self, victim: usize, burn: &mut super::skills::fire::Burning, active: bool) {
        use super::{remote_player::Shown, skills::UserStatus};
        let member = &mut self.members[victim].member;
        let now = member.server_clock();
        let build = member.build;
        let player = &mut member.gameplay.as_mut().expect("burn victim").player;
        let mut frames = Vec::new();
        match burn.status {
            Some(status) if !active || now >= status.until => {
                frames.extend(status.end(build, LOCAL_PLAYER, &member.ids));
                member.shown.push(Shown::StatusEnded { rule: status.rule });
                burn.status = None;
            }
            Some(mut status) if status.graph.is_none() => {
                frames.extend(status.start_graph(build, LOCAL_PLAYER, player.inventory.instance(), &mut member.ids));
                burn.status = Some(status);
            }
            None if active => {
                if let Some(kind) = build.burn_status {
                    let status = UserStatus { kind, rule: player.inventory.instance(), item: Id::NULL, refill_ms: 0,
                        graph: None, remaining_ms: burn.until - now, until: burn.until };
                    frames.extend(status.activate(build, LOCAL_PLAYER, &mut member.ids));
                    member.shown.push(Shown::Status(status));
                    burn.status = Some(status);
                }
            }
            _ => {}
        }
        if !frames.is_empty() { self.members[victim].send(("burn-status", frames), &self.log); }
    }

    /// Aegis's shot damages every enemy within its radius of the shooter, the dome included, unless a wall is between.
    fn area_weapons(&mut self) {
        let opened = self.opened_checkpoints();
        for source in 0..self.members.len() {
            let member = &mut self.members[source].member;
            let Some(gameplay) = member.gameplay.as_mut() else { continue; };
            let Some(area) = gameplay.player.abilities.take_area_shot() else { continue; };
            if !gameplay.player.alive() { continue; }
            let Some((_, weapon)) = gameplay.player.inventory.skill_items().map(|items| items[0]) else { continue; };
            let origin = above(gameplay.player.position.position, BODY_HEIGHT);
            let facing = gameplay.player.position.angle;
            let is_bot = member.brain.is_some();
            let team = member.team;
            let collision = member.match_plan().and_then(|plan| collision::for_map(member.build, plan.map, opened));
            let collision = collision.as_ref();
            let victims: Vec<_> = self.members.iter().enumerate().filter_map(|(index, seat)| {
                if index == source || team.is_none() || seat.member.team.is_none() || seat.member.team == team { return None; }
                let player = &seat.member.gameplay.as_ref()?.player;
                let impact = above(player.position.position, BODY_HEIGHT);
                if !player.alive() || distance(origin, impact) > area.radius
                    || collision.is_some_and(|map| map.blocked(origin, impact, Query::Shot))
                    || self.segment_defense_hit(team, None, origin, impact).is_some() { return None; }
                if is_bot {
                    let dx = impact[0] - origin[0];
                    let dz = impact[2] - origin[2];
                    let flat = dx.hypot(dz);
                    if flat > 0.25 && (dx * facing.sin() + dz * facing.cos()) / flat < 55_f32.to_radians().cos() {
                        return None;
                    }
                }
                Some((index, impact))
            }).collect();
            for (victim, impact) in victims {
                self.damage_player(source, victim, weapon, PlayerHit { origin, impact, part: TargetPart::Body,
                    amount: area.damage, rewind: 0, melee: false, hard_headed: false });
            }
        }
    }

    fn flames(&mut self) {
        let opened = self.opened_checkpoints();
        use super::skills::fire::{Burning, in_cone};
        for victim in 0..self.members.len() {
            let member = &mut self.members[victim].member;
            let now = member.server_clock();
            let Some(gameplay) = member.gameplay.as_mut() else { continue; };
            if let Some(mut burn) = gameplay.burning.filter(|burn| !gameplay.player.alive()
                || burn.incarnation != gameplay.player.incarnation || now >= burn.until) {
                gameplay.burning = None;
                self.burn_status(victim, &mut burn, false);
            }
        }
        for source in 0..self.members.len() {
            let member = &mut self.members[source].member;
            let now = member.server_clock();
            let Some(gameplay) = member.gameplay.as_mut() else { continue; };
            if !gameplay.player.alive() { continue; }
            let Some((flame, direction)) = gameplay.player.abilities.take_flame(now) else { continue; };
            let origin = above(gameplay.player.position.position, EYE_HEIGHT);
            let Some((_, weapon)) = gameplay.player.inventory.skill_items().map(|items| items[0]) else { continue; };
            let (team, conn) = (member.team, member.conn());
            let collision = member.match_plan().and_then(|plan| collision::for_map(member.build, plan.map, opened));
            let collision = collision.as_ref();
            let victims: Vec<_> = self.members.iter().enumerate().filter_map(|(index, seat)| {
                if index == source || team.is_none() || seat.member.team.is_none() || seat.member.team == team { return None; }
                let player = &seat.member.gameplay.as_ref()?.player;
                let impact = above(player.position.position, BODY_HEIGHT);
                (player.alive() && in_cone(origin, direction, impact, flame.radius as f32, flame.angle_degrees as f32)
                    && collision.is_none_or(|map| !map.blocked(origin, impact, Query::Shot))
                    && self.segment_defense_hit(team, None, origin, impact).is_none())
                    .then_some((index, impact))
            }).collect();
            for (victim, impact) in victims {
                self.damage_player(source, victim, weapon, PlayerHit { origin, impact, part: TargetPart::Body,
                    amount: flame.damage as f32, rewind: 0, melee: false, hard_headed: false });
                let member = &mut self.members[victim].member;
                let now = member.server_clock();
                let gameplay = member.gameplay.as_mut().expect("a flame victim plays");
                if !gameplay.player.alive() { continue; }
                match &mut gameplay.burning {
                    Some(burn) if burn.incarnation == gameplay.player.incarnation => {
                        burn.weapon = weapon;
                        burn.death_weapon = weapon;
                        burn.damage = flame.burn_damage;
                        burn.refresh(conn, origin, now, flame.burn_ms);
                    }
                    _ => gameplay.burning = Some(Burning { incendiary: false, source: conn, weapon, death_weapon: weapon, incarnation: gameplay.player.incarnation,
                        origin, until: now + flame.burn_ms, next_tick: now + flame.burn_tick_ms,
                        damage: flame.burn_damage, tick_ms: flame.burn_tick_ms, status: None }),
                }
            }
        }
        for source in 0..self.members.len() {
            let member = &mut self.members[source].member;
            let now = member.server_clock();
            let (conn, team, build) = (member.conn(), member.team, member.build);
            let Some(gameplay) = member.gameplay.as_mut() else { continue; };
            let firebombs = gameplay.player.abilities.take_firebombs(now);
            let collision = member.match_plan().and_then(|plan| collision::for_map(member.build, plan.map, opened));
            let collision = collision.as_ref();
            for (grenade, blast) in firebombs {
                let fire = grenade.firebomb.expect("a Firebomb");
                let explosion = build.blasts[&grenade.weapon()];
                let origin = above(grenade.position(), 0.1);
                let patches = super::skills::fire::firebomb_patches(origin);
                let victims: Vec<_> = self.members.iter().enumerate().filter_map(|(index, seat)| {
                    if index == source || team.is_none() || seat.member.team.is_none() || seat.member.team == team { return None; }
                    let player = &seat.member.gameplay.as_ref()?.player;
                    let at = player.position.position;
                    if !player.alive()
                        || collision.is_some_and(|map| map.blocked(origin, above(at, BODY_HEIGHT), Query::Shot))
                        || self.segment_defense_hit(team, None, origin, above(at, BODY_HEIGHT)).is_some() { return None; }
                    let nearest = [at[0], origin[1].clamp(at[1], at[1] + SOLDIER_HEIGHT), at[2]];
                    let damage = if blast { explosion.damage((distance(origin, nearest) - SOLDIER_RADIUS).max(0.)) } else { 0. };
                    let burning = patches.iter().any(|&patch| distance(patch, at) <= fire.patch_radius);
                    (damage > 0. || burning).then_some((index, at, damage, burning))
                }).collect();
                if blast && self.instances.netcode_debug {
                    self.log.event("netcode-firebomb", json!({
                        "instance": self.id, "conn": conn, "origin": origin, "targets": victims.len(),
                    }));
                }
                for (victim, impact, amount, burning) in victims {
                    if amount > 0. {
                        self.damage_player(source, victim, grenade.weapon(), PlayerHit { origin, impact,
                            part: TargetPart::Body, amount, rewind: 0, melee: false, hard_headed: false });
                    }
                    if burning {
                        let member = &mut self.members[victim].member;
                        let now = member.server_clock();
                        let gameplay = member.gameplay.as_mut().expect("a fire victim plays");
                        if !gameplay.player.alive() { continue; }
                        match &mut gameplay.burning {
                            Some(burn) if burn.incarnation == gameplay.player.incarnation => {
                                burn.weapon = grenade.weapon();
                                burn.death_weapon = grenade.weapon();
                                burn.damage = fire.patch_damage;
                                burn.refresh(conn, origin, now, fire.burn_ms);
                                if blast {
                                    burn.next_tick = burn.next_tick.min(now);
                                }
                            }
                            _ => gameplay.burning = Some(Burning { incendiary: false, source: conn, weapon: grenade.weapon(), death_weapon: grenade.weapon(), incarnation: gameplay.player.incarnation,
                                origin, until: now + fire.burn_ms, next_tick: now,
                                damage: fire.patch_damage, tick_ms: fire.tick_ms, status: None }),
                        }
                    }
                }
            }
        }
        let patches: Vec<_> = self.members.iter_mut().flat_map(|seat| {
            let now = seat.member.server_clock();
            let Some(gameplay) = seat.member.gameplay.as_mut() else { return Vec::new(); };
            gameplay.fire_patches.retain(|patch| now < patch.until);
            gameplay.fire_patches.iter_mut().filter_map(|patch| {
                if now < patch.next_tick { return None; }
                patch.next_tick = now + patch.tick_ms;
                Some(*patch)
            }).collect()
        }).collect();
        for patch in patches {
            let Some(source) = self.index_of(patch.source) else { continue; };
            let team = self.members[source].member.team;
            for victim in 0..self.members.len() {
                let member = &mut self.members[victim].member;
                let now = member.server_clock();
                if victim == source || team.is_none() || member.team.is_none() || member.team == team { continue; }
                let Some(gameplay) = member.gameplay.as_mut() else { continue; };
                let player = &gameplay.player;
                if !player.alive() || distance(patch.position, player.position.position) > patch.radius { continue; }
                let next_tick = gameplay.burning.filter(|burn| burn.incarnation == player.incarnation)
                    .map_or(now + patch.tick_ms, |burn| burn.next_tick);
                gameplay.burning = Some(Burning { incendiary: false, source: patch.source, weapon: patch.weapon, death_weapon: patch.weapon, incarnation: player.incarnation,
                    origin: patch.position, until: now + patch.burn_ms, next_tick, damage: patch.damage, tick_ms: patch.tick_ms,
                    status: gameplay.burning.and_then(|burn| burn.status) });
            }
        }
        for victim in 0..self.members.len() {
            let member = &mut self.members[victim].member;
            let now = member.server_clock();
            let Some(gameplay) = member.gameplay.as_mut() else { continue; };
            let Some(mut burn) = gameplay.burning.take() else { continue; };
            let active = gameplay.player.alive() && gameplay.player.incarnation == burn.incarnation && now < burn.until;
            let impact = above(gameplay.player.position.position, BODY_HEIGHT);
            let source = self.index_of(burn.source);
            self.burn_status(victim, &mut burn, active && source.is_some());
            let Some(source) = source.filter(|_| active) else { continue; };
            let due = now >= burn.next_tick;
            if due { burn.next_tick += burn.tick_ms; }
            self.members[victim].member.gameplay.as_mut().expect("a burn victim plays").burning = Some(burn);
            if due {
                let member = &self.members[victim].member;
                let mitigation = member.gameplay.as_ref().filter(|_| !burn.incendiary).and_then(|gameplay| gameplay.player.applied)
                    .and_then(|applied| member.build.faction_burn_mitigation.get(&applied.faction)).copied().unwrap_or(0.);
                self.damage_player_kind(source, victim, burn.weapon, PlayerHit { origin: burn.origin, impact,
                    part: TargetPart::Body, amount: burn.damage as f32 * (1. - mitigation), rewind: 0, melee: false, hard_headed: false },
                    DamageKind::Burn { death_weapon: burn.death_weapon });
            }
        }
    }

    fn resolve_member_shock_wires(&mut self, owner: usize) {
        let opened = self.opened_checkpoints();
        let member = &mut self.members[owner].member;
        let map = member.match_plan().map(|plan| plan.map);
        let Some(gameplay) = member.gameplay.as_mut() else { return; };
        if !gameplay.player.abilities.has_pending_shock_wire_raycasts() { return; }
        let collision = map.and_then(|map| collision::for_map(member.build, map, opened));
        let collision = collision.as_ref();
        let floor = match map {
            Some(map) => super::navigation::for_map(member.build, map),
            None => super::navigation::for_practice(member.build),
        };
        let frames = gameplay.player.abilities.resolve_shock_wires(member.build, collision, floor, &member.ids);
        if !frames.is_empty() {
            self.members[owner].send(("shock-wire-raycast", frames), &self.log);
        }
    }

    fn resolve_shock_wires(&mut self) {
        for owner in 0..self.members.len() {
            self.resolve_member_shock_wires(owner);
        }
    }

    pub(super) fn damage_shock_wire_by(&mut self, attacker: usize, owner: usize, object: Id, amount: f32, weapon: Id) {
        let (destroyed, score, health, frames) = {
            let member = &mut self.members[owner].member;
            let now = member.server_clock();
            let Some(gameplay) = member.gameplay.as_mut() else { return; };
            let wire = gameplay.player.abilities.active_shock_wires().iter().find(|w| w.object == object).map(|w| (w.config.destroyed_score, w.health));
            let (destroyed, frames) = gameplay.player.abilities.damage_shock_wire(member.build, object, amount, &member.ids, now);
            (destroyed, wire.map(|(score, _)| score), wire.map_or(0., |(_, health)| health), frames)
        };
        self.count_device_damage(attacker, weapon, health.min(amount));
        if !frames.is_empty() { self.members[owner].send(("shock-wire-damaged", frames), &self.log); }
        self.show(owner);
        if destroyed {
            if let Some(score) = score {
                let owner_conn = self.members[owner].member.conn();
                let target = if owner == attacker { Some(object) } else {
                    self.members[attacker].member.remotes.get(&owner_conn).and_then(|r| r.as_ref()?.shock_wire_entity(object))
                };
                self.credit_score_event(attacker, score_feedback::Kind::Destroyed(score),
                    Some(super::abilities::ChargeEvent::SkillDestroyed), target, None, "shock-wire-destroyed");
            }
            self.shock_wires();
        }
    }

    fn shock_wires(&mut self) {
        let opened = self.opened_checkpoints();
        use super::{abilities::ShockVictim, events::{self, TalentRuleState}};
        struct ActiveWire {
            owner: usize,
            owner_conn: usize,
            team: Option<team::Team>,
            wire: super::skills::WireObject,
        }
        let wires: Vec<ActiveWire> = self.members.iter().enumerate().flat_map(|(owner, seat)| {
            let Some(gameplay) = &seat.member.gameplay else { return Vec::new(); };
            let (owner_conn, team) = (seat.member.conn(), seat.member.team);
            gameplay.player.abilities.active_shock_wires().iter().copied()
                .map(move |wire| ActiveWire { owner, owner_conn, team, wire })
                .collect()
        }).collect();
        let mut shocks: Vec<(usize, usize, Id, [f32; 3], [f32; 3], f32)> = Vec::new();
        for (victim, seat) in self.members.iter_mut().enumerate() {
            let member = &mut seat.member;
            let (team, now, build) = (member.team, member.server_clock(), member.build);
            let collision = member.match_plan().and_then(|plan| collision::for_map(build, plan.map, opened));
            let collision = collision.as_ref();
            let Some(gameplay) = member.gameplay.as_mut() else { continue; };
            let player = &mut gameplay.player;
            let pos = player.position.position;
            let hit_wire = if !player.alive() { None } else {
                let in_range = |entry: &&ActiveWire| {
                    entry.owner != victim && entry.wire.covers(pos)
                        && collision.is_none_or(|map| !map.blocked(above(entry.wire.position, 0.25), above(pos, BODY_HEIGHT), Query::Sight))
                };
                let is_hostile = |entry: &&ActiveWire| {
                    entry.wire.config.affects_allies || (team.is_some() && entry.team.is_some() && entry.team != team)
                };
                let is_friendly = |entry: &&ActiveWire| {
                    !is_hostile(entry) && team.is_some() && entry.team == team
                };
                wires.iter().find(|entry| in_range(entry) && is_hostile(entry)).map(|e| (e, true))
                    .or_else(|| wires.iter().find(|entry| in_range(entry) && is_friendly(entry)).map(|e| (e, false)))
            };
            let shock_effect_args = |shocked: bool| vec![
                super::skills::Argument { type_name: "bool".to_owned(), text: "false".to_owned() },
                super::skills::Argument { type_name: "bool".to_owned(), text: if shocked { "true" } else { "false" }.to_owned() },
                super::skills::Argument { type_name: "bool".to_owned(), text: if shocked { "true" } else { "false" }.to_owned() },
            ];
            let start_shock_effect = |build: &crate::build::Build, inventory: &mut super::inventory::Inventory, ids: &mut crate::wire::IdTable, effect_script: Id, shocked: bool, frames: &mut Vec<u8>| -> Option<Id> {
                if effect_script == Id::NULL { return None; }
                let graph = inventory.instance();
                frames.extend(events::announce(build, ids, &[effect_script, graph]));
                frames.extend(super::skills::StartRequest {
                    actor: LOCAL_PLAYER,
                    scripts: [effect_script, Id::NULL, Id::NULL],
                    instance: graph,
                    arguments: shock_effect_args(shocked),
                    flags: 0,
                    reused_instance: false,
                }.message(ids, build));
                Some(graph)
            };
            let stop_shock_victim = |build: &crate::build::Build, ids: &crate::wire::IdTable, active: ShockVictim, frames: &mut Vec<u8>| {
                if active.shocked {
                    frames.extend(events::talent_rule(build, LOCAL_PLAYER, active.instance, active.status_action, TalentRuleState::End, ids));
                }
                if let Some(graph) = active.graph {
                    frames.extend(super::skills::stop(build, LOCAL_PLAYER, graph, ids));
                }
                if let Some(graph) = active.effect_graph {
                    frames.extend(super::skills::stop(build, LOCAL_PLAYER, graph, ids));
                }
            };
            let mut frames = Vec::new();
            match (player.abilities.shock_victim.take(), hit_wire) {
                (Some(active), None) => stop_shock_victim(build, &member.ids, active, &mut frames),
                (Some(mut active), Some((entry, shocked))) => {
                    if active.shocked != shocked || active.status_action != entry.wire.config.status_action
                        || active.effect_script != entry.wire.config.effect_script
                    {
                        stop_shock_victim(build, &member.ids, active, &mut frames);
                        let instance = player.inventory.instance();
                        if shocked {
                            frames.extend(events::announce(build, &mut member.ids, &[entry.wire.config.status_action, instance]));
                            frames.extend(events::talent_rule(build, LOCAL_PLAYER, instance, entry.wire.config.status_action,
                                TalentRuleState::Activate { remaining_ms: entry.wire.config.status_ms }, &member.ids));
                        }
                        let effect_graph = start_shock_effect(build, &mut player.inventory, &mut member.ids,
                            entry.wire.config.effect_script, shocked, &mut frames);
                        active = ShockVictim {
                            owner: entry.owner_conn,
                            instance,
                            status_action: entry.wire.config.status_action,
                            status_script: entry.wire.config.status_script,
                            effect_script: entry.wire.config.effect_script,
                            graph: None,
                            effect_graph,
                            shocked,
                            next_damage_at: now + entry.wire.config.tick_ms,
                        };
                        if shocked {
                            shocks.push((entry.owner, victim, entry.wire.weapon, entry.wire.position,
                                above(pos, BODY_HEIGHT), entry.wire.config.tick_damage as f32));
                        }
                    } else if shocked {
                        if active.graph.is_none() && active.status_script != Id::NULL {
                            let graph = player.inventory.instance();
                            frames.extend(events::announce(build, &mut member.ids, &[active.status_script, graph]));
                            frames.extend(super::skills::start_for_rule(build, LOCAL_PLAYER, active.status_script, graph, active.instance, &member.ids));
                            active.graph = Some(graph);
                        }
                        if now >= active.next_damage_at {
                            frames.extend(events::talent_rule(build, LOCAL_PLAYER, active.instance, active.status_action,
                                TalentRuleState::Refresh { remaining_ms: entry.wire.config.status_ms }, &member.ids));
                            active.next_damage_at = now + entry.wire.config.tick_ms;
                            shocks.push((entry.owner, victim, entry.wire.weapon, entry.wire.position,
                                above(pos, BODY_HEIGHT), entry.wire.config.tick_damage as f32));
                        }
                    }
                    player.abilities.shock_victim = Some(active);
                }
                (None, Some((entry, shocked))) => {
                    let instance = player.inventory.instance();
                    if shocked {
                        frames.extend(events::announce(build, &mut member.ids, &[entry.wire.config.status_action, instance]));
                        frames.extend(events::talent_rule(build, LOCAL_PLAYER, instance, entry.wire.config.status_action,
                            TalentRuleState::Activate { remaining_ms: entry.wire.config.status_ms }, &member.ids));
                        shocks.push((entry.owner, victim, entry.wire.weapon, entry.wire.position,
                            above(pos, BODY_HEIGHT), entry.wire.config.tick_damage as f32));
                    }
                    let effect_graph = start_shock_effect(build, &mut player.inventory, &mut member.ids,
                        entry.wire.config.effect_script, shocked, &mut frames);
                    player.abilities.shock_victim = Some(ShockVictim {
                        owner: entry.owner_conn,
                        instance,
                        status_action: entry.wire.config.status_action,
                        status_script: entry.wire.config.status_script,
                        effect_script: entry.wire.config.effect_script,
                        graph: None,
                        effect_graph,
                        shocked,
                        next_damage_at: now + entry.wire.config.tick_ms,
                    });
                }
                (None, None) => {}
            }
            if !frames.is_empty() { seat.send(("shock-wire-status", frames), &self.log); }
        }
        for (source, victim, weapon, origin, impact, amount) in shocks {
            self.damage_player(source, victim, weapon, PlayerHit { origin, impact, part: TargetPart::Body, amount, rewind: 0, melee: false, hard_headed: false });
        }
    }

    fn emit_catcher_event(&mut self, catch: super::skills::ads::CatchEvent) {
        use super::skills::ads::CATCHER_NODE;
        let ads_conn = self.members[catch.ads_owner].member.conn();
        let target_conn = self.members[catch.target_owner].member.conn();
        for idx in 0..self.members.len() {
            let member = &mut self.members[idx].member;
            let (actor, ads_instance, target_owner) = if idx == catch.ads_owner {
                let Some(target) = member.remotes.get(&target_conn).and_then(|r| Some(r.as_ref()?.entity)) else { continue; };
                (LOCAL_PLAYER, catch.ads_instance, target)
            } else {
                let Some(remote_ads) = member.remotes.get(&ads_conn).and_then(|r| r.as_ref()) else { continue; };
                let Some(ads_instance) = remote_ads.deployment_instance(catch.ads_instance) else { continue; };
                let target = if idx == catch.target_owner {
                    LOCAL_PLAYER
                } else {
                    let Some(r) = member.remotes.get(&target_conn).and_then(|r| r.as_ref()) else { continue; };
                    r.entity
                };
                (remote_ads.entity, ads_instance, target)
            };
            if member.ids.index(actor).is_none() || member.ids.index(ads_instance).is_none() || member.ids.index(target_owner).is_none() {
                continue;
            }
            let frames = super::events::catcher_volume(member.build, actor, ads_instance, CATCHER_NODE,
                target_owner, catch.position, catch.throw_id, catch.projectile, &member.ids);
            if !frames.is_empty() {
                self.members[idx].send(("ads-catcher", frames), &self.log);
            }
        }
    }

    fn try_record_ads_catch(&mut self, target_team: team::Team, seg_a: [f32; 3], seg_b: [f32; 3],
        collision: Option<&Collision>) -> Option<(usize, Id, [f32; 3])> {
        use super::skills::ads::{ADS_EMITTER_HEIGHT, can_intercept};
        let (ads_owner, ads_instance, ads_now, position) = self.members.iter().enumerate().find_map(|(ads_owner, seat)| {
            let now = seat.member.server_clock();
            let deployment = seat.member.gameplay.as_ref()?.player.abilities.deployment?;
            let catcher = deployment.catcher(now)?;
            if !deployment.team(seat.member.team).is_some_and(|ads_team| ads_team != target_team) {
                return None;
            }
            let pos = can_intercept(above(deployment.position(), ADS_EMITTER_HEIGHT), catcher.radius, seg_a, seg_b, collision)?;
            Some((ads_owner, deployment.instance, now, pos))
        })?;
        let recorded = self.members[ads_owner].member.gameplay.as_mut()
            .and_then(|g| g.player.abilities.deployment.as_mut())
            .is_some_and(|d| d.record_catch(ads_now));
        recorded.then_some((ads_owner, ads_instance, position))
    }

    pub(super) fn ads_catch_segment(&mut self, target_owner: usize, seg_a: [f32; 3], seg_b: [f32; 3],
        collision: Option<&Collision>) -> bool {
        let Some(target_team) = self.members[target_owner].member.team else { return false; };
        let Some((ads_owner, ads_instance, position)) = self.try_record_ads_catch(target_team, seg_a, seg_b, collision) else {
            return false;
        };
        self.emit_catcher_event(super::skills::ads::CatchEvent {
            ads_owner, ads_instance, target_owner, position, throw_id: 0, projectile: false,
        });
        self.credit_grenade_defuse(ads_owner, target_owner);
        true
    }

    fn ads_interceptions(&mut self) {
        let opened = self.opened_checkpoints();
        use super::skills::ads::CatchEvent;
        let mut catches: Vec<CatchEvent> = Vec::new();
        for target_owner in 0..self.members.len() {
            let (target_team, now, prev_now, collision, build) = {
                let member = &self.members[target_owner].member;
                let Some(gameplay) = &member.gameplay else { continue; };
                let now = member.server_clock();
                let prev_now = gameplay.player.abilities.last_clock().min(now);
                let collision = member.match_plan().and_then(|plan| collision::for_map(member.build, plan.map, opened));
                (member.team, now, prev_now, collision, member.build)
            };
            let collision = collision.as_ref();
            let Some(target_team) = target_team else { continue; };

            let grenade_count = self.members[target_owner].member.gameplay.as_ref().map_or(0, |g| g.player.abilities.grenades.len());
            for g_idx in (0..grenade_count).rev() {
                let ((seg_a, seg_b), throw_id, projectile) = {
                    let g = &self.members[target_owner].member.gameplay.as_ref().expect("owner").player.abilities.grenades[g_idx];
                    if !g.is_catchable(now) { continue; }
                    (g.flight_segment(prev_now, now), g.grenade.throw_id(), g.flying_projectile())
                };
                if let Some((ads_owner, ads_instance, position)) = self.try_record_ads_catch(target_team, seg_a, seg_b, collision) {
                    let frames = {
                        let member = &mut self.members[target_owner].member;
                        let gameplay = member.gameplay.as_mut().expect("owner");
                        gameplay.player.abilities.intercept_grenade(build, g_idx, &member.ids)
                    };
                    if !frames.is_empty() { self.members[target_owner].send(("ads-intercepted", frames), &self.log); }
                    self.show(target_owner);
                    catches.push(CatchEvent { ads_owner, ads_instance, target_owner, position, throw_id, projectile });
                }
            }

            let flying_seg = self.members[target_owner].member.gameplay.as_ref()
                .and_then(|g| g.player.abilities.deployment.filter(|d| d.flying()))
                .map(|d| (d.flight_segment(prev_now, now), d.throw_id()));
            if let Some(((seg_a, seg_b), throw_id)) = flying_seg
                && let Some((ads_owner, ads_instance, position)) = self.try_record_ads_catch(target_team, seg_a, seg_b, collision)
            {
                let frames = {
                    let member = &mut self.members[target_owner].member;
                    let gameplay = member.gameplay.as_mut().expect("owner");
                    gameplay.player.abilities.intercept_flying_deployment(build, &mut gameplay.player.inventory, &member.ids, now)
                };
                if !frames.is_empty() { self.members[target_owner].send(("ads-intercepted", frames), &self.log); }
                self.show(target_owner);
                catches.push(CatchEvent { ads_owner, ads_instance, target_owner, position, throw_id, projectile: true });
            }
        }
        for catch in catches {
            let (ads_owner, target_owner) = (catch.ads_owner, catch.target_owner);
            self.emit_catcher_event(catch);
            self.credit_grenade_defuse(ads_owner, target_owner);
        }
    }

    /// Shows a hijacked device to its former owner as another player's: created again under the hijacker's soldier.
    fn device_views(&mut self) {
        let mut changed = false;
        for index in 0..self.members.len() {
            let expired_alert = {
                let member = &mut self.members[index].member;
                let now = member.server_clock();
                member.gameplay.as_mut().and_then(|gameplay| {
                    let (alert, until) = gameplay.player.hijack_alert?;
                    (now >= until || !gameplay.player.alive()).then(|| {
                        gameplay.player.hijack_alert = None;
                        super::skills::stop(member.build, LOCAL_PLAYER, alert, &member.ids)
                    })
                })
            };
            if let Some(frames) = expired_alert {
                self.members[index].send(("hijack-alert-stop", frames), &self.log);
            }
            let member = &self.members[index].member;
            let Some(gameplay) = member.gameplay.as_ref() else { continue };
            let now = member.server_clock();
            let Some(controller) = gameplay.player.abilities.due_view(now) else { continue };
            let Some(deployment) = gameplay.player.abilities.deployment else { continue };
            let owner = if controller == member.conn() { Some(LOCAL_PLAYER) } else {
                member.remotes.get(&controller).and_then(|remote| remote.as_ref()).map(|remote| remote.entity)
            };
            let member = &mut self.members[index].member;
            if let Some(owner) = owner.filter(|_| deployment.alive()) {
                let clock = member.gameplay.as_ref().expect("device owner").player.snapshot_clock(member.build, now);
                let mut frames = deployment.recreated(owner, clock, member.build, &member.ids);
                if let Some(hunter) = deployment.hunter() {
                    frames.extend(super::events::wait_for_source(member.build, LOCAL_PLAYER, deployment.instance, hunter.owner_change_node, &member.ids));
                }
                // The device's visuals (El Remedio's mist) come from a script that only runs on devices owned by others.
                if let Some(script) = deployment.remote_script() {
                    let instance = member.gameplay.as_mut().expect("device owner").player.inventory.instance();
                    frames.extend(super::events::announce(member.build, &mut member.ids, &[script, instance]));
                    frames.extend(super::skills::start(member.build, deployment.entity, script, instance, &member.ids));
                }
                frames.extend(team::message(member.build, deployment.entity, deployment.team(member.team), &member.ids));
                // Start `skill_player_rapidribbon_metadata_state` now that the recreated entity is alive in the owner's world,
                // unless a teammate took the device back.
                let hostile = deployment.team(member.team) != member.team;
                let player = &mut member.gameplay.as_mut().expect("device owner").player;
                let alert_instance = player.inventory.instance();
                let alert = hostile.then_some((alert_instance, now + HIJACK_ALERT_DURATION_MS));
                if let Some((previous, _)) = std::mem::replace(&mut player.hijack_alert, alert) {
                    frames.extend(super::skills::stop(member.build, LOCAL_PLAYER, previous, &member.ids));
                }
                if hostile {
                    frames.extend(super::events::announce(member.build, &mut member.ids, &[HIJACK_ALERT_SCRIPT, alert_instance]));
                    frames.extend(super::skills::StartRequest {
                        actor: LOCAL_PLAYER,
                        scripts: [HIJACK_ALERT_SCRIPT, Id::NULL, Id::NULL],
                        instance: alert_instance,
                        arguments: vec![super::skills::Argument {
                            type_name: "RShared:Entity".to_owned(),
                            text: format!("#&{}", deployment.entity.to_guid()),
                        }],
                        flags: 0,
                        reused_instance: false,
                    }.message(&member.ids, member.build));
                }
                self.log.event("hijacked-device-recreated", json!({"instance": self.id, "owner": member.conn(), "controller": controller}));
                self.members[index].send(("hijacked-device-view", frames), &self.log);
                changed = true;
            }
            self.members[index].member.gameplay.as_mut().expect("device owner").player.abilities.view_done(controller, now);
        }
        // A client adds the agents it owns to its friendly list when it creates them: send the lists again.
        if changed { self.sync_teams(); }
    }

    /// Moves every standing Spiderbot toward the player it serves.
    fn spiderbots(&mut self) {
        let opened = self.opened_checkpoints();
        for index in 0..self.members.len() {
            let member = &self.members[index].member;
            let Some(deployment) = member.gameplay.as_ref().and_then(|gameplay| gameplay.player.abilities.deployment) else { continue };
            if deployment.spiderbot().is_none() { continue; }
            // The deploy graph's owner death handler kills the bot with the player it serves.
            let controller = deployment.taken_by().map_or(member.conn(), |(by, _)| by);
            if !self.members.iter().any(|seat| seat.member.conn() == controller
                && seat.member.gameplay.as_ref().is_some_and(|gameplay| gameplay.player.alive())) {
                self.log.event("spiderbot-owner-died", json!({"instance": self.id, "owner": member.conn(), "controller": controller}));
                self.destroy_deployment(index, f32::MAX, "spiderbot-owner-died");
                continue;
            }
            if let Some(victim) = deployment.prey() {
                // The riding bot's hit box sits on its victim's head, where it can be shot off.
                let head = self.members.iter().find(|seat| seat.member.conn() == victim)
                    .and_then(|seat| seat.member.gameplay.as_ref()).map(|gameplay| above(gameplay.player.position.position, EYE_HEIGHT));
                if let Some(head) = head {
                    self.members[index].member.gameplay.as_mut().expect("bot owner").player.abilities.ride_deployment(head);
                }
                continue;
            }
            let team = deployment.taken_by().map_or(member.team, |(_, team)| team);
            // The v1 bot hunts the nearest hostile soldier it can see; otherwise it stays with its controller.
            let prey = deployment.hunter().and_then(|hunter| {
                let collision = member.match_plan().and_then(|plan| collision::for_map(member.build, plan.map, opened));
            let collision = collision.as_ref();
                let eye = above(deployment.position(), 0.3);
                self.members.iter().filter(|seat| team.is_some() && seat.member.team.is_some() && seat.member.team != team)
                    .filter(|seat| seat.member.gameplay.as_ref().is_some_and(|gameplay| gameplay.player.alive()
                        && gameplay.player.ai_can_target(member.build, seat.member.server_clock())))
                    .filter_map(|seat| seat.member.gameplay.as_ref().map(|gameplay| (seat.member.conn(), gameplay.player.position.position)))
                    .filter(|&(_, at)| distance(eye, at) <= hunter.chase_range
                        && collision.is_none_or(|map| in_sight(map, eye, above(at, BODY_HEIGHT))))
                    .min_by(|a, b| distance(eye, a.1).total_cmp(&distance(eye, b.1)))
            });
            // Within jump distance it leaps at their face; the shock follows when it lands.
            if let (Some(hunter), Some((victim, at))) = (deployment.hunter(), prey)
                && deployment.linked() && deployment.alive() && distance(deployment.position(), at) <= hunter.jump_distance {
                let member = &mut self.members[index].member;
                let target = if victim == member.conn() { Some(LOCAL_PLAYER) } else {
                    member.remotes.get(&victim).and_then(|remote| remote.as_ref()).map(|remote| remote.entity)
                };
                let Some(target) = target else { continue };
                let now = member.server_clock();
                let practice = member.gameplay.as_mut().expect("bot owner");
                let frames = practice.player.abilities.spiderbot_attack(member.build, target, victim, &mut member.ids, now);
                self.log.event("spiderbot-jump", json!({"instance": self.id, "owner": member.conn(), "victim": victim}));
                self.members[index].send(("spiderbot-attack", frames), &self.log);
                self.show(index);
                continue;
            }
            let prey = prey.map(|(_, at)| at);
            let Some(target) = prey.or_else(|| self.members.iter().filter(|seat| seat.member.conn() == controller)
                .find_map(|seat| seat.member.gameplay.as_ref().filter(|gameplay| gameplay.player.alive()).map(|gameplay| gameplay.player.position.position))) else { continue };
            let member = &mut self.members[index].member;
            let (build, now) = (member.build, member.server_clock());
            let collision = member.match_plan().and_then(|plan| collision::for_map(build, plan.map, opened));
            let collision = collision.as_ref();
            let navigation = member.match_plan().and_then(|plan| super::navigation::for_map(build, plan.map));
            let practice = member.gameplay.as_mut().expect("device owner");
            let frames = practice.player.abilities.steer_deployment(build, target, collision, navigation, now, &member.ids);
            if !frames.is_empty() {
                self.log.event("spiderbot-plan", json!({"instance": self.id, "owner": self.members[index].member.conn(), "controller": controller,
                    "position": deployment.position(), "target": target}));
                self.members[index].send(("spiderbot-motion", frames), &self.log);
            }
            self.show(index);
        }
    }

    /// Removes a member who left from the other members' views.
    /// Fills the match's places after its players' with bots, when the host enables them.
    fn add_bots(&mut self) {
        let first = &self.members[0].member;
        let (build, Some(plan)) = (first.build, first.match_plan()) else { return };
        self.fill_bots(build, plan);
        self.balance_bots();
    }

    /// Fills the slots that the matchmaker left open.
    fn fill_bots(&mut self, build: &'static crate::build::Build, plan: super::match_world::Plan) {
        let Some(difficulty) = self.instances.bots else { return };
        if !super::bots::supported(build) { return; }
        let mut roster = super::bots::Roster::default();
        self.roam = Some(super::bots::LazyRoam::start(build, plan));
        // Older proxy assignments used alternating teams.
        let humans = plan.roster_team_sizes.unwrap_or([plan.roster_size.div_ceil(2), plan.roster_size / 2]);
        for index in (0..plan.capacity).filter(|index| index / 2 >= humans[index % 2]) {
            match super::bots::member(build, plan, index, difficulty, humans[index % 2] == 0, &mut roster, self.log.clone()) {
                Ok(mut member) => {
                    self.log.event("bot-joined", json!({"instance": self.id, "conn": member.conn(), "team": member.team,
                        "name": member.admission.player.name}));
                    if let Some(flow) = &self.match_flow {
                        member.match_state(&flow.current(crate::game::time::now()));
                        if let Some(rules) = flow.round_rules() { member.enter_round(rules, member.team == Some(flow.attacker())); }
                    }
                    // Bots send nothing; their seat's queue stays unused.
                    let (outgoing, _) = channel(1);
                    self.members.push(Seat { member, outgoing, slot: self.next_slot });
                    self.next_slot += 1;
                }
                Err(error) => self.log.event("bot-failed", json!({"instance": self.id, "error": format!("{error:#}")})),
            }
        }
    }

    /// Lets the bots' strengths make up for the players' after a change of the roster.
    fn balance_bots(&mut self) {
        if self.instances.bots != Some(super::bots::Preset::Random) || !super::bots::balance(self.members.iter_mut().map(|seat| &mut seat.member)) { return; }
        let teams = [team::Team::Alpha, team::Team::Bravo].map(|team| {
            let seats = || self.members.iter().filter(move |seat| seat.member.team == Some(team));
            json!({"players": seats().filter(|seat| seat.member.brain.is_none())
                    .map(|seat| seat.member.match_plan().and_then(|plan| plan.rating)).collect::<Vec<_>>(),
                "bots": seats().filter_map(|seat| Some(format!("{:?}", seat.member.brain.as_ref()?.tier()).to_lowercase())).collect::<Vec<_>>()})
        });
        self.log.event("bots-balanced", json!({"instance": self.id, "teams": teams}));
    }

    /// Bots take the places of players who left or never finished loading, while the match runs.
    /// A player who joins later takes one of these places back (`replace_bot_for_late_join`).
    fn refill_bots(&mut self, now: Instant) {
        use super::match_info::GameModeState::*;
        let (Some(difficulty), Some(flow)) = (self.instances.bots, &self.match_flow) else { return };
        // A one-life round has no respawn that a new bot could start from.
        let snapshot = flow.current(now);
        if self.roam.is_none() || flow.elimination() || !matches!(snapshot.state, PlayerPreparation | InGame) { return; }
        let Some((build, plan)) = self.members.iter().find(|seat| seat.member.brain.is_none())
            .and_then(|seat| Some((seat.member.build, seat.member.match_plan()?))) else { return };
        let before = self.members.len();
        for team in [team::Team::Alpha, team::Team::Bravo] {
            let slots: Vec<usize> = self.members.iter().filter(|seat| seat.member.team == Some(team))
                .filter_map(|seat| Some(seat.member.match_plan()?.slot)).collect();
            let missing = (plan.capacity / 2).saturating_sub(slots.len());
            for slot in (0..plan.capacity / 2).filter(|slot| !slots.contains(slot)).take(missing) {
                let mut roster = super::bots::Roster::of(self.members.iter().map(|seat| &seat.member));
                match super::bots::member(build, plan, slot * 2 + team as usize, difficulty, false, &mut roster, self.log.clone()) {
                    Ok(mut member) => {
                        self.log.event("bot-refilled", json!({"instance": self.id, "conn": member.conn(), "team": team,
                            "name": member.admission.player.name}));
                        member.match_state(&snapshot);
                        if let Some(rules) = flow.round_rules() { member.enter_round(rules, member.team == Some(flow.attacker())); }
                        let (outgoing, _) = channel(1);
                        self.members.push(Seat { member, outgoing, slot: self.next_slot });
                        self.next_slot += 1;
                    }
                    Err(error) => self.log.event("bot-failed", json!({"instance": self.id, "error": format!("{error:#}")})),
                }
            }
        }
        if self.members.len() > before { self.balance_bots(); }
    }

    /// Keeps each ability to one player of a team, where the mode limits them: bots give way to players, and who asks
    /// for an ability to who has it.
    fn share_abilities(&mut self) {
        if !self.members.first().and_then(|seat| seat.member.match_plan()).is_some_and(|plan| plan.rules.unique_abilities) { return; }
        let mut order: Vec<_> = self.members.iter().enumerate().filter_map(|(index, Seat { member, .. })| {
            let (_, has) = member.gameplay.as_ref()?.player.chosen_ability()?;
            Some((member.brain.is_some(), !has, index))
        }).collect();
        order.sort_unstable();
        let mut taken: [Vec<Id>; 2] = Default::default();
        for (.., index) in order {
            let member = &mut self.members[index].member;
            let (Some(team), Some(gameplay)) = (member.team, member.gameplay.as_mut()) else { continue };
            let taken = &mut taken[team as usize];
            if gameplay.player.chosen_ability().is_some_and(|(ability, _)| taken.contains(&ability)) {
                gameplay.player.yield_ability(member.build, taken);
            }
            taken.extend(gameplay.player.chosen_ability().map(|(ability, _)| ability));
        }
    }

    /// Plays each bot's input of this tick as its client would send it.
    fn run_bots(&mut self) {
        let opened = self.opened_checkpoints();
        let clouds: Vec<_> = self.members.iter_mut().flat_map(|seat| {
            let (build, now) = (seat.member.build, seat.member.server_clock());
            let clouds = seat.member.gameplay.as_mut().map_or_else(Vec::new, |gameplay| gameplay.player.abilities.smoke_clouds(now));
            clouds.into_iter().map(move |(at, item, _)| (at, build.smoke_clouds[&item]))
        }).collect();
        let barriers: Vec<_> = self.members.iter().filter_map(|seat| {
            let device = seat.member.gameplay.as_ref()?.player.abilities.deployment?;
            device.blocking().then_some((device.team(seat.member.team), device))
        }).collect();
        let devices: Vec<_> = self.members.iter().filter_map(|seat| {
            let device = seat.member.gameplay.as_ref()?.player.abilities.deployment?;
            Some(super::bots::DeviceSnapshot {
                owner_conn: seat.member.conn(),
                controller_conn: device.taken_by().map_or(seat.member.conn(), |(conn, _)| conn),
                team: device.team(seat.member.team),
                instance: device.instance,
                position: device.position(),
                aim: device.shootable().then(|| device.aim_point()),
                pursuing: device.prey(),
            })
        }).collect();
        let snapshots: Vec<_> = self.members.iter().filter_map(|seat| {
            let player = &seat.member.gameplay.as_ref()?.player;
            let max_hp = player.applied.and_then(|a| seat.member.build.faction_max_health.get(&a.faction).copied()).unwrap_or(100) as f32;
            let now = seat.member.server_clock();
            Some(super::bots::Snapshot { conn: seat.member.conn(), player: seat.member.brain.is_none(), team: seat.member.team, position: player.position.position,
                heading: player.position.angle, alive: player.alive(), health_ratio: (player.health / max_hp.max(1.)).clamp(0., 2.),
                crouched: player.crouched,
                shield_part: player.abilities.shield_part(),
                aegis: player.abilities.equipped.and_then(|e| e.object()).is_some(),
                cloaked: player.abilities.is_cloaked(now),
                revealed: !player.revealed_by.is_empty() })
        }).collect();
        let mut enemy_spawn_zones = [
            self.escort.as_ref().map(|e| e.enemy_spawn_zones(team::Team::Alpha))
                .or_else(|| self.zone_control.as_ref().map(|z| z.enemy_spawn_zones(team::Team::Alpha)))
                .unwrap_or_default(),
            self.escort.as_ref().map(|e| e.enemy_spawn_zones(team::Team::Bravo))
                .or_else(|| self.zone_control.as_ref().map(|z| z.enemy_spawn_zones(team::Team::Bravo)))
                .unwrap_or_default(),
        ];
        let bodies: Vec<_> = self.escort.as_ref().and_then(|escort| escort.payload_cover()).into_iter()
            .chain(self.bomb.as_ref().map(|play| play.bomb.bodies()).into_iter().flatten()).collect();
        let spawn_barriers: Vec<_> = enemy_spawn_zones.iter().flatten().cloned().collect();
        // Closed doors and enemy spawn rooms: routes go around them and no bot steps inside.
        let closed_doors = self.escort.as_ref().map(|escort| escort.closed_door_zones(crate::game::time::now()))
            .or_else(|| self.zone_control.as_ref().map(|zones| zones.future_spawn_zones())).unwrap_or_default();
        if !closed_doors.is_empty() {
            for zones in &mut enemy_spawn_zones { zones.extend(closed_doors.iter().cloned()); }
        }
        if let Some(roam) = self.roam.as_mut() {
            let front = self.escort.is_some() || self.zone_control.is_some() || self.bomb.is_some();
            let navigation = self.members.first().and_then(|seat| seat.member.match_plan()
                .and_then(|plan| super::navigation::for_map(seat.member.build, plan.map)));
            let clock = roam.clock();
            let roam = roam.get();
            roam.observe(clock, snapshots.iter().map(|soldier| (soldier.conn, soldier.team, soldier.alive, soldier.position)));
            roam.set_leash(front.then_some(super::bots::OBJECTIVE_LEASH));
            roam.set_avoided(&enemy_spawn_zones, navigation);
        }
        let headless = self.instances.headless;
        // Attack/defend defenders move only during the countdown; InGame makes every bot active anyway.
        let preparing = self.match_flow.as_ref().is_some_and(|flow|
            flow.current(crate::game::time::now()).state == super::match_info::GameModeState::PlayerPreparation);
        let prep_defender = self.escort.as_ref().filter(|e| preparing && e.preparation_started()).map(|e| e.attacker().opponent())
            .or_else(|| self.zone_control.as_ref().filter(|z| preparing && z.preparation_started()).map(|z| z.attacker().opponent()));
        // Precompute hostile barriers per team and map collision once per tick instead of per bot.
        let hostile_barriers_by_team: [Vec<_>; 2] = [
            barriers.iter().filter(|&&(dt, _)| dt.is_some() && dt != Some(team::Team::Alpha)).map(|&(_, d)| d).collect(),
            barriers.iter().filter(|&&(dt, _)| dt.is_some() && dt != Some(team::Team::Bravo)).map(|&(_, d)| d).collect(),
        ];
        let match_collision = self.members.first().and_then(|s| s.member.match_plan().and_then(|plan| collision::for_map(s.member.build, plan.map, opened)));
        let match_collision = match_collision.as_ref();
        for index in 0..self.members.len() {
            let Some(seat) = self.members.get_mut(index) else { break };
            if seat.member.brain.is_none() { continue; }
            let team = seat.member.team;
            let prep_move = team.is_some() && team == prep_defender;
            let hostile_barriers = team.map_or(&[][..], |t| &hostile_barriers_by_team[t as usize]);
            let forbidden = team.map_or(&[][..], |t| &enemy_spawn_zones[t as usize]);
            let collision = match_collision;
            let roam = self.roam.as_mut().expect("bots roam their match").get();
            let mut timing = headless.then(sim::BotTiming::start);
            let events = seat.member.bot_input(super::bots::Scene { others: &snapshots, barriers: hostile_barriers, devices: &devices,
                forbidden_zones: forbidden, spawn_barriers: &spawn_barriers, cover: &bodies, collision, prep_move },
                |from, to, scale| {
                    let check = || {
                        super::bots::cover_crossing(&bodies, above(from, EYE_HEIGHT), above(to, BODY_HEIGHT * scale)).is_none()
                            && collision.is_none_or(|collision| in_sight_of_body(collision, &clouds, from, to, scale))
                    };
                    match &timing { Some(timing) => timing.sight(check), None => check() }
                }, roam);
            if let Some(timing) = &mut timing { timing.thought(); }
            let conn = seat.member.conn();
            for event in events { self.handle(Input::Client { conn, event }); }
            if let Some(timing) = timing { timing.handled(); }
        }
    }

    /// Lets any bot killed on the round-ending blow emit its single `DYING` locomotion record
    /// after `run_bots()` stops, so observers see the death animation instead of a standing body.
    fn flush_dying_bots(&mut self) {
        let Some(roam) = self.roam.as_mut() else { return };
        let _ = roam;
        for index in 0..self.members.len() {
            let Some(seat) = self.members.get_mut(index) else { break };
            if seat.member.brain.is_none() || seat.member.relayed_health == Some(0) { continue; }
            if !seat.member.gameplay.as_ref().is_some_and(|g| !g.player.alive()) { continue; }
            let roam = self.roam.as_mut().expect("bots roam their match").get();
            let events = seat.member.bot_input(Default::default(), |_, _, _| false, roam);
            let conn = seat.member.conn();
            for event in events { self.handle(Input::Client { conn, event }); }
        }
    }

    fn is_live(&self, now: Instant) -> bool {
        self.match_flow.as_ref().is_none_or(|flow| {
            use super::match_info::GameModeState::*;
            !matches!(flow.current(now).state, PostRoundLogic | RoundEnd | PostGamePreVictory | PostGameVictory
                | PostGamePlayerPresentation | PostGameResults | PostGameCleanUp)
        })
    }

    /// Emits a 1-second netcode telemetry snapshot per human player in non-menu worlds.
    fn log_netcode_window(&mut self) {
        let log = &self.log;
        let instance_id = self.id;
        for seat in &mut self.members {
            let member = &mut seat.member;
            if member.brain.is_some() || member.world.kind == WorldKind::Menu { continue; }
            let (input_batches, relayed_batches, max_gap_ms, max_seq_gap) = member.netcode.take_window();
            let clock = member.server_clock();
            let (jitter, pos, trail_samples, trail_span_ms) = member.gameplay.as_ref().map_or((0, [0.; 3], 0, 0), |g| {
                (g.player.arrivals.jitter(), g.player.position.position, g.player.trail.len(), g.player.trail.span_ms(clock))
            });
            log.event("netcode-sample", json!({
                "instance": instance_id, "conn": member.conn(), "name": member.admission.player.name,
                "rttMs": member.latency.rtt(), "jitterMs": jitter,
                "inputBatches": input_batches, "relayedBatches": relayed_batches,
                "maxGapMs": max_gap_ms, "maxSeqGap": max_seq_gap,
                "pos": pos, "trailSamples": trail_samples, "trailSpanMs": trail_span_ms,
            }));
        }
    }

    /// Evicts one bot (preferring a dead or lowest-scoring bot on `team`) when a real player takes its place.
    /// Players of the starting roster join after the bots too, but their seats were left open.
    fn replace_bot_for_late_join(&mut self, joined_conn: usize, team: Option<team::Team>, capacity: usize) {
        if self.members.iter().filter(|seat| seat.member.team == team).count() <= capacity / 2 { return; }
        let pick = |same_team: bool| -> Option<usize> {
            self.members.iter().enumerate()
                .filter(|(_, seat)| seat.member.brain.is_some() && (!same_team || seat.member.team == team))
                .min_by_key(|(_, seat)| {
                    let alive = seat.member.gameplay.as_ref().is_some_and(|g| g.player.alive());
                    (alive, seat.member.stats.score)
                })
                .map(|(index, _)| index)
        };
        let bot_index = pick(true).or_else(|| (self.members.len() > capacity).then(|| pick(false)).flatten());
        let Some(bot_index) = bot_index else { return };
        let removed = self.members.remove(bot_index);
        let bot_conn = removed.member.conn();
        self.log.event("bot-replaced", json!({
            "instance": self.id, "bot": bot_conn, "botName": removed.member.admission.player.name,
            "player": joined_conn, "team": team,
        }));
        self.forget_member(bot_conn, None, false);
    }

    /// `departed`: the team and feet of a member who left alive.
    fn forget(&mut self, conn: usize, departed: Option<(team::Team, [f32; 3])>) {
        self.forget_member(conn, departed, true);
        self.balance_bots();
    }

    fn forget_member(&mut self, conn: usize, departed: Option<(team::Team, [f32; 3])>, count_departure: bool) {
        if count_departure && let Some(flow) = &mut self.match_flow { flow.depart(); }
        if let Some((_, feet)) = departed { self.lose_detonator(conn, feet); }
        if self.hot_shot.is_some() {
            match departed {
                Some((team, feet)) if self.match_flow.as_ref().is_some_and(|flow| flow.in_game()) => {
                    self.drop_bounties(conn, Some(team), None, feet);
                }
                _ => {
                    let (soldiers, scores) = (self.living_soldiers(), self.match_flow.as_ref().map_or([0; 2], |flow| flow.scores()));
                    let hot_shot = self.hot_shot.as_mut().expect("a Hot Shot match");
                    let left = hot_shot.left(crate::game::time::now(), conn, &soldiers, scores);
                    self.hot_shot_changed(left.defeated.then_some(conn), left.update);
                }
            }
        }
        let log = &self.log;
        for seat in &mut self.members {
            if let Some(Some(remote)) = seat.member.remotes.remove(&conn) {
                let Member { sensor, build, ids, gameplay, .. } = &mut seat.member;
                sensor.targets.remove(&remote.entity);
                let mut frames = if sensor.hear(remote.entity, false) {
                    super::events::enemy_audible(build, remote.entity, false, ids)
                } else { Vec::new() };
                if let Some(gameplay) = gameplay.as_mut() {
                    let mut cleared = Vec::new();
                    gameplay.player.revealed_by.retain(|&(group, revealer)| {
                        if revealer == conn { cleared.push(group); false } else { true }
                    });
                    for group in cleared {
                        frames.extend(super::events::announce(build, ids, &[group]));
                        frames.extend(super::skills::pulse_state(build, LOCAL_PLAYER, group, remote.entity, None, 1, ids));
                    }
                }
                frames.extend(remote.remove(build, ids));
                seat.send_about("remote-player-left", frames, Note::Resets, remote.entity, log);
            }
        }
        self.sync_teams();
        self.sync_match_roster(false);
    }

}

/// How often clients are sent the other players' party records: a party can form during the match, and the client
/// builds a new record whenever its party changes.
const PARTY_RECORD_INTERVAL_MS: u64 = 3_000;

/// What the checks of a player's match refused or flagged, if anything.
fn anticheat_report(member: &Member) -> Option<crate::backend::AntiCheatReport> {
    let gameplay = member.gameplay.as_ref()?;
    let flags = gameplay.conduct.flags();
    if gameplay.rejected_shots == 0 && gameplay.implausible_moves == 0 && gameplay.rejected_hits.is_empty() && flags.is_empty() { return None; }
    Some(crate::backend::AntiCheatReport {
        match_id: member.match_plan().map(|plan| plan.id.to_guid()).unwrap_or_default(),
        username: member.admission.player.name.clone(),
        shots_over_cadence: gameplay.rejected_shots,
        implausible_moves: gameplay.implausible_moves,
        rejected_hits: gameplay.rejected_hits.iter().map(|(&reason, &count)| (reason.to_owned(), count)).collect(),
        kills: member.stats.kills,
        deaths: member.stats.deaths,
        recording_seconds: gameplay.flagged_at.unwrap_or_else(|| member.playtime().0),
        flags,
    })
}

/// Logs how a player who leaves a match fired and moved in it.
fn log_conduct(member: &mut Member, log: &EventLog) {
    let (conn, player) = (member.conn(), member.admission.player.name.clone());
    let Some(plan) = member.match_plan().filter(|_| member.brain.is_none()) else { return };
    let Some(gameplay) = member.gameplay.as_mut() else { return };
    log.event("player-conduct", json!({"conn": conn, "player": player, "match": plan.id.to_guid(),
        "flags": gameplay.conduct.flags(), "conduct": gameplay.conduct.summary()}));
}

/// The agent of connection `conn` in `member`'s ID table: its own player or a created remote.
/// A member's team and feet when they leave a match alive.
fn departure(member: &Member) -> Option<(team::Team, [f32; 3])> {
    let player = &member.gameplay.as_ref()?.player;
    Some((member.team?, player.position.position)).filter(|_| player.alive())
}

/// The Hot Shot's status lasts until the role ends, which outlasts any match.
const HOT_SHOT_STATUS_MS: u64 = 3_600_000;
/// How far a dropped bounty falls to the ground.
const BOUNTY_FALL: f32 = 40.;

fn agent_in_view(member: &Member, conn: usize) -> Option<Id> {
    if conn == member.conn() { return Some(LOCAL_PLAYER); }
    member.remotes.get(&conn).and_then(Option::as_ref).map(|remote| remote.entity)
}

fn escort_spawn(escort: &super::escort::Escort, plan: super::match_world::Plan, team: team::Team) -> crate::content::Spawn {
    if escort.phase() == 0 {
        return plan.round_spawn(team == escort.attacker(), plan.slot);
    }
    let sector = &plan.respawns[escort.respawn_sector(team)];
    sector[random_index(sector.len())]
}

fn random_index(len: usize) -> usize {
    use ring::rand::SecureRandom;
    let mut bytes = [0; 4];
    ring::rand::SystemRandom::new().fill(&mut bytes).expect("the system random source");
    u32::from_le_bytes(bytes) as usize % len
}

fn counterpart(id: Id, seat: &Seat, remote: &Remote, sender_items: &Inventory, deployments: &[DeploymentView]) -> Option<Id> {
    remote_player::counterpart(id, remote.entity, sender_items, &remote.inventory, |id|
        if let Some(deployment) = deployments.iter().find(|deployment| deployment.sender_entity == id) {
            if deployment.owner == seat.member.conn() { Some(deployment.owner_entity) } else {
                seat.member.remotes.get(&deployment.owner)?.as_ref()?.deployment_entity(deployment.instance)
            }
        } else if id.low == FIRST_REMOTE + seat.slot {
            Some(LOCAL_PLAYER)
        } else {
            seat.member.remotes.values().flatten().any(|remote| remote.entity == id).then_some(id)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::PlayerData;
    use crate::game::practice::Settings;
    use crate::game::world::World;
    use crate::tickets::Admission;

    fn match_member(conn: usize, plan: super::super::match_world::Plan, log: &EventLog) -> Member {
        let build = crate::build::season3();
        let world = World { kind: WorldKind::Match, map: plan.map.world };
        let mut admission = Admission::new(&[0; 32], &build.app_build_id, "test");
        admission.player.profile = format!("00000000-0000-0000-0000-{conn:012x}");
        Member::new(build, world, IdTable::default(), admission, log.clone(), conn, Settings::default(),
            crate::backend::PlayerData::default(), Vec::new()).with_match(plan)
    }

    #[tokio::test]
    async fn a_late_player_chooses_a_kit_before_spawning_into_the_running_match() {
        use super::super::{match_info::GameModeState, match_world};
        use crate::wire::{FrameReader, Message, Reader};
        for build in [crate::build::season2()] {
            let log = log(&format!("late-match-ready-{}", build.name));
            let plan = match_world::test_plan(build, 1, 0, 0, 2);
            let mut member = match_member(1, plan, &log); member.build = build;
            member.bootstrap().unwrap();
            let (outgoing, mut queue) = channel(64);
            let now = crate::game::time::now();
            let mut flow = match_world::Flow::new(plan, now - Duration::from_secs(56));
            flow.tick(now - Duration::from_secs(56), 2);
            assert_eq!(flow.tick(now, 2).last().unwrap().state, GameModeState::InGame);
            let mut instance = instance(WorldKind::Match, Some(flow), vec![Seat { member, outgoing, slot: 0 }], &log);
            let frame = crate::wire::message(build.events.client_player_ready, &[]);
            instance.handle(Input::Client { conn: 1, event: ClientEvent { stream_type: 2,
                message: Message::parse(&frame).unwrap(), frame } });
            let mut frames = FrameReader::default();
            while let Ok((_, bytes)) = queue.try_recv() { frames.push(&bytes); }
            let states: Vec<_> = std::iter::from_fn(|| frames.next_frame().unwrap())
                .map(|frame| Message::parse(&frame).unwrap()).filter(|m| m.opcode == build.events.game_mode_state)
                .map(|m| Reader::new(&m.body).int().unwrap()).collect();
            assert_eq!(states, [GameModeState::FactionAndLoadoutSelection as i32], "only the selection state opens the faction screen");

            let current = instance.match_flow.as_ref().unwrap().current(now);
            let member = &mut instance.members[0].member;
            let state = |frames: &[u8]| {
                let mut reader = FrameReader::default();
                reader.push(frames);
                let message = Message::parse(&reader.next_frame().unwrap().unwrap()).unwrap();
                assert_eq!(message.opcode, build.events.game_mode_state);
                Reader::new(&message.body).int().unwrap()
            };
            assert!(member.join_match(&current).is_none(), "the client gets time to answer");
            member.join_selection = Some(super::super::JoinSelection::Opening { resend: 0 });
            assert_eq!(state(&member.join_match(&current).unwrap().1), GameModeState::FactionAndLoadoutSelection as i32);

            // The client reports its default loadout as the screen opens; the match's clock replaces the selection's.
            let choose = |member: &mut Member| {
                member.gameplay.as_mut().unwrap().on_loadout(build, crate::game::loadout::LoadoutId::Custom(0), &mut member.ids).unwrap();
                member.confirm_join_selection();
            };
            choose(member);
            assert_eq!(state(&member.join_match(&current).unwrap().1), GameModeState::InGame as i32);
            assert!(member.join_match(&current).is_none());
            let gameplay = member.gameplay.as_mut().unwrap();
            assert!(gameplay.match_started && gameplay.waiting_for_round() && !gameplay.player.alive(), "nobody meets a player who is choosing");
            let look = &crate::content::get().bots.allies.profiles[0];
            gameplay.player.choose_kit(look.faction, crate::content::get().faction(look.faction).unwrap().abilities[0], look.character);
            // The client's confirmation in a running match: the operation for the next respawn.
            let mut body = crate::wire::Writer::default();
            body.int(3); body.raw_id(Id::NULL); body.int(1); body.int(0);
            body.raw_id(Id::NULL); body.raw_id(Id::NULL); body.boolean(true); body.int(crate::game::loadout::STANDARD);
            let frame = body.into_message(build.events.profile_operation);
            member.handle(&ClientEvent { stream_type: 3, message: Message::parse(&frame).unwrap(), frame }, 2000);
            assert!(member.join_selection.is_none());
            let gameplay = member.gameplay.as_ref().unwrap();
            assert!(!gameplay.waiting_for_round() && gameplay.player.alive());
            assert_eq!(gameplay.player.loadout, Some(crate::game::loadout::LoadoutId::Custom(1)), "the first spawn already has it");
        }
    }

    #[tokio::test]
    async fn a_client_joins_in_progress_by_itself_and_everyone_hears_of_it_after_the_spawn() {
        use super::super::{match_info::GameModeState, match_world};
        use crate::wire::{FrameReader, Message, Reader};
        let build = crate::build::season3();
        let opcode = build.events.join_in_progress.expect("S3 joins in progress");
        let log = log("join-in-progress");
        let plan = match_world::test_plan(build, 1, 0, 0, 2);
        let now = crate::game::time::now();
        let mut flow = match_world::Flow::new(plan, now - Duration::from_secs(56));
        flow.tick(now - Duration::from_secs(56), 2);
        assert_eq!(flow.tick(now, 2).last().unwrap().state, GameModeState::InGame);
        let resident = match_member(2, match_world::test_plan(build, 1, 1, 0, 2), &log);
        let mut instance = instance(WorldKind::Match, Some(flow), vec![Seat { member: resident, outgoing: channel(256).0, slot: 1 }], &log);

        let mut member = match_member(1, plan, &log);
        instance.prepare_join(&mut member);
        assert!(member.join_selection == Some(super::super::JoinSelection::Native), "WorldInfo names the pending join");
        member.bootstrap().unwrap();
        let (outgoing, mut queue) = channel(256);
        instance.members.insert(0, Seat { member, outgoing, slot: 0 });
        let client = |opcode, body: crate::wire::Writer| {
            let frame = body.into_message(opcode);
            Input::Client { conn: 1, event: ClientEvent { stream_type: 3, message: Message::parse(&frame).unwrap(), frame } }
        };
        let mut received = || {
            let mut frames = FrameReader::default();
            while let Ok((_, bytes)) = queue.try_recv() { frames.push(&bytes); }
            std::iter::from_fn(|| frames.next_frame().unwrap()).map(|frame| Message::parse(&frame).unwrap()).collect::<Vec<_>>()
        };
        instance.handle(client(build.events.client_player_ready, crate::wire::Writer::default()));
        let frames = received();
        let states: Vec<_> = frames.iter().filter(|m| m.opcode == build.events.game_mode_state)
            .map(|m| Reader::new(&m.body).int().unwrap()).collect();
        assert_eq!(states, [GameModeState::InGame as i32], "the client sees the match as it is");
        assert!(frames.iter().all(|m| m.opcode != opcode), "WorldInfo already said it");
        let at = |opcode| frames.iter().position(|m| m.opcode == opcode).unwrap();
        assert!(at(build.events.agent_actions) < at(build.events.game_mode_state), "someone can speak as the match state arrives");
        assert!(frames.iter().any(|m| Some(m.opcode) == build.events.prestream_spawn), "the client loads the spawn area first");
        assert!(instance.members[0].member.gameplay.as_ref().unwrap().waiting_for_round());

        // The kit screen: the character, then the confirmation and the loadout, in either order.
        let look = &crate::content::get().bots.allies.profiles[0];
        let gameplay = instance.members[0].member.gameplay.as_mut().unwrap();
        gameplay.player.choose_kit(look.faction, crate::content::get().faction(look.faction).unwrap().abilities[0], look.character);
        let mut ready = crate::wire::Writer::default();
        ready.int(1); ready.boolean(false); ready.raw_id(Id::NULL);
        instance.handle(client(opcode, ready));
        assert!(!instance.members[0].member.gameplay.as_ref().unwrap().waiting_for_round());
        let mut body = crate::wire::Writer::default();
        body.int(3); body.raw_id(Id::NULL); body.int(1); body.int(0);
        body.raw_id(Id::NULL); body.raw_id(Id::NULL); body.boolean(true); body.int(crate::game::loadout::STANDARD);
        instance.handle(client(build.events.profile_operation, body));
        assert_eq!(instance.members[0].member.gameplay.as_ref().unwrap().player.loadout,
            Some(crate::game::loadout::LoadoutId::Custom(1)), "the first spawn already has it");
        instance.announce_joins();
        assert!(received().iter().all(|m| m.opcode != opcode), "not before the player spawned");

        instance.members[0].member.gameplay.as_mut().unwrap().complete_initial_spawn();
        instance.announce_joins();
        instance.announce_joins();
        let joined: Vec<_> = received().into_iter().filter(|m| m.opcode == opcode).collect();
        assert_eq!(joined.len(), 1, "once");
        let mut r = Reader::new(&joined[0].body);
        assert_eq!((r.int().unwrap(), r.boolean().unwrap()), (2, false));
    }

    #[tokio::test]
    async fn an_escort_checkpoint_with_bots_notifies_only_players() {
        use super::super::{escort::Escort, match_info::GameModeState, match_world};
        use crate::wire::{FrameReader, Message, Reader};

        let build = crate::build::season3();
        let plan = match_world::Plan::admit(build, Id { low: 0, high: 9 }, match_world::Placement { party: false, searched: true, rating: None,
            id: "00000000-0000-0000-0000-000000000009".into(), map: "esperanza".into(),
            mode: "escort".into(), playlist: None, capacity: 4, roster_size: 1, roster_team_sizes: None, team: 0, slot: 0,
        }).unwrap();
        let log = log("escort-checkpoint-bots");
        let mut member = match_member(1, plan, &log);
        member.bootstrap().unwrap();
        let (outgoing, mut queue) = channel(4096);
        let now = crate::game::time::now();
        let start = now - Duration::from_secs(70);
        let wait = Duration::from_millis(plan.rules.state_durations_ms[GameModeState::WaitingForPlayers as usize]);
        let mut flow = match_world::Flow::new(plan, start - wait);
        flow.fast_start();
        flow.tick(start, 1);
        flow.tick(start + Duration::from_secs(5), 1);
        assert!(flow.in_game());
        let mut escort = Escort::new(plan.loading.escort.as_ref().unwrap(), plan.rules.escort.as_ref().unwrap());
        escort.open_defenders();
        escort.open_attackers(start);
        escort.tick(start, &[(2, plan.team, escort.position())]);
        escort.tick(start + Duration::from_millis(1100), &[(2, plan.team, escort.position())]);
        let instances = Arc::new(Instances::new(4, 30, HitChecks::Block).with_bots(Some(super::super::bots::Difficulty::Medium.into())));
        let mut instance = instance(WorldKind::Match, Some(flow), vec![Seat { member, outgoing, slot: 0 }], &log);
        instance.escort = Some(escort);
        instance.instances = instances;
        let frame = crate::wire::message(build.events.client_player_ready, &[]);
        instance.handle(Input::Client { conn: 1, event: ClientEvent { stream_type: 2, message: Message::parse(&frame).unwrap(), frame } });
        instance.add_bots();
        assert_eq!(instance.members.len(), 4);
        assert!(instance.members[1..].iter().all(|seat| seat.member.ready && seat.member.brain.is_some()));
        while queue.try_recv().is_ok() {}

        // Encoding the payload for a bot, whose ID table never announced it, panicked the server.
        instance.push_payload(now);

        let mut frames = FrameReader::default();
        let mut labels = Vec::new();
        while let Ok((label, bytes)) = queue.try_recv() { labels.push(label); frames.push(&bytes); }
        assert!(labels.contains(&"escort-checkpoint-notice"), "{labels:?}");
        let notice = build.events.game_mode_notification.unwrap();
        let ids = &instance.members[0].member.ids;
        let (payload, null) = (ids.index(super::super::escort::PAYLOAD).unwrap(), ids.index(Id::NULL).unwrap());
        let notices: Vec<_> = std::iter::from_fn(|| frames.next_frame().unwrap())
            .map(|frame| Message::parse(&frame).unwrap()).filter(|m| m.opcode == notice)
            .map(|m| { let mut r = Reader::new(&m.body); (r.int().unwrap(), r.uint().unwrap(), r.uint().unwrap(), r.int().unwrap()) })
            .collect();
        // `scr_pvp_esc_checkpoint`: the payload is the agent of `Linear_CheckpointReached`, the value the 1-based index;
        // the announcer's `Escort_Checkpoint_1_Reached` carries only its type.
        assert_eq!(notices, [(27, payload, null, 1), (32, null, null, 0)]);
    }

    #[tokio::test]
    async fn a_late_escort_player_starts_in_the_checkpoint_sector_and_receives_the_payload() {
        use super::super::{escort::Escort, match_info::GameModeState, match_world};
        use crate::wire::{FrameReader, Message, Reader};

        let build = crate::build::season3();
        let plan = match_world::Plan::admit(build, Id { low: 0, high: 9 }, match_world::Placement { party: false, searched: true, rating: None,
            id: "00000000-0000-0000-0000-000000000009".into(), map: "esperanza".into(),
            mode: "escort".into(), playlist: None, capacity: 4, roster_size: 3, roster_team_sizes: None, team: 0, slot: 1,
        }).unwrap();
        let log = log("late-escort-checkpoint");
        let mut member = match_member(1, plan, &log);
        member.bootstrap().unwrap();
        let (outgoing, mut queue) = channel(64);
        let now = crate::game::time::now();
        let start = now - Duration::from_secs(70);
        let wait = Duration::from_millis(plan.rules.state_durations_ms[GameModeState::WaitingForPlayers as usize]);
        let mut flow = match_world::Flow::new(plan, start - wait);
        flow.fast_start();
        flow.tick(start, 2);
        flow.tick(start + Duration::from_secs(5), 2);
        assert!(flow.in_game());
        let mut escort = Escort::new(plan.loading.escort.as_ref().unwrap(), plan.rules.escort.as_ref().unwrap());
        escort.open_defenders();
        escort.open_attackers(start);
        escort.tick(start, &[(2, plan.team, escort.position())]);
        escort.tick(start + Duration::from_millis(1100), &[(2, plan.team, escort.position())]);
        assert_eq!(escort.tick(now, &[]).reached, Some(0));
        let sector = escort.respawn_sector(plan.team);
        let mut instance = instance(WorldKind::Match, Some(flow), vec![Seat { member, outgoing, slot: 0 }], &log);
        instance.escort = Some(escort);
        let frame = crate::wire::message(build.events.client_player_ready, &[]);
        instance.handle(Input::Client { conn: 1, event: ClientEvent { stream_type: 2, message: Message::parse(&frame).unwrap(), frame } });

        let gameplay = instance.members[0].member.gameplay.as_ref().unwrap();
        assert!(gameplay.waiting_for_round());
        assert!(plan.respawns[sector].iter().any(|spawn| spawn.position == gameplay.spawn.position));
        let mut frames = FrameReader::default();
        while let Ok((_, bytes)) = queue.try_recv() { frames.push(&bytes); }
        let messages: Vec<_> = std::iter::from_fn(|| frames.next_frame().unwrap())
            .map(|frame| Message::parse(&frame).unwrap()).collect();
        let states: Vec<_> = messages.iter().filter(|msg| msg.opcode == build.events.game_mode_state)
            .map(|msg| Reader::new(&msg.body).int().unwrap()).collect();
        assert_eq!(states, [GameModeState::InGame as i32]);
        assert!(messages.iter().any(|msg| msg.opcode == build.events.create_npc));
        for opcode in [build.events.game_mode_checkpoints, build.events.tracked_path,
            build.events.tracked_entities] {
            assert!(messages.iter().any(|msg| msg.opcode == opcode.unwrap()));
        }
        let motion = build.events.npc_spline.unwrap();
        assert!(messages.iter().all(|msg| msg.opcode != motion));
        assert!(instance.members[0].member.escort_spline_pending);
        instance.attach_escort_spline();
        assert!(queue.try_recv().is_err());

        let member = &mut instance.members[0].member;
        let gameplay = member.gameplay.as_mut().unwrap();
        gameplay.on_loadout(build, crate::game::loadout::LoadoutId::Custom(0), &mut member.ids).unwrap();
        gameplay.release_spawn();
        gameplay.respawn(build, gameplay.spawn, &mut member.ids, 1000).unwrap();
        instance.attach_escort_spline();
        assert!(queue.try_recv().is_err(), "server-side respawn precedes client confirmation");
        let frame = crate::wire::message(build.events.client_spawn_state, &fixture!("player-spawn-completed-raw"));
        instance.handle(Input::Client { conn: 1, event: ClientEvent { stream_type: 3, message: Message::parse(&frame).unwrap(), frame } });
        while queue.try_recv().is_ok() {}
        instance.attach_escort_spline();
        let (label, bytes) = queue.try_recv().unwrap();
        assert_eq!(label, "escort-spline-start");
        frames.push(&bytes);
        assert_eq!(Message::parse(&frames.next_frame().unwrap().unwrap()).unwrap().opcode, build.events.health_snapshot);
        assert_eq!(Message::parse(&frames.next_frame().unwrap().unwrap()).unwrap().opcode, motion);
        assert_eq!(Message::parse(&frames.next_frame().unwrap().unwrap()).unwrap().opcode, build.events.npc_spline_progress.unwrap());
        assert!(!instance.members[0].member.escort_spline_pending);
    }

    #[tokio::test]
    async fn a_late_hot_shot_player_receives_the_bounties_scores_and_hot_shot() {
        use super::super::{hot_shot::HotShot, match_info::GameModeState, match_world};
        use crate::wire::{FrameReader, Message};

        let build = crate::build::season3();
        let plan = match_world::Plan::admit(build, Id { low: 0, high: 10 }, match_world::Placement { party: false, searched: true, rating: None,
            id: "00000000-0000-0000-0000-00000000000a".into(), map: "mayday".into(),
            mode: "hot-shot".into(), playlist: None, capacity: 4, roster_size: 3, roster_team_sizes: None, team: 0, slot: 1,
        }).unwrap();
        let log = log("late-hot-shot");
        let mut member = match_member(1, plan, &log);
        member.bootstrap().unwrap();
        let (outgoing, mut queue) = channel(64);
        let now = crate::game::time::now();
        let start = now - Duration::from_secs(70);
        let wait = Duration::from_millis(plan.rules.state_durations_ms[GameModeState::WaitingForPlayers as usize]);
        let mut flow = match_world::Flow::new(plan, start - wait);
        flow.fast_start();
        flow.tick(start, 2);
        flow.tick(start + Duration::from_secs(5), 2);
        assert!(flow.in_game());
        flow.set_scores([3, 0]);
        let mut hot_shot = HotShot::new(plan.rules.hot_shot.as_ref().unwrap(), &[], &[]);
        hot_shot.died(now, 3, team::Team::Bravo, [371., 3.7, 391.8], Some(2), &[], [3, 0]);
        let mut instance = instance(WorldKind::Match, Some(flow), vec![Seat { member, outgoing, slot: 0 }], &log);
        instance.hot_shot = Some(hot_shot);
        let frame = crate::wire::message(build.events.client_player_ready, &[]);
        instance.handle(Input::Client { conn: 1, event: ClientEvent { stream_type: 2, message: Message::parse(&frame).unwrap(), frame } });

        let mut frames = FrameReader::default();
        while let Ok((_, bytes)) = queue.try_recv() { frames.push(&bytes); }
        let messages: Vec<_> = std::iter::from_fn(|| frames.next_frame().unwrap())
            .map(|frame| Message::parse(&frame).unwrap()).collect();
        for opcode in [build.events.object_state, build.events.team_scores] {
            assert!(messages.iter().any(|msg| msg.opcode == opcode), "opcode {opcode}");
        }
        for opcode in [build.events.game_mode_dynamic_props, build.events.metadata_sync, build.events.tracked_entities] {
            assert!(messages.iter().any(|msg| msg.opcode == opcode.unwrap()), "opcode {opcode:?}");
        }
    }

    #[tokio::test]
    async fn a_bot_fills_the_open_slot_spawns_and_shoots_the_player_it_sees() {
        use super::super::{input::Checkpoint, loadout::LoadoutId, match_world};
        let build = crate::build::season3();
        let log = log("bot-fill");
        let plan = match_world::Plan { roster_size: 1, ..match_world::test_plan(build, 1, 0, 0, 2) };
        let mut member = match_member(1, plan, &log);
        member.bootstrap().unwrap();
        member.on_player_ready(0).unwrap();
        let gameplay = member.gameplay.as_mut().unwrap();
        gameplay.on_loadout(build, LoadoutId::Custom(0), &mut member.ids).unwrap();
        gameplay.respawn(build, plan.spawn, &mut member.ids, 0).unwrap();
        gameplay.player.input = Some(Checkpoint { sequence: 1, clock: 0 });
        let content = crate::content::get();
        let character = *content.characters.iter().find(|(_, character)| character.faction == 0).unwrap().0;
        gameplay.player.choose_kit(0, content.faction(0).unwrap().abilities[0], character);
        gameplay.player.apply_faction(build, &mut member.ids, 0);
        let now = crate::game::time::now();
        let mut flow = match_world::Flow::new(plan, now - Duration::from_secs(56));
        flow.tick(now - Duration::from_secs(56), 2);
        assert_eq!(flow.tick(now, 2).last().unwrap().state, super::super::match_info::GameModeState::InGame);
        let (outgoing, _queue) = channel(4096);
        let instances = Arc::new(Instances::new(4, 30, HitChecks::Block).with_bots(Some(super::super::bots::Difficulty::Strong.into())));
        let mut instance = instance(WorldKind::Match, Some(flow), vec![Seat { member, outgoing, slot: 0 }], &log);
        instance.instances = instances;
        instance.add_bots();
        assert_eq!(instance.members.len(), 2, "one bot fills the second slot");
        let bot = &instance.members[1].member;
        assert_eq!(bot.team, Some(team::Team::Bravo));
        // The player stands ten metres in front of the bot's spawn.
        let spawn = plan.loading.spawns["tdm"][1][0];
        let ahead = [spawn.position[0] + spawn.angle.sin() * 10., spawn.position[1], spawn.position[2] + spawn.angle.cos() * 10.];
        instance.members[0].member.gameplay.as_mut().unwrap().player.position.position = ahead;
        // A bot fires after the match began; a slow weapon's cadence allows no round in its first second.
        for seat in &mut instance.members { seat.member.started -= Duration::from_secs(60); }
        for _ in 0..150 {
            for seat in &mut instance.members { seat.member.started -= Duration::from_millis(33); }
            instance.on_tick();
            if instance.members[0].member.stats.deaths > 0 { break; }
        }
        let bot = &instance.members[1].member;
        assert!(bot.gameplay.as_ref().unwrap().spawned(), "the bot completed its spawn");
        assert!(instance.members[0].member.remotes.contains_key(&bot.conn()), "the player sees the bot's soldier");
        assert!(bot.stats.damage > 0, "the bot hit the player");
        assert_eq!(bot.gameplay.as_ref().unwrap().rejected_shots, 0);
        assert!(bot.gameplay.as_ref().unwrap().rejected_hits.is_empty(), "{:?}", bot.gameplay.as_ref().unwrap().rejected_hits);
    }

    #[tokio::test]
    async fn bots_leave_every_party_slot_free_before_the_followers_join() {
        use super::super::match_world;
        let build = crate::build::season3();
        let log = log("bot-party-slots");
        let plan = match_world::Plan { roster_size: 2, roster_team_sizes: Some([2, 0]),
            ..match_world::test_plan(build, 1, 0, 0, 4) };
        let instances = Arc::new(Instances::new(4, 30, HitChecks::Block)
            .with_bots(Some(super::super::bots::Difficulty::Medium.into())));
        let (outgoing, _queue) = channel(4096);
        let mut instance = instance(WorldKind::Match, None, vec![Seat { member: match_member(1, plan, &log), outgoing, slot: 0 }], &log);
        instance.instances = instances;
        instance.add_bots();
        let slots: Vec<_> = instance.members[1..].iter().map(|seat| {
            let plan = seat.member.match_plan().unwrap();
            (plan.team, plan.slot)
        }).collect();
        assert_eq!(slots, [(team::Team::Bravo, 0), (team::Team::Bravo, 1)]);
    }

    #[tokio::test]
    async fn bots_wear_the_original_versus_looks_and_join_the_pre_match_lineup() {
        use super::super::{input::Checkpoint, loadout::LoadoutId, match_world};
        let build = crate::build::season3();
        let log = log("bot-looks");
        let plan = match_world::Plan { roster_size: 1, ..match_world::test_plan(build, 1, 0, 0, 12) };
        let mut member = match_member(1, plan, &log);
        member.bootstrap().unwrap();
        member.on_player_ready(0).unwrap();
        let gameplay = member.gameplay.as_mut().unwrap();
        gameplay.on_loadout(build, LoadoutId::Custom(0), &mut member.ids).unwrap();
        gameplay.respawn(build, plan.spawn, &mut member.ids, 0).unwrap();
        gameplay.player.input = Some(Checkpoint { sequence: 1, clock: 0 });
        let (outgoing, _queue) = channel(65536);
        let instances = Arc::new(Instances::new(4, 30, HitChecks::Block).with_bots(Some(super::super::bots::Difficulty::Medium.into())));
        let mut instance = instance(WorldKind::Match, Some(match_world::Flow::new(plan, crate::game::time::now())), vec![Seat { member, outgoing, slot: 0 }], &log);
        instance.instances = instances;
        instance.add_bots();
        assert_eq!(instance.members.len(), 12);
        // A bot applies its kit with its first input.
        for _ in 0..5 { instance.on_tick(); }
        let bots = &crate::content::get().bots;
        let mut names = std::collections::HashSet::new();
        for seat in &instance.members[1..] {
            let bot = &seat.member;
            let name = bot.admission.player.name.as_str();
            assert!(names.insert(name), "{name} plays twice");
            assert!(name.starts_with("[BOT] "), "{name} uses a [BOT] name");
            let looks: Vec<_> = if bot.team == Some(team::Team::Alpha) {
                bots.allies.profiles.iter().collect()
            } else {
                bots.heroes.iter().map(|hero| &hero.look).collect()
            };
            let appearance = bot.appearance().unwrap();
            assert!(looks.iter().any(|look| appearance.character == Some(look.character) && appearance.outfit == Some(look.outfit)), "{name} wears its look");
        }
        assert_eq!(names.len(), 11, "every bot has a unique [BOT] name");
        let player = &instance.members[0].member;
        assert!(instance.members[1..].iter().all(|seat| !seat.member.gameplay.as_ref().unwrap().match_started), "the match has not started");
        assert!(instance.members[1..].iter().all(|seat| matches!(player.remotes.get(&seat.member.conn()), Some(Some(_)))),
            "the lineup shows every placed bot before the match starts");
    }

    #[tokio::test]
    async fn a_respawn_request_during_the_respawn_delay_respawns_when_it_ends() {
        use super::super::{loadout::LoadoutId, match_world};
        use crate::wire::{FrameReader, Message};
        let build = crate::build::season3();
        let log = log("early-respawn-request");
        let plan = match_world::test_plan(build, 1, 0, 0, 2);
        let mut member = match_member(1, plan, &log);
        member.bootstrap().unwrap();
        member.started -= Duration::from_secs(60);
        let gameplay = member.gameplay.as_mut().unwrap();
        gameplay.on_player_ready(build, &member.ids, 0).unwrap();
        gameplay.on_loadout(build, LoadoutId::Custom(0), &mut member.ids).unwrap();
        gameplay.respawn(build, plan.spawn, &mut member.ids, 0).unwrap();
        gameplay.player.health = 0.;
        let (outgoing, mut queue) = channel(64);
        let mut instance = instance(WorldKind::Match, None, vec![Seat { member, outgoing, slot: 0 }], &log);
        let mut sent = || {
            let mut frames = FrameReader::default();
            while let Ok((_, bytes)) = queue.try_recv() { frames.push(&bytes); }
            std::iter::from_fn(|| frames.next_frame().unwrap()).map(|frame| Message::parse(&frame).unwrap().opcode).collect::<Vec<_>>()
        };
        instance.force_respawns();
        assert!(sent().contains(&build.events.respawn_timer.unwrap()));
        let rules = plan.rules;
        let died = |instance: &mut Instance, ago: u64| {
            let member = &mut instance.members[0].member;
            member.gameplay.as_mut().unwrap().died_at = Some(member.server_clock() - ago);
        };
        // The client's countdown may end before the server's; its only request arrives early.
        died(&mut instance, rules.respawn_delay_ms - 300);
        let mut body = fixture!("practice-spawn-raw");
        body[23] = 0;
        let frame = crate::wire::message(build.events.exit_afterlife, &body);
        instance.handle(Input::Client { conn: 1, event: ClientEvent { stream_type: 3, message: Message::parse(&frame).unwrap(), frame } });
        assert!(!sent().contains(&build.events.exit_afterlife), "an early request does not skip the respawn delay");
        assert!(instance.members[0].member.gameplay.as_ref().unwrap().dead());
        died(&mut instance, rules.respawn_delay_ms);
        instance.force_respawns();
        assert!(sent().contains(&build.events.exit_afterlife), "the request is honoured when the delay ends, not after the forced delay");
        assert!(!instance.members[0].member.gameplay.as_ref().unwrap().dead());
        instance.force_respawns();
        assert!(!instance.members[0].member.gameplay.as_ref().unwrap().respawn_requested);
    }

    #[tokio::test]
    async fn eliminated_players_and_late_arrivals_wait_for_the_next_round_and_switch_sides() {
        use super::super::{loadout::LoadoutId, match_world};
        use crate::wire::Message;
        let build = crate::build::season3();
        let log = log("one-life-respawn");
        let plan = match_world::Plan::admit(build, Id { low: 0, high: 9 }, match_world::Placement { party: false, searched: true, rating: None,
            id: "00000000-0000-0000-0000-000000000009".into(), map: "air-space".into(),
            mode: "team-elimination".into(), playlist: None, capacity: 2, roster_size: 2, roster_team_sizes: None, team: 0, slot: 0,
        }).unwrap();
        let mut member = match_member(1, plan, &log);
        member.bootstrap().unwrap();
        member.started -= Duration::from_secs(60);
        member.on_player_ready(0).unwrap();
        let gameplay = member.gameplay.as_mut().unwrap();
        gameplay.on_loadout(build, LoadoutId::Custom(0), &mut member.ids).unwrap();
        gameplay.respawn(build, plan.spawn, &mut member.ids, 0).unwrap();
        gameplay.player.health = 0.;
        gameplay.died_at = Some(0);
        let (outgoing, mut queue) = channel(64);
        let now = crate::game::time::now();
        let mut flow = match_world::Flow::new(plan, now);
        flow.fast_start();
        flow.tick(now, 2);
        let in_game = now + Duration::from_secs(5);
        flow.tick(in_game, 2);
        assert!(flow.in_game());
        let mut instance = instance(WorldKind::Match, Some(flow), vec![Seat { member, outgoing, slot: 0 }], &log);

        let mut body = fixture!("practice-spawn-raw");
        body[23] = 0;
        let frame = crate::wire::message(build.events.exit_afterlife, &body);
        instance.handle(Input::Client { conn: 1, event: ClientEvent { stream_type: 3, message: Message::parse(&frame).unwrap(), frame } });
        instance.force_respawns();
        let gameplay = instance.members[0].member.gameplay.as_ref().unwrap();
        assert!(gameplay.dead());
        assert!(!gameplay.respawn_requested);
        assert!(std::iter::from_fn(|| queue.try_recv().ok()).all(|(label, _)| label != "exit-afterlife"));

        let late_plan = match_world::Plan { team: team::Team::Bravo, spawn: plan.round_spawn(false, plan.slot), ..plan };
        let mut late = match_member(2, late_plan, &instance.log);
        late.bootstrap().unwrap();
        let (outgoing, _late_queue) = channel(64);
        instance.members.push(Seat { member: late, outgoing, slot: 1 });
        let frame = crate::wire::message(build.events.client_player_ready, &[]);
        instance.handle(Input::Client { conn: 2, event: ClientEvent { stream_type: 2, message: Message::parse(&frame).unwrap(), frame } });
        let late = &mut instance.members[1].member;
        let gameplay = late.gameplay.as_mut().unwrap();
        assert!(gameplay.waiting_for_round());
        gameplay.on_loadout(build, LoadoutId::Custom(0), &mut late.ids).unwrap();
        assert!(!gameplay.player.alive());
        assert!(!gameplay.placed());
        instance.check_knockout();
        assert!(instance.match_flow.as_mut().unwrap().tick(in_game, 2).is_empty());

        let flow = instance.match_flow.as_mut().unwrap();
        flow.knock_out(Some(team::Team::Bravo));
        flow.tick(in_game, 2);
        flow.tick(in_game + Duration::from_secs(12), 2);
        assert_eq!(flow.round(), 1);
        instance.start_round();
        let gameplay = instance.members[0].member.gameplay.as_ref().unwrap();
        assert!(gameplay.player.alive());
        assert_eq!(gameplay.player.position.position, plan.round_spawn(false, plan.slot).position);
        assert_ne!(gameplay.player.position.position, plan.spawn.position);
        let late = instance.members[1].member.gameplay.as_ref().unwrap();
        assert!(!late.waiting_for_round());
        assert!(!late.spawned(), "the late arrival follows the first-spawn lifecycle");
        assert_eq!(late.player.phase, super::super::player::Phase::Playing);
        assert_eq!(late.spawn.position, plan.spawn.position);
    }

    #[tokio::test]
    async fn bots_start_on_their_own_side_when_bravo_attacks_first() {
        use super::super::{bots, match_world};
        let build = crate::build::season3();
        let log = log("bot-sides");
        for (map, mode) in [("animus-glitch-109", "defuse"), ("arena", "tdm")] {
            let plan = match_world::Plan::admit(build, Id { low: 0, high: 9 }, match_world::Placement { party: false, searched: true, rating: None,
                id: "00000000-0000-0000-0000-000000000009".into(), map: map.into(),
                mode: mode.into(), playlist: None, capacity: 12, roster_size: 1, roster_team_sizes: None, team: 0, slot: 0,
            }).unwrap();
            let mut roster = bots::Roster::default();
            for index in 1..12 {
                let bot = bots::member(build, plan, index, bots::Difficulty::Medium, false, &mut roster, log.clone()).unwrap();
                let team = bot.team.unwrap();
                let expected = plan.round_spawn(team == match_world::first_attacker(plan.rules), index / 2);
                assert_eq!(bot.gameplay.as_ref().unwrap().spawn.position, expected.position, "{mode}: {team:?} bot {index}");
                if team == team::Team::Alpha { assert_ne!(expected.position, plan.round_spawn(mode == "defuse", index / 2).position); }
            }
        }
    }

    #[test]
    fn a_moving_dome_is_hit_where_it_recently_stood() {
        let (origin, impact) = ([0., 1., 0.], [0., 1., 7.]);
        let offset = |feet: &[[f32; 3]]| dome_offset(feet.iter().copied(), origin, impact);
        assert!(offset(&[[0., 0., 10.]]).unwrap() < 0.01);
        assert!(offset(&[[0., 0., 12.]]).unwrap() > AEGIS_DOME_TOLERANCE, "the owner has moved on");
        assert!(offset(&[[0., 0., 12.], [0., 0., 11.], [0., 0., 10.]]).unwrap() < 0.01, "but stood there when the round was fired");
        assert_eq!(offset(&[[0., 0., 1.]]), None, "a shooter inside the dome does not hit it");
    }

    #[tokio::test]
    async fn defuse_gives_each_ability_to_one_player_of_a_team() {
        use super::super::{bots, match_world};
        let build = crate::build::season3();
        let log = log("unique-abilities");
        let plan = match_world::Plan::admit(build, Id { low: 0, high: 9 }, match_world::Placement { party: false, searched: true, rating: None,
            id: "00000000-0000-0000-0000-000000000009".into(), map: "animus-glitch-109".into(),
            mode: "defuse".into(), playlist: None, capacity: 12, roster_size: 1, roster_team_sizes: None, team: 0, slot: 0,
        }).unwrap();
        let mut roster = bots::Roster::default();
        let mut members = vec![match_member(1, plan, &log)];
        members.extend((1..12).map(|index| bots::member(build, plan, index, bots::Difficulty::Medium, false, &mut roster, log.clone()).unwrap()));
        let cleaners = crate::content::get().faction(0).unwrap().abilities[0];
        for (index, member) in members.iter_mut().enumerate().filter(|(index, _)| index % 2 == 0) {
            // The whole team asks for the same ability, and a bot already has it.
            let player = &mut member.gameplay.as_mut().unwrap().player;
            player.choose_kit(0, cleaners, Id::NULL);
            if index == 2 { player.apply_faction(build, &mut member.ids, 0); }
        }
        let members = members.into_iter().enumerate().map(|(slot, member)| Seat { member, outgoing: channel(64).0, slot: slot as u64 }).collect();
        let mut instance = instance(WorldKind::Match, None, members, &log);
        instance.share_abilities();
        let chosen = |instance: &Instance, team: usize| -> Vec<Id> {
            instance.members.iter().skip(team).step_by(2).map(|seat| seat.member.gameplay.as_ref().unwrap().player.chosen_ability().unwrap().0).collect()
        };
        assert_eq!(chosen(&instance, 0)[0], cleaners, "a bot gives way to the player");
        for team in 0..2 {
            let abilities = chosen(&instance, team);
            assert_eq!(abilities.iter().collect::<std::collections::HashSet<_>>().len(), 6, "{abilities:?}");
        }
        let before = [chosen(&instance, 0), chosen(&instance, 1)];
        instance.share_abilities();
        assert_eq!([chosen(&instance, 0), chosen(&instance, 1)], before, "a shared-out team keeps its abilities");
    }

    #[tokio::test]
    async fn elimination_fill_bot_counts_for_knockout_and_respawns_only_in_the_next_round() {
        use super::super::{bots, loadout::LoadoutId, match_world};
        let build = crate::build::season3();
        let log = log("one-life-bot");
        let plan = match_world::Plan::admit(build, Id { low: 0, high: 9 }, match_world::Placement { party: false, searched: true, rating: None,
            id: "00000000-0000-0000-0000-000000000009".into(), map: "air-space".into(),
            mode: "team-elimination".into(), playlist: None, capacity: 4, roster_size: 3, roster_team_sizes: None, team: 0, slot: 0,
        }).unwrap();
        let bravo = match_world::Plan { team: team::Team::Bravo, spawn: plan.round_spawn(false, 0), ..plan };
        let bot = bots::member(build, plan, 3, bots::Difficulty::Medium, false, &mut bots::Roster::default(), log.clone()).unwrap();
        let mut members = Vec::new();
        let mut queues = Vec::new();
        for (slot, mut member) in [match_member(1, plan, &log), match_member(2, bravo, &log), bot].into_iter().enumerate() {
            if member.brain.is_none() {
                member.bootstrap().unwrap();
                member.on_player_ready(0).unwrap();
                member.gameplay.as_mut().unwrap().on_loadout(build, LoadoutId::Custom(0), &mut member.ids).unwrap();
            }
            member.started -= Duration::from_secs(60);
            let spawn = member.match_plan().unwrap().spawn;
            member.gameplay.as_mut().unwrap().respawn(build, spawn, &mut member.ids, 0).unwrap();
            let (outgoing, queue) = channel(64);
            queues.push(queue);
            members.push(Seat { member, outgoing, slot: slot as u64 });
        }
        let now = crate::game::time::now();
        let mut flow = match_world::Flow::new(plan, now);
        flow.fast_start();
        flow.tick(now, 3);
        let in_game = now + Duration::from_secs(5);
        flow.tick(in_game, 3);
        let mut instance = instance(WorldKind::Match, Some(flow), members, &log);

        // A hit flinches the bot as it would a player: the AK-47's 0.25 at close range, its 0.15 past medium range.
        let ak47 = Id::from_guid("DD5C99645E55979300030891AEDA3051").unwrap();
        let at = instance.members[2].member.gameplay.as_ref().unwrap().player.position.position;
        for (range, amplitude) in [(5., 0.25), (100., 0.15)] {
            instance.damage_player(0, 2, ak47, PlayerHit { origin: [at[0] + range, at[1], at[2]], impact: at, part: TargetPart::Body,
                amount: 1., rewind: 0, melee: false, hard_headed: false });
            let (_, flinch, shake) = instance.members[2].member.brain.as_ref().unwrap().flinch_state().unwrap();
            assert_eq!(flinch, amplitude);
            let held = instance.members[2].member.gameplay.as_ref().unwrap().player.inventory.held_weapon().unwrap().item_type;
            assert_eq!(Some(shake), build.combat.weapons[&held].flinch.unwrap().shake.or(build.combat.damaged_shake), "the bot's own weapon's shake");
        }

        instance.members[1].member.gameplay.as_mut().unwrap().player.health = 0.;
        instance.check_knockout();
        assert!(instance.match_flow.as_mut().unwrap().tick(in_game, 3).is_empty(), "the Bravo bot is still alive");
        let gameplay = instance.members[2].member.gameplay.as_mut().unwrap();
        gameplay.player.health = 0.;
        gameplay.died_at = Some(0);
        gameplay.respawn_requested = true;
        instance.force_respawns();
        assert!(instance.members[2].member.gameplay.as_ref().unwrap().dead());

        instance.check_knockout();
        let flow = instance.match_flow.as_mut().unwrap();
        flow.tick(in_game, 3);
        assert_eq!(flow.scores(), [1, 0]);
        flow.tick(in_game + Duration::from_secs(12), 3);
        instance.start_round();
        let gameplay = instance.members[2].member.gameplay.as_ref().unwrap();
        assert!(gameplay.player.alive());
        assert_eq!(gameplay.player.position.position, plan.round_spawn(true, 1).position);
    }

    #[tokio::test]
    async fn the_planted_bomb_can_be_watched_once_no_teammate_is_left() {
        use super::super::{bomb::Bomb, loadout::LoadoutId, match_world, spectating::Watch};
        use crate::wire::{FrameReader, Message, Writer};
        let build = crate::build::season3();
        let log = log("bomb-spectator");
        let plan = match_world::Plan::admit(build, Id { low: 0, high: 9 }, match_world::Placement { party: false, searched: true, rating: None,
            id: "00000000-0000-0000-0000-000000000009".into(), map: "arena".into(),
            mode: "bomb".into(), playlist: None, capacity: 4, roster_size: 3, roster_team_sizes: None, team: 0, slot: 0,
        }).unwrap();
        let bravo = match_world::Plan { team: team::Team::Bravo, spawn: plan.round_spawn(false, 0), ..plan };
        let (mut members, mut queues) = (Vec::new(), Vec::new());
        for (slot, mut member) in [match_member(1, plan, &log), match_member(2, plan, &log), match_member(3, bravo, &log)].into_iter().enumerate() {
            member.bootstrap().unwrap();
            member.on_player_ready(0).unwrap();
            member.ready = true;
            member.gameplay.as_mut().unwrap().on_loadout(build, LoadoutId::Custom(0), &mut member.ids).unwrap();
            let spawn = member.match_plan().unwrap().spawn;
            member.gameplay.as_mut().unwrap().respawn(build, spawn, &mut member.ids, 0).unwrap();
            let (outgoing, queue) = channel(256);
            queues.push(queue);
            members.push(Seat { member, outgoing, slot: slot as u64 });
        }
        let now = crate::game::time::now();
        let mut instance = instance(WorldKind::Match, Some(match_world::Flow::new(plan, now)), members, &log);
        let mut play = bomb::Play::new(&plan).unwrap();
        // Alpha's second player plants at A.
        let ticks = [0, 1, 20].map(|seconds| now + Duration::from_secs(seconds));
        play.bomb.start_round(team::Team::Alpha);
        play.bomb.open();
        play.bomb.tick(ticks[0], &[(2, team::Team::Alpha, play.bomb.detonator_home())], |_| true);
        let planter = [(2, team::Team::Alpha, play.bomb.terminal(0))];
        play.bomb.begin(ticks[1], planter[0]).unwrap();
        play.bomb.tick(ticks[2], &planter, |_| true);
        assert_eq!(play.bomb.armed(), Some(0));
        for seat in &mut instance.members {
            let shown = Instance::bomb_for_newcomer(&play, &mut seat.member);
            let mut frames = FrameReader::default();
            frames.push(&shown);
            let offered = std::iter::from_fn(|| frames.next_frame().unwrap()).map(|frame| Message::parse(&frame).unwrap())
                .find(|message| message.opcode == 529).unwrap();
            assert_eq!(offered.body[0], 1, "a newcomer may watch the planted bomb too");
        }
        instance.bomb = Some(play);

        let fall = |instance: &mut Instance, index: usize| {
            let gameplay = instance.members[index].member.gameplay.as_mut().unwrap();
            gameplay.player.health = 0.;
            gameplay.died_at = Some(0);
        };
        let request = |target: Id| {
            let mut w = Writer::default();
            w.raw_id(target);
            w.int(1);
            w.into_bytes()
        };
        let terminal = request(Bomb::terminal_prop(0));
        instance.spectate(0, &terminal);
        assert_eq!(instance.members[0].member.spectating, None, "the living do not watch");
        fall(&mut instance, 0);
        instance.spectate(0, &terminal);
        assert_eq!(instance.members[0].member.spectating, None, "a teammate is still standing");
        fall(&mut instance, 1);
        instance.spectate(0, &request(Bomb::terminal_prop(1)));
        assert_eq!(instance.members[0].member.spectating, None, "nothing is planted there");
        instance.spectate(0, &terminal);
        assert_eq!(instance.members[0].member.spectating, Some(Watch::Bomb));
        instance.sync_spectators();
        assert_eq!(instance.members[0].member.spectating, Some(Watch::Bomb), "it stays in view");
        instance.bomb.as_mut().unwrap().bomb.start_round(team::Team::Bravo);
        instance.sync_spectators();
        assert_eq!(instance.members[0].member.spectating, None, "the next round has no planted bomb");
    }

    /// A wall from x = 5 to 6 between z = -10 and 10, `height` metres high above the floor at y = 0.
    fn wall(height: f32) -> Collision {
        let solid = super::super::collision::Blocks { sight: true, shots: true };
        let corners = [[5., 0., -10.], [5., height, -10.], [5., height, 10.], [5., 0., 10.]];
        Collision::new([([corners[0], corners[1], corners[2]], solid), ([corners[0], corners[2], corners[3]], solid)])
    }

    #[test]
    fn soldiers_see_each_other_over_low_cover_but_not_through_walls() {
        let (observer, target) = ([0., 0., 0.], [10., 0., 0.]);
        assert!(!in_sight(&wall(3.), observer, target));
        assert!(in_sight(&wall(1.), observer, target), "a standing soldier's head shows over waist-high cover");
        assert!(in_sight(&wall(3.), observer, [10., 0., 25.]), "past the wall's end");
        let smoke = crate::build::season3().smoke_clouds[&Id::from_guid("5C421F5C5FCDF94F0002D8AE59999EB6").unwrap()];
        assert!(!sees(&wall(1.), &[([7., 0., 0.], smoke)], observer, target), "smoke hides the head above the cover");
        assert!(sees(&wall(1.), &[([7., 0., 20.], smoke)], observer, target));
    }

    #[test]
    fn assists_follow_the_original_damage_shares_and_time_limit() {
        use super::super::player::Attacker;
        let attackers = [Attacker { conn: 1, damage: 80, at: 10_000 }, Attacker { conn: 2, damage: 15, at: 9_000 },
            Attacker { conn: 3, damage: 5, at: 10_000 }, Attacker { conn: 4, damage: 0, at: 0 }];
        assert_eq!(super::assisters(&attackers, 4, 10_000), [(1, true), (2, false)], "most damage counts as a kill, little as nothing");
        assert_eq!(super::assisters(&attackers, 1, 13_500), [(2, false)]);
        assert!(super::assisters(&attackers, 1, 15_000).is_empty(), "the last hit was more than five seconds ago");
    }

    #[test]
    fn hits_count_where_the_shooter_saw_the_victim_but_no_further_back_than_the_limit() {
        let positions = [(0, [10., 0., 0.]), (100, [6., 0., 0.]), (250, [2., 0., 0.]), (400, [0., 0., 0.])];
        assert_eq!(super::rewound_impact(&positions, [0., 1., 0.], 200), Err("impact-offset"),
            "the victim was there before the shooter could have seen it");
        assert_eq!(super::rewound_impact(&positions, [0., 1., 0.], 300), Ok(250));
        assert_eq!(super::rewound_impact(&positions, [-3., 1., 0.], 500), Err("rewind-limit"),
            "a slow connection's view is older than any hit is rewound");
        assert_eq!(super::rewound_impact(&positions, [-3., 1., 0.], 300), Err("impact-offset"));
        assert_eq!(super::rewound_impact(&positions, [10., 1., 0.], 500), Ok(0));
    }

    #[test]
    fn hits_through_walls_from_behind_corners_or_off_their_segment_are_rejected() {
        let wall = wall(3.);
        let (shooter, origin) = ([0., 0., 0.], [0., 1.55, 0.]);
        let impact = |x: f32| [x, 1.5, 0.];
        let shooter = &[shooter];
        assert_eq!(shot_violation(Some(&wall), shooter, origin, [20., 1.5, 0.], impact(4.)), None);
        assert_eq!(shot_violation(Some(&wall), shooter, origin, [20., 1.5, 0.], impact(10.)), Some("through-wall"));
        assert_eq!(shot_violation(Some(&wall), shooter, origin, [4.9, 1.5, 0.], impact(4.9)), None,
            "a soldier against the wall is hit where the hitbox meets its collision");
        assert_eq!(shot_violation(Some(&wall), shooter, origin, [20., 1.5, 0.], [4., 1.5, 1.]), Some("off-ray"));
        assert_eq!(shot_violation(Some(&wall), &[[4.5, 0., 0.]], [4.95, 1.55, 0.], [20., 1.5, 0.], impact(6.)), None,
            "a muzzle pressed against a door shoots past it");
        assert_eq!(shot_violation(Some(&wall), shooter, [6., 1.55, 0.], [20., 1.5, 0.], impact(10.)), Some("origin-behind-wall"),
            "an origin on the far side of a wall cannot be reached from the shooter's body");
        assert_eq!(shot_violation(Some(&wall), &[[0., 0., 0.], [6., 0., 0.]], [6., 1.55, 0.], [20., 1.5, 0.], impact(10.)), None,
            "a shooter who peeked past the wall within the lag window reaches the origin");
        assert_eq!(shot_violation(None, shooter, origin, [20., 1.5, 0.], impact(10.)), None, "maps without collision test no walls");
    }

    #[test]
    fn sensors_change_only_on_new_sightings_and_keep_what_a_dead_view_last_saw() {
        let mut sensor = super::super::Sensor::default();
        let (a, b) = (Id { low: 0x30001, ..LOCAL_PLAYER }, Id { low: 0x30002, ..LOCAL_PLAYER });
        assert_eq!(sensor.update([(a, Some(2)), (b, None)]), [(a, 2), (b, 0)], "unknown targets start hidden");
        assert!(sensor.update([(a, Some(2)), (b, Some(0))]).is_empty(), "unchanged visibility is not resent");
        assert_eq!(sensor.update([(a, None), (b, Some(2))]), [(b, 2)]);
        assert!(sensor.update([(a, None), (b, None)]).is_empty(), "a dead observer or target keeps the last state");
    }

    #[tokio::test]
    async fn initial_match_faction_reports_create_both_remote_players_without_a_weapon_switch() {
        use super::super::{gameplay::Gameplay, loadout::LoadoutId};
        use crate::wire::{FrameReader, Message};
        for (build, input) in [(crate::build::season2(), fixture!("season2-faction-input-0")),
            (crate::build::season3(), fixture!("season3-match-initial-faction-input"))] {
            let log = log(&format!("match-initial-faction-{}", build.name));
            let mut queues = Vec::new();
            let mut members = Vec::new();
            for slot in 0..2 {
                let plan = super::super::match_world::test_plan(build, 1, slot, 0, 2);
                let mut member = match_member(slot + 1, plan, &log);
                member.build = build;
                member.bootstrap().unwrap();
                member.on_player_ready(0).unwrap();
                let game: &mut Gameplay = member.gameplay.as_mut().unwrap();
                game.on_loadout(build, LoadoutId::Custom(0), &mut member.ids).unwrap().unwrap();
                assert!(member.appearance().is_none(), "the automatic loadout is not a complete character");
                let event = ClientEvent { stream_type: 4, message: Message::parse(&input).unwrap(), frame: input.clone() };
                member.handle(&event, 100).unwrap();
                let applied = member.gameplay.as_ref().unwrap().player.applied.unwrap();
                assert!(applied.character.is_some());
                assert_eq!(member.appearance().unwrap().character, applied.character);
                // The final selection is reported through OnRespawn even in the initial menu.
                member.gameplay.as_mut().unwrap().on_respawn_loadout(build, LoadoutId::Custom(1), &mut member.ids, 200).unwrap().unwrap();
                assert_eq!(member.gameplay.as_ref().unwrap().player.loadout, Some(LoadoutId::Custom(1)));
                let (outgoing, queue) = channel(64);
                queues.push(queue);
                members.push(Seat { member, outgoing, slot: slot as u64 });
            }
            let mut instance = instance(WorldKind::Match, None, members, &log);
            fn sent(queue: &mut Receiver<Outgoing>) -> Vec<Message> {
                let mut frames = FrameReader::default();
                while let Ok((_, data)) = queue.try_recv() { frames.push(&data); }
                std::iter::from_fn(|| frames.next_frame().unwrap()).map(|f| Message::parse(&f).unwrap()).collect()
            }
            // The faction report requested each player's spawn, so both are shown.
            instance.share();
            for (index, queue) in queues.iter_mut().enumerate() {
                let member = &instance.members[index].member;
                let remote = member.remotes[&(2 - index)].as_ref().unwrap();
                assert!(remote.appearance.character.is_some());
                assert!(!remote.deployed);
                assert_eq!(remote.inventory.selected_weapon, 0, "the primary weapon is drawn without a client equip request");
                let sent = sent(queue);
                assert!(sent.iter().any(|m| Some(m.opcode) == build.events.create_player), "the pre-match lineup shows placed teammates");
                assert!(sent.iter().any(|m| m.opcode == build.events.inventory_equip));
            }
            for seat in &mut instance.members {
                let member = &mut seat.member;
                let spawn = member.match_plan().unwrap().spawn;
                member.gameplay.as_mut().unwrap().respawn(build, spawn, &mut member.ids, 300).unwrap();
            }
            instance.share();
            for (index, queue) in queues.iter_mut().enumerate() {
                assert!(instance.members[index].member.remotes[&(2 - index)].as_ref().unwrap().deployed);
                assert!(sent(queue).iter().any(|m| m.opcode == build.events.exit_afterlife), "deploying respawns the soldier");
            }
        }
    }

    #[tokio::test]
    async fn gameplay_rosters_include_self_before_character_selection_and_track_team_changes_and_departures() {
        use crate::{build::{season2, season3}, wire::{FrameReader, Message, Reader}};
        fn packets(queue: &mut Receiver<Outgoing>, opcode: u16) -> Vec<Message> {
            let mut frames = FrameReader::default();
            while let Ok((_, data)) = queue.try_recv() { frames.push(&data); }
            std::iter::from_fn(|| frames.next_frame().unwrap()).map(|f| Message::parse(&f).unwrap())
                .filter(|m| m.opcode == opcode).collect()
        }
        fn entry(member: &Member, message: &Message, entity: Id, name: &str, team: team::Team, departed: bool) {
            let mut r = Reader::new(&message.body);
            assert_eq!(r.u64().unwrap(), 0x201f);
            assert_eq!(r.uint().unwrap(), member.ids.index(entity).unwrap());
            assert_eq!(r.uint().unwrap(), member.ids.index(super::super::match_roster::LITERAL_NAME).unwrap());
            assert_eq!(r.string(128).unwrap(), name);
            assert_eq!(r.uint().unwrap(), 0);
            assert_eq!(r.int().unwrap(), 0);
            assert_eq!(r.int().unwrap(), team::native(Some(team)));
            assert_eq!(r.boolean().unwrap(), departed);
            assert_eq!(r.byte().unwrap(), 2);
            assert!(crate::tickets::profile_id(r.string(36).unwrap()));
            assert_eq!(r.boolean().unwrap(), member.match_plan().is_some(), "Practice equips immediately");
            r.finish().unwrap();
        }
        for (build, kind) in [season2(), season3()].into_iter()
            .flat_map(|build| [WorldKind::Match, WorldKind::Practice].map(|kind| (build, kind))) {
            let log = log(&format!("roster-{}-{kind:?}", build.name));
            let mut queues = Vec::new();
            let mut members = Vec::new();
            for slot in 0..2 {
                let plan = super::super::match_world::test_plan(build, 1, slot, 0, 2);
                let mut member = if kind == WorldKind::Match { match_member(slot + 1, plan, &log) }
                    else { member(kind, slot + 1, &log) };
                member.team = Some(if slot == 0 { team::Team::Alpha } else { team::Team::Bravo });
                member.build = build;
                member.admission.player.name = format!("Player{slot}");
                member.bootstrap().unwrap(); member.on_player_ready(0).unwrap();
                assert!(member.appearance().is_none());
                let (outgoing, queue) = channel(64); queues.push(queue);
                members.push(Seat { member, outgoing, slot: slot as u64 });
            }
            let mut instance = instance(kind, None, members, &log);
            instance.sync_match_roster(false);
            for (index, queue) in queues.iter_mut().enumerate() {
                let sent = packets(queue, build.events.match_player);
                assert_eq!(sent.len(), 2, "self and peer are present without an appearance or input checkpoint");
                for (slot, packet) in sent.iter().enumerate() {
                    entry(&instance.members[index].member, packet,
                        if index == slot { LOCAL_PLAYER } else { Id { low: FIRST_REMOTE + slot as u64, ..LOCAL_PLAYER } },
                        &format!("Player{slot}"), if slot == 0 { team::Team::Alpha } else { team::Team::Bravo }, false);
                }
            }
            instance.sync_match_roster(false);
            assert!(queues.iter_mut().all(|q| q.try_recv().is_err()), "unchanged rosters do not fill the output queue");
            instance.members[1].member.team = Some(team::Team::Alpha);
            instance.sync_match_roster(false);
            for (index, queue) in queues.iter_mut().enumerate() {
                let sent = packets(queue, build.events.match_player); assert_eq!(sent.len(), 1);
                let entity_id = if index == 1 { LOCAL_PLAYER } else { Id { low: FIRST_REMOTE + 1, ..LOCAL_PLAYER } };
                let mut r = Reader::new(&sent[0].body);
                assert_eq!(r.u64().unwrap(), 0x4, "team-only update sends minimal mask");
                assert_eq!(r.uint().unwrap(), instance.members[index].member.ids.index(entity_id).unwrap());
                assert_eq!(r.int().unwrap(), team::native(Some(team::Team::Alpha)));
                r.finish().unwrap();
            }
            instance.members.remove(1); instance.forget(2, None);
            let departed = packets(&mut queues[0], build.events.match_player); assert_eq!(departed.len(), 1);
            entry(&instance.members[0].member, &departed[0], Id { low: FIRST_REMOTE + 1, ..LOCAL_PLAYER }, "Player1", team::Team::Alpha, true);
            instance.sync_match_roster(false);
            assert!(packets(&mut queues[0], build.events.match_player).is_empty(), "a solo player remains listed");
        }
    }

    #[tokio::test]
    async fn a_player_leaving_a_match_logs_how_they_fired_and_moved() {
        let log = log("match-conduct");
        let mut events = log.watch();
        let plan = super::super::match_world::test_plan(crate::build::season3(), 1, 0, 0, 2);
        let (outgoing, queue) = channel(8);
        let mut instance = instance(WorldKind::Match, None, vec![Seat { member: match_member(1, plan, &log), outgoing, slot: 0 }], &log);
        instance.on_tick();
        drop(queue);
        instance.on_tick();
        assert!(instance.members.is_empty());
        let mut conducts = Vec::new();
        while let Ok(line) = events.try_recv() {
            let event: serde_json::Value = serde_json::from_str(&line).unwrap();
            if event["event"] == "player-conduct" { conducts.push(event); }
        }
        assert_eq!(conducts.len(), 1);
        assert_eq!((&conducts[0]["conn"], &conducts[0]["match"]), (&json!(1), &json!(plan.id.to_guid())));
        assert_eq!(conducts[0]["conduct"]["longAirborneMs"], 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn match_instances_are_isolated_and_preserve_roster_teams_even_when_bravo_arrives_first() {
        let log = log("match-isolation");
        let instances = Arc::new(Instances::new(4, 30, HitChecks::Block));
        let plan = |id, team| super::super::match_world::test_plan(crate::build::season3(), id, team, 0, 2);
        let (tx1, rx1) = channel(8); let (tx2, rx2) = channel(8); let (tx3, rx3) = channel(8);
        let a = instances.join(WorldKind::Match, 2, match_member(1, plan(1, 1), &log), tx1, log.clone()).await.unwrap();
        let b = instances.join(WorldKind::Match, 2, match_member(2, plan(1, 0), &log), tx2, log.clone()).await.unwrap();
        let c = instances.join(WorldKind::Match, 2, match_member(3, plan(2, 0), &log), tx3, log.clone()).await.unwrap();
        assert_eq!(a.0, b.0);
        assert_ne!(a.0, c.0);
        for (conn, expected) in [(1, "bravo"), (2, "alpha")] {
            let (answer, reply) = oneshot::channel();
            a.1.send(Input::Admin { conn, command: admin::Command::State, answer }).await.unwrap();
            assert_eq!(reply.await.unwrap().unwrap()["team"], expected);
        }
        let (duplicate, _duplicate_rx) = channel(8);
        assert!(instances.join(WorldKind::Match, 2, match_member(1, plan(1, 1), &log), duplicate, log.clone()).await.is_err());
        let (full, _full_rx) = channel(8);
        assert!(instances.join(WorldKind::Match, 2, match_member(4, plan(1, 0), &log), full, log.clone()).await.is_err());
        drop((rx1, rx2, rx3, a, b, c));
        tokio::time::timeout(Duration::from_secs(1), async {
            while !instances.running.lock().unwrap().is_empty() { tokio::time::sleep(Duration::from_millis(5)).await; }
        }).await.expect("empty matches retire");
    }
    use crate::wire::IdTable;

    fn member(kind: WorldKind, conn: usize, log: &EventLog) -> Member {
        let build = crate::build::season3();
        let world = World { kind, map: crate::content::get().practice_zone.map };
        Member::new(build, world, IdTable::default(), Admission::new(&[0; 32], &build.app_build_id, "test-auth"),
            log.clone(), conn, Settings::default(), PlayerData::default(), crate::game::playlists::defaults(build))
    }

    /// A world of these seats; `match_flow` runs its match.
    fn instance(world: WorldKind, match_flow: Option<super::super::match_world::Flow>, members: Vec<Seat>, log: &EventLog) -> Instance {
        let status = Status { world, build: "test", members: members.iter().map(|seat| seat.member.conn()).collect(), joining: Vec::new(),
            match_id: members[0].member.match_plan().map(|plan| plan.id), profiles: HashMap::new(), load: 0.0, slowest_tick: Duration::ZERO, scoreboard: None };
        let instances = Arc::new(Instances::new(4, 30, HitChecks::Block));
        Instance { match_flow, ..Instance::new(1, None, members, Duration::from_millis(33), Arc::new(Mutex::new(status)), log.clone(), instances) }
    }

    fn log(name: &str) -> EventLog {
        EventLog::open(&std::env::temp_dir().join(format!("battlecat-instance-test-{name}-{}", std::process::id()))).unwrap()
    }

    #[tokio::test]
    async fn a_match_shows_its_players_and_score_on_the_live_scoreboard() {
        let log = log("scoreboard");
        let plan = super::super::match_world::test_plan(crate::build::season3(), 7, 1, 0, 2);
        let (outgoing, _queue) = channel(8);
        let flow = super::super::match_world::Flow::new(plan, crate::game::time::now());
        let mut instance = instance(WorldKind::Match, Some(flow), vec![Seat { member: match_member(1, plan, &log), outgoing, slot: 0 }], &log);
        instance.members[0].member.stats.kills = 3;
        let board = instance.scoreboard().unwrap();
        assert_eq!((&board["match"], &board["map"], &board["mode"]), (&json!(plan.instance()), &json!("arena"), &json!("tdm")));
        assert_eq!(board["scores"], json!([0, 0]));
        let player = &board["players"][0];
        assert_eq!((&player["team"], &player["kills"], &player["playerKills"], &player["bot"]), (&json!("bravo"), &json!(3), &json!(0), &json!(false)));
    }

    #[tokio::test]
    async fn a_full_process_refuses_worlds_until_a_player_leaves() {
        let log = log("limit");
        let instances = Arc::new(Instances::new(1, 30, HitChecks::Block));
        let (outgoing, queue) = channel(1);
        let (_, inputs, _) = instances.join(WorldKind::Menu, 1, member(WorldKind::Menu, 1, &log), outgoing, log.clone()).await.unwrap();
        let (other, _other_queue) = channel(1);
        assert!(instances.join(WorldKind::Menu, 1, member(WorldKind::Menu, 2, &log), other.clone(), log.clone()).await.is_err());
        assert_eq!(instances.status()["running"][0]["members"], json!([1]));
        drop((queue, inputs));
        tokio::time::timeout(Duration::from_secs(1), async {
            while !instances.running.lock().unwrap().is_empty() { tokio::time::sleep(Duration::from_millis(5)).await; }
        }).await.expect("the world ends with its session");
        assert!(instances.join(WorldKind::Menu, 1, member(WorldKind::Menu, 3, &log), other, log).await.is_ok());
    }

    #[tokio::test]
    async fn native_supremo_completion_deploys_the_owned_field_before_timeout() {
        use crate::wire::{Message, message};
        let log = log("supremo-node-completion");
        let mut member = playing(1, &log);
        let build = member.build;
        let libertad = crate::content::get().faction(7).unwrap();
        let player = &mut member.gameplay.as_mut().unwrap().player;
        player.inventory.grant_skills(build, LOCAL_PLAYER, libertad.abilities[0], libertad.ultimate, &mut member.ids);

        let start = fixture!("season3-supremo-skill-start");
        let event = ClientEvent { stream_type: 3, message: Message::parse(&start).unwrap(), frame: start };
        assert_eq!(member.handle(&event, 1000).unwrap().0, "practice-skill-instance");
        let areas = |member: &Member, now| member.gameplay.as_ref().unwrap().player.abilities.healing_areas(now);
        assert!(areas(&member, 1499).is_empty());

        let done = message(build.events.skill_node_finished.unwrap(), &fixture!("season3-skill-node-finished-raw"));
        let event = ClientEvent { stream_type: 3, message: Message::parse(&done).unwrap(), frame: done };
        assert_eq!(member.handle(&event, 1500).unwrap().0, "skill-node-finished");
        assert_eq!(areas(&member, 1500)[0].remaining_ms, 10_000);
        assert!(member.handle(&event, 1501).is_none(), "a repeated completion does not restart the field");
        assert!(areas(&member, 11_500).is_empty());
    }

    #[tokio::test]
    async fn map_healing_volumes_heal_everyone_inside_without_credit() {
        use crate::game::match_world::{Placement, Plan};
        let build = crate::build::season3();
        let log = log("map-healing-volume");
        let mut members = Vec::new();
        let mut queues = Vec::new();
        for (conn, team) in [(1, 0), (2, 1)] {
            let mut member = playing(conn, &log);
            member.team = Some(if team == 0 { team::Team::Alpha } else { team::Team::Bravo });
            member.started -= Duration::from_secs(10);
            member.gameplay.as_mut().unwrap().plan = Some(Plan::admit(build, Id { low: 0, high: 7 }, Placement { party: false, searched: true, rating: None,
                id: "00000000-0000-0000-0000-000000000007".into(), map: "razia-s-realm".into(), mode: "tdm".into(), playlist: None,
                capacity: 2, roster_size: 2, roster_team_sizes: None, team, slot: 0 }).unwrap());
            let (outgoing, queue) = channel(64);
            queues.push(queue);
            members.push(Seat { member, outgoing, slot: conn as u64 - 1 });
        }
        let mut instance = instance(WorldKind::Match, None, members, &log);
        instance.share();
        // Player 1 stands in the central fountain, player 2 on the plaza beside it.
        for (index, position) in [(0, [254.43, 14.2, -756.08]), (1, [254.43, 14.2, -740.])] {
            let player = &mut instance.members[index].member.gameplay.as_mut().unwrap().player;
            player.position.position = position;
            player.health = 10.;
        }
        instance.area_heal();
        let health = |instance: &Instance, index: usize| instance.members[index].member.gameplay.as_ref().unwrap().player.health;
        let heal = instance.members[0].member.gameplay.as_ref().unwrap().area_healing[0].heal;
        assert_eq!((heal.heal_per_tick, heal.tick_ms), (4., 100), "SwarmHeal heals Skill006_healPerInterval every 0.1 s");
        // Its graph reads the rule's duration once, so the rule outlasts any stay; other players run the graph too.
        let now = instance.members[0].member.server_clock();
        let healing = instance.members[0].member.gameplay.as_ref().unwrap().area_healing[0];
        assert!(healing.claimed_until >= now + 3_600_000);
        let observed = healing.observed_status(now).expect("other players see the status");
        assert_eq!(observed.kind.status_script, Some(heal.status_script));
        assert!(observed.remaining_ms >= 3_600_000);
        assert_eq!(health(&instance, 0), 14.);
        assert_eq!(health(&instance, 1), 10., "outside the fountain");
        instance.members[0].member.started -= Duration::from_millis(500);
        instance.area_heal();
        assert_eq!(health(&instance, 0), 34.);
        assert_eq!(instance.members[0].member.stats.healing_done, 0, "a fountain credits nobody");
        instance.members[0].member.gameplay.as_mut().unwrap().player.position.position = [254.43, 14.2, -740.];
        instance.members[0].member.started -= Duration::from_millis(500);
        instance.area_heal();
        assert!(health(&instance, 0) <= 34. + 2. * 4., "the status runs out within its renewal window after leaving");
        assert!(instance.members[0].member.gameplay.as_ref().unwrap().area_healing.is_empty());
    }

    #[tokio::test]
    async fn map_damage_volumes_hurt_everyone_inside_until_they_leave() {
        use crate::game::match_world::{Placement, Plan};
        let build = crate::build::season3();
        let log = log("map-damage-volume");
        let (outgoing, _queue) = channel(256);
        let mut member = playing(1, &log);
        member.team = Some(team::Team::Alpha);
        member.started -= Duration::from_secs(10);
        member.gameplay.as_mut().unwrap().plan = Some(Plan::admit(build, Id { low: 0, high: 7 }, Placement { party: false, searched: true, rating: None,
            id: "00000000-0000-0000-0000-000000000007".into(), map: "esperanza".into(), mode: "escort".into(), playlist: None,
            capacity: 2, roster_size: 1, roster_team_sizes: None, team: 0, slot: 0 }).unwrap());
        let mut instance = instance(WorldKind::Match, None, vec![Seat { member, outgoing, slot: 0 }], &log);
        instance.share();
        let place = |instance: &mut Instance, position| instance.members[0].member.gameplay.as_mut().unwrap().player.position.position = position;
        let state = |instance: &Instance| {
            let gameplay = instance.members[0].member.gameplay.as_ref().unwrap();
            (gameplay.player.health, gameplay.combat_statuses.iter().filter(|status| status.graph.is_some()).count(), gameplay.combat_statuses.len())
        };
        let step = |instance: &mut Instance, ms| {
            instance.members[0].member.started -= Duration::from_millis(ms);
            instance.damage_volumes();
            instance.combat_fields();
        };
        let (gas, beside) = ([-1791.4, 0., 1187.], [-1791.4, 0., 1170.]);
        place(&mut instance, beside);
        step(&mut instance, 0);
        let (full, ..) = state(&instance);
        assert_eq!(state(&instance), (full, 0, 0));
        place(&mut instance, gas);
        step(&mut instance, 0);
        assert_eq!(state(&instance), (full - 10., 1, 1), "the status, its graph and the first tick");
        step(&mut instance, 100);
        assert_eq!(state(&instance).0, full - 10., "one tick per half second");
        step(&mut instance, 500);
        assert_eq!(state(&instance), (full - 20., 1, 1));
        place(&mut instance, beside);
        step(&mut instance, 500);
        assert_eq!(state(&instance), (full - 20., 0, 0), "leaving ends it");
        place(&mut instance, gas);
        for _ in 0..20 { step(&mut instance, 500); }
        assert_eq!(state(&instance), (0., 0, 0), "it kills, once");
        assert_eq!((instance.members[0].member.stats.deaths, instance.members[0].member.stats.kills), (1, 0));
    }

    #[tokio::test]
    async fn healing_and_blocking_score_their_intervals_with_savior_bonuses() {
        use crate::{content::{AreaHeal, Mechanic}, game::{player::Attacker, talents::AreaHealing}};
        let log = log("support-score");
        let mut members = Vec::new();
        let mut queues = Vec::new();
        for conn in 1..=3 {
            let mut member = playing(conn, &log);
            member.team = Some(if conn == 3 { team::Team::Bravo } else { team::Team::Alpha });
            member.started -= Duration::from_secs(10);
            let (outgoing, queue) = channel(64);
            queues.push(queue);
            members.push(Seat { member, outgoing, slot: conn as u64 - 1 });
        }
        let mut instance = instance(WorldKind::Match, None, members, &log);
        instance.share();
        let Some(Mechanic::DeployedNpc(remedio)) = crate::content::get().ability(Id::from_guid("2736EF8C5E3874D00004E7BEEE0A72DB").unwrap()).unwrap().mechanic else { panic!("El Remedio") };
        let heal: AreaHeal = remedio.area_heal.unwrap();
        // Player 1's device heals player 2 for fifteen ticks (60 HP -> 1 event at 50 HP interval).
        let heal_for = |instance: &mut Instance, healer: usize, under_fire: bool| {
            let member = &mut instance.members[1].member;
            let now = member.server_clock();
            let gameplay = member.gameplay.as_mut().unwrap();
            gameplay.player.health = 10.;
            gameplay.player.attackers = if under_fire { vec![Attacker { conn: 3, damage: 20, at: now }] } else { Vec::new() };
            gameplay.area_healing = vec![AreaHealing { heal, healer, instance: LOCAL_PLAYER, graph: Some(LOCAL_PLAYER), until: now + 1, claimed_until: now + 1,
                healed_until: now - 15 * heal.tick_ms, damage_sequence: gameplay.player.damage_sequence }];
            instance.area_heal();
        };
        let healed = 15. * heal.heal_per_tick;
        let events = (healed / 50.).floor() as i32;
        assert!(events > 0 && healed <= 90.);
        let score = |instance: &Instance, index: usize| instance.members[index].member.stats.score;
        heal_for(&mut instance, 2, false);
        assert_eq!(score(&instance, 1), 0, "healing oneself scores nothing");
        heal_for(&mut instance, 1, false);
        assert_eq!(score(&instance, 0), events * 25);
        heal_for(&mut instance, 1, true);
        assert_eq!(score(&instance, 0), events * 25 + events * (25 + 15), "Savior Healing for a teammate under fire");
        // Player 1 blocks 100 damage of player 3 after player 3 hit player 2.
        instance.credit_support(1, score_feedback::Kind::Blocking, 3, 100., instance.saved_teammate(0, 3));
        assert_eq!(score(&instance, 0), events * 65 + 2 * (10 + 15), "two Blocking events with Savior Blocking");
        assert!(!instance.saved_teammate(1, 3), "player 2 blocking the enemy who hit them saves no teammate");
    }

    #[tokio::test]
    async fn a_noclip_deals_no_damage_only_where_the_host_blocks_it_but_can_always_be_hit() {
        let log = log("noclip-lock");
        for (lock, flying, refused) in [(HitChecks::Log, true, false), (HitChecks::Block, true, true), (HitChecks::Block, false, false)] {
            let members = (1..=2).map(|conn| {
                let mut member = playing(conn, &log);
                member.team = Some(if conn == 2 { team::Team::Bravo } else { team::Team::Alpha });
                Seat { member, outgoing: channel(64).0, slot: conn as u64 - 1 }
            }).collect();
            let mut instance = instance(WorldKind::Match, None, members, &log);
            instance.instances = Arc::new(Instances::new(4, 30, HitChecks::Block).with_noclip_lock(lock));
            instance.share();
            let clock = instance.members[0].member.server_clock();
            let conduct = &mut instance.members[0].member.gameplay.as_mut().unwrap().conduct;
            conduct.heard(clock as i64, clock);
            conduct.footing(Some(true), [0.; 3], clock);
            if flying { conduct.footing(Some(false), [0., 14., 0.], clock); }
            let hit = || PlayerHit { origin: [0.; 3], impact: [0.; 3], part: TargetPart::Body, amount: 10., rewind: 0, melee: false, hard_headed: false };
            let health = |instance: &Instance, index: usize| instance.members[index].member.gameplay.as_ref().unwrap().player.health;
            let before = [health(&instance, 0), health(&instance, 1)];
            instance.damage_player(0, 1, Id::NULL, hit());
            instance.damage_player(1, 0, Id::NULL, hit());
            assert_eq!(health(&instance, 1) == before[1], refused, "{lock:?}, flying: {flying}");
            assert!(health(&instance, 0) < before[0], "the player themself can be hit");
            let counted = instance.members[0].member.gameplay.as_ref().unwrap().rejected_hits.get("noclip").copied();
            assert_eq!(counted, flying.then_some(1), "both modes count the hit");
        }
    }

    #[tokio::test]
    async fn a_highwaymen_kill_raises_the_rev_meter_without_replicating_its_bonuses() {
        use crate::{build::season3, content::items, game::player::Applied, wire::{Message, Reader}};
        let build = season3();
        let log = log("revved-kill");
        let mut members = Vec::new();
        let mut queues = Vec::new();
        for conn in 1..=2 {
            let mut member = playing(conn, &log);
            member.team = Some(if conn == 2 { team::Team::Bravo } else { team::Team::Alpha });
            member.gameplay.as_mut().unwrap().player.applied = Some(Applied { faction: 5, ability: items::BIOVIDA_BOOST, character: None });
            let (outgoing, queue) = channel(64);
            queues.push(queue);
            members.push(Seat { member, outgoing, slot: conn as u64 - 1 });
        }
        let mut instance = instance(WorldKind::Match, None, members, &log);
        instance.share();
        for queue in &mut queues { while queue.try_recv().is_ok() {} }
        instance.members[1].member.gameplay.as_mut().unwrap().player.health = 10.;
        let body = Message::parse(&fixture!("season3-m4a1-shot-input")).unwrap().body;
        let action = input::decode(build, &body, LOCAL_PLAYER, None).unwrap().weapon_actions.remove(0);
        instance.damage_player(0, 1, action.item_type, PlayerHit { origin: [0.; 3], impact: [0.; 3], part: TargetPart::Body, amount: 10., rewind: 0, melee: false, hard_headed: false });
        assert_eq!(instance.members[0].member.gameplay.as_ref().unwrap().player.revved_kills, 1);
        let mut frames = crate::wire::FrameReader::default();
        while let Ok((_, bytes)) = queues[0].try_recv() { frames.push(&bytes); }
        let snapshots: Vec<_> = std::iter::from_fn(|| frames.next_frame().unwrap()).map(|frame| Message::parse(&frame).unwrap())
            .filter(|message| message.opcode == build.events.health_snapshot).map(|message| {
                let mut r = Reader::new(&message.body);
                (r.uint().unwrap(), r.byte().unwrap(), r.uint().unwrap())
            }).collect();
        // The kill itself (mask 0x14) lets the client's talent script raise the meter and its bonuses. Attribute
        // bonuses (part 1) for the shooter would add to those.
        assert_eq!(snapshots.iter().filter(|(_, part, mask)| (*part, *mask) == (2, 0x14)).count(), 1);
        let shooter = instance.members[0].member.ids.index(LOCAL_PLAYER).unwrap();
        assert!(!snapshots.iter().any(|&(entity, part, _)| entity == shooter && part & 1 != 0), "{snapshots:?}");
    }

    #[tokio::test]
    async fn player_kills_credit_native_charge_to_the_killer_and_both_assist_types() {
        use crate::{build::season3, content::items, game::{abilities::Abilities, player::{Applied, Attacker}}, wire::Message};
        let build = season3();
        let log = log("combat-ultimate-charge");
        let mut members = Vec::new();
        let mut queues = Vec::new();
        for conn in 1..=4 {
            let mut member = playing(conn, &log);
            member.team = Some(if conn == 4 { team::Team::Bravo } else { team::Team::Alpha });
            let player = &mut member.gameplay.as_mut().unwrap().player;
            player.applied = Some(Applied { faction: 7, ability: items::BIOVIDA_BOOST, character: None });
            player.abilities = Abilities::new(None);
            player.inventory.grant_skills(build, LOCAL_PLAYER, items::BIOVIDA_BOOST, crate::content::get().faction(7).unwrap().ultimate, &mut member.ids);
            let (outgoing, queue) = channel(64);
            queues.push(queue);
            members.push(Seat { member, outgoing, slot: conn as u64 - 1 });
        }
        let mut instance = instance(WorldKind::Match, None, members, &log);
        instance.share();
        for queue in &mut queues { while queue.try_recv().is_ok() {} }
        let victim = &mut instance.members[3].member;
        let now = victim.server_clock();
        let player = &mut victim.gameplay.as_mut().unwrap().player;
        player.health = 10.;
        player.attackers = vec![Attacker { conn: 2, damage: 30, at: now }, Attacker { conn: 3, damage: 80, at: now }];
        // The victim has just shot the shooter's teammate (connection 2): the kill saves them.
        let teammate = &mut instance.members[1].member;
        let now = teammate.server_clock();
        teammate.gameplay.as_mut().unwrap().player.attackers.push(Attacker { conn: 4, damage: 25, at: now });
        let body = Message::parse(&fixture!("season3-m4a1-shot-input")).unwrap().body;
        let action = input::decode(build, &body, LOCAL_PLAYER, None).unwrap().weapon_actions.remove(0);
        instance.damage_player(0, 3, action.item_type, PlayerHit { origin: [0.; 3], impact: [0.; 3], part: TargetPart::Body, amount: 10., rewind: 0, melee: false, hard_headed: false });
        for (index, amount) in [(0, 100), (1, 50), (2, 50), (3, 0)] {
            let expected = Message::parse(&super::super::events::ultimate_snapshot(build, LOCAL_PLAYER, amount, &instance.members[index].member.ids)).unwrap();
            let mut frames = crate::wire::FrameReader::default();
            while let Ok((_, bytes)) = queues[index].try_recv() { frames.push(&bytes); }
            let sent = std::iter::from_fn(|| frames.next_frame().unwrap()).map(|frame| Message::parse(&frame).unwrap()).collect::<Vec<_>>();
            if amount > 0 { assert!(sent.contains(&expected), "combat reward for player {}", index + 1); }
            let death = sent.iter().find(|event| event.opcode == build.events.death_info).unwrap();
            let mut r = crate::wire::Reader::new(&death.body);
            r.uint().unwrap(); // Record ID.
            for _ in 0..2 {
                assert_eq!(r.byte().unwrap(), 2);
                r.string(63).unwrap();
            }
            r.finite_vec3().unwrap();
            assert_eq!((r.int().unwrap(), r.int().unwrap()), (0, 1), "all recipients get the actual killer and victim teams");
        }
        assert_eq!(instance.members[0].member.stats.kills, 1);
        assert_eq!(instance.members[0].member.stats.player_kills, 1);
        assert_eq!(instance.scoreboard(), None, "this world runs no match");
        assert_eq!(instance.members[1].member.stats.assists, 1);
        let kill_assister = &instance.members[2].member.stats;
        assert_eq!((kill_assister.kills, kill_assister.player_kills, kill_assister.assists), (1, 1, 0), "a Kill Assist is a kill");
        assert_eq!(instance.members[0].member.stats.savior_kills, 1);
        assert_eq!(instance.members[0].member.stats.score, 150, "a Kill and its Savior bonus");
        let teammate = &mut instance.members[1].member;
        teammate.started -= Duration::from_millis(SAVIOR_WINDOW_MS + 1);
        assert!(!instance.saved_teammate(0, 4), "an older hit saves no one");
        assert!(!instance.saved_teammate(3, 4), "an enemy's teammates are not saved by the shooter's team");
    }

    #[tokio::test]
    async fn proximity_heal_heals_friendly_players_near_a_healer_until_they_leave() {
        use super::super::{player::Applied, talents::PROXIMITY_TICK_MS, team::Team};
        let log = log("proximity-heal");
        let mut members = Vec::new();
        let mut queues = Vec::new();
        for (conn, team, x) in [(1, Team::Alpha, 0.), (2, Team::Alpha, 4.), (3, Team::Bravo, 2.)] {
            let mut member = playing(conn, &log);
            member.team = Some(team);
            member.started -= Duration::from_secs(10);
            let player = &mut member.gameplay.as_mut().unwrap().player;
            player.position.position = [x, 0., 0.];
            player.health = 50.;
            if conn == 1 { player.applied = Some(Applied { faction: 3, ..player.applied.unwrap() }); }
            let (outgoing, queue) = channel(64);
            queues.push(queue);
            members.push(Seat { member, outgoing, slot: conn as u64 - 1 });
        }
        let mut instance = instance(WorldKind::Practice, None, members, &log);
        let healing = |instance: &Instance, index: usize| instance.members[index].member.gameplay.as_ref().unwrap().proximity_healing;
        let health = |instance: &Instance, index: usize| instance.members[index].member.gameplay.as_ref().unwrap().player.health;
        instance.proximity_heal();
        assert_eq!(healing(&instance, 0).unwrap().source, 1, "the healer heals itself");
        assert_eq!(healing(&instance, 1).unwrap().source, 1);
        assert!(healing(&instance, 2).is_none(), "enemies are not healed");
        for index in 0..2 {
            instance.members[index].member.gameplay.as_mut().unwrap().proximity_healing.as_mut().unwrap().healed_until -= 3 * PROXIMITY_TICK_MS;
        }
        instance.proximity_heal();
        assert_eq!((health(&instance, 0), health(&instance, 1), health(&instance, 2)), (53., 53., 50.));
        for guid in ["271647AA623A91630002DF77126361F6", "2736EF8C5E3874D00004E7BEEE0A72DB", "D67852696238E74E0002BB4D2BB8C7B7"] {
            use crate::content::Mechanic;
            let heal = match crate::content::get().ability(Id::from_guid(guid).unwrap()).unwrap().mechanic.unwrap() {
                Mechanic::ThrownScript(skill) => skill.area_heal.unwrap(),
                Mechanic::DeployedNpc(skill) => skill.area_heal.unwrap(),
                Mechanic::DeployedField(skill) => match skill.effect {
                    crate::content::FieldEffect::Healing { area_heal, .. } => area_heal,
                    _ => panic!("Supremo heals"),
                },
                _ => unreachable!(),
            };
            let member = &mut instance.members[1].member;
            let now = member.server_clock();
            let gameplay = member.gameplay.as_mut().unwrap();
            gameplay.proximity_healing.as_mut().unwrap().healed_until -= PROXIMITY_TICK_MS;
            gameplay.area_healing.push(super::super::talents::AreaHealing { heal, healer: 1, instance: LOCAL_PLAYER, graph: None,
                until: now + heal.duration_ms, claimed_until: now + heal.duration_ms, healed_until: now, damage_sequence: gameplay.player.damage_sequence });
            instance.proximity_heal();
            assert!(healing(&instance, 1).is_none(), "active {guid} ends the passive, including a due heal tick");
            assert_eq!(health(&instance, 1), 53.);
            instance.members[1].member.gameplay.as_mut().unwrap().area_healing.clear();
            instance.proximity_heal();
            assert_eq!(healing(&instance, 1).unwrap().source, 1, "the passive resumes when the status ends");
            assert_eq!(health(&instance, 1), 53., "suppressed time does not accumulate healing");
        }
        instance.members[1].member.gameplay.as_mut().unwrap().player.position.position = [10., 0., 0.];
        instance.proximity_heal();
        assert!(healing(&instance, 1).is_none(), "leaving the healer's radius ends the effect");
    }

    #[tokio::test]
    async fn independent_heals_coexist_and_damage_cancels_biovida_even_after_other_healing() {
        use crate::{build::season3, content::{items, Mechanic}, wire::Message};
        let log = log("independent-area-heals");
        let mut member = playing(1, &log);
        member.started -= Duration::from_secs(10);
        let now = member.server_clock();
        let mut request = input::decode(season3(), &Message::parse(&fixture!("season3-biovida-throw-input")).unwrap().body,
            LOCAL_PLAYER, None).unwrap().throws.remove(0);
        request.end.position = [0.; 3];
        let remedio_id = Id::from_guid("2736EF8C5E3874D00004E7BEEE0A72DB").unwrap();
        let Some(Mechanic::DeployedNpc(remedio)) = crate::content::get().ability(remedio_id).unwrap().mechanic else { panic!("Remedio") };
        // The canister has just landed.
        let mut deployment = super::super::skills::Deployment::accepted(&request, remedio, remedio_id, request.input_clock,
            now - remedio.spawn_delay_ms - request.end.elapsed_ms as u64, Id { low: 0x250, ..LOCAL_PLAYER }, Id { low: 0x251, ..LOCAL_PLAYER });
        member.ids.add(&deployment.npc_resources()); member.ids.add(&[deployment.instance, deployment.entity]);
        deployment.update(LOCAL_PLAYER, now, 0, season3(), &member.ids);
        deployment.update(LOCAL_PLAYER, now, 0, season3(), &member.ids);
        let player = &mut member.gameplay.as_mut().unwrap().player;
        player.position.position = [0.; 3]; player.health = 50.;
        player.abilities.deployment = Some(deployment);
        player.abilities.start_impact(super::super::skills::Grenade::ability(&request, items::thrown_script(), items::BIOVIDA_BOOST,
            request.input_clock, now));
        let (outgoing, _queue) = channel(64);
        let mut instance = instance(WorldKind::Practice, None, vec![Seat { member, outgoing, slot: 0 }], &log);
        instance.area_heal();
        let gameplay = instance.members[0].member.gameplay.as_mut().unwrap();
        assert_eq!(gameplay.area_healing.len(), 2, "Remedio does not mask Biovida");
        assert_eq!(gameplay.player.health, 56., "each status contributes its own tick");
        gameplay.player.take_damage(season3(), 2., now);
        gameplay.player.heal(season3(), 2.);
        instance.area_heal();
        let gameplay = instance.members[0].member.gameplay.as_ref().unwrap();
        assert_eq!(gameplay.area_healing.len(), 1);
        assert_eq!(gameplay.area_healing[0].heal, remedio.area_heal.unwrap());
        let supremo_id = Id::from_guid("D67852696238E74E0002BB4D2BB8C7B7").unwrap();
        let Some(Mechanic::DeployedField(supremo)) = crate::content::get().ability(supremo_id).unwrap().mechanic else { panic!("Supremo") };
        let mut field = super::super::skills::Field::accepted(supremo_id, supremo, Id { low: 0x252, ..LOCAL_PLAYER }, [0.; 3], now);
        field.deploy(now);
        instance.members[0].member.gameplay.as_mut().unwrap().player.abilities.field = Some(field);
        instance.area_heal();
        let gameplay = instance.members[0].member.gameplay.as_ref().unwrap();
        assert_eq!(gameplay.area_healing.len(), 2, "Supremo can raise maximum health while Remedio is active");
        assert_eq!(gameplay.player.health, 200.);
        instance.members[0].member.gameplay.as_mut().unwrap().player.abilities.field = None;
        // Use the status deadline directly; the member's clock need not advance in this test.
        let gameplay = instance.members[0].member.gameplay.as_mut().unwrap();
        let crate::content::FieldEffect::Healing { area_heal, .. } = supremo.effect else { panic!("Supremo heals"); };
        gameplay.area_healing.iter_mut().find(|status| status.heal == area_heal).unwrap().until = 0;
        instance.area_heal();
        assert_eq!(instance.members[0].member.gameplay.as_ref().unwrap().player.health, 100.);
    }

    #[tokio::test]
    async fn supremo_boost_status_reaches_hostile_observers_and_ends_on_exit() {
        use super::super::team::Team::{Alpha, Bravo};
        use crate::content::Mechanic;
        let (mut instance, mut queues) = lockout_world(&[(1, Alpha, 0.), (2, Alpha, 3.), (3, Bravo, 4.)], 0);
        let item = Id::from_guid("D67852696238E74E0002BB4D2BB8C7B7").unwrap();
        let Some(Mechanic::DeployedField(config)) = crate::content::get().ability(item).unwrap().mechanic else { panic!("Supremo") };
        let caster = &mut instance.members[0].member;
        let now = caster.server_clock();
        let mut field = super::super::skills::Field::accepted(item, config, Id { low: 0x320, ..LOCAL_PLAYER }, [0.; 3], now);
        field.deploy(now);
        caster.gameplay.as_mut().unwrap().player.abilities.field = Some(field);
        instance.share();
        for queue in &mut queues { opcodes(queue); }

        let opcode = crate::build::season3().events.talent_rule.unwrap();
        instance.area_heal();
        let patient = &mut instance.members[1].member;
        let gameplay = patient.gameplay.as_mut().unwrap();
        assert_eq!(gameplay.player.shown_health(), 200);
        assert_eq!(opcodes(&mut queues[2]).into_iter().filter(|&op| op == opcode).count(), 2,
            "the enemy sees the status on both boosted players");
        assert!(instance.members[2].member.gameplay.as_ref().unwrap().area_healing.is_empty());

        let patient = instance.members[1].member.gameplay.as_mut().unwrap();
        patient.player.position.position = [20., 0., 0.];
        patient.area_healing[0].until = 0;
        instance.area_heal();
        assert_eq!(instance.members[1].member.gameplay.as_ref().unwrap().player.shown_health(), 100);
        assert_eq!(opcodes(&mut queues[2]).into_iter().filter(|&op| op == opcode).count(), 1,
            "only the departing player's status ends on the enemy client");
    }

    #[tokio::test]
    async fn reaching_full_health_does_not_let_the_same_biovida_area_apply_again() {
        use crate::{build::season3, content::items, wire::Message};
        let log = log("biovida-once");
        let mut member = playing(1, &log);
        member.started -= Duration::from_secs(10);
        let now = member.server_clock();
        let request = input::decode(season3(), &Message::parse(&fixture!("season3-biovida-throw-input")).unwrap().body,
            LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let player = &mut member.gameplay.as_mut().unwrap().player;
        player.health = 99.;
        player.abilities.start_impact(super::super::skills::Grenade::ability(&request, items::thrown_script(), items::BIOVIDA_BOOST,
            request.input_clock, now));
        let (outgoing, _queue) = channel(64);
        let mut instance = instance(WorldKind::Practice, None, vec![Seat { member, outgoing, slot: 0 }], &log);
        instance.area_heal();
        let gameplay = instance.members[0].member.gameplay.as_mut().unwrap();
        assert_eq!(gameplay.player.health, 100.);
        assert!(gameplay.area_healing.is_empty());
        gameplay.player.take_damage(season3(), 20., now);
        instance.area_heal();
        let gameplay = instance.members[0].member.gameplay.as_ref().unwrap();
        assert_eq!(gameplay.player.health, 80.);
        assert!(gameplay.area_healing.is_empty(), "one application per area survives an early full-health end");
    }

    #[tokio::test]
    async fn an_area_heal_reaches_friendly_players_around_its_user_and_outlasts_its_graph() {
        use super::super::team::Team;
        use crate::content::items;
        let log = log("area-heal");
        let thrown = items::thrown_script();
        let mut members = Vec::new();
        let mut queues = Vec::new();
        for (conn, team, x) in [(1, Team::Alpha, 0.), (2, Team::Alpha, 9.), (3, Team::Bravo, 2.), (4, Team::Alpha, 11.)] {
            let mut member = playing(conn, &log);
            member.team = Some(team);
            member.started -= Duration::from_secs(10);
            let player = &mut member.gameplay.as_mut().unwrap().player;
            player.position.position = [x, 0., 0.];
            player.health = 50.;
            let (outgoing, queue) = channel(64);
            queues.push(queue);
            members.push(Seat { member, outgoing, slot: conn as u64 - 1 });
        }
        let frame = crate::wire::Message::parse(&fixture!("season3-biovida-throw-input")).unwrap();
        let request = super::super::input::decode(crate::build::season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let now = members[0].member.server_clock();
        members[0].member.gameplay.as_mut().unwrap().player.abilities.start_impact(
            super::super::skills::Grenade::ability(&request, thrown, items::BIOVIDA_BOOST, request.input_clock, now.saturating_sub(10)));
        let mut instance = instance(WorldKind::Practice, None, members, &log);
        let healing = |instance: &Instance, index: usize| instance.members[index].member.gameplay.as_ref().unwrap().area_healing.first().copied();
        let health = |instance: &Instance, index: usize| instance.members[index].member.gameplay.as_ref().unwrap().player.health;
        instance.area_heal();
        assert!(healing(&instance, 0).is_some(), "the user heals itself");
        assert!(healing(&instance, 1).is_some());
        assert!(healing(&instance, 2).is_none(), "enemies are not healed");
        assert!(healing(&instance, 3).is_none(), "the area ends at its radius");
        assert_eq!((health(&instance, 0), health(&instance, 1)), (52., 52.), "the timer ticks as it starts");
        assert!(healing(&instance, 0).unwrap().graph.is_none(), "the graph waits for the client to process the rule");
        instance.area_heal();
        assert!(healing(&instance, 0).unwrap().graph.is_some());
        instance.members[0].member.gameplay.as_mut().unwrap().player.take_damage(crate::build::season3(), 12., now);
        instance.area_heal();
        assert!(healing(&instance, 0).is_none(), "damage cancels the status");
        assert!(instance.members[0].member.gameplay.as_ref().unwrap().applied_healing_areas.len() == 1);
        instance.area_heal();
        assert!(healing(&instance, 0).is_none(), "the same area cannot apply it again");
        assert_eq!(health(&instance, 0), 40.);
        instance.members[0].member.gameplay.as_mut().unwrap().applied_healing_areas.clear();
        instance.area_heal();
        assert!(healing(&instance, 0).is_some());
        instance.members[0].member.gameplay.as_mut().unwrap().player.abilities.grenades.clear();
        instance.members[1].member.gameplay.as_mut().unwrap().area_healing.first_mut().unwrap().healed_until -= 3 * thrown.area_heal.unwrap().tick_ms;
        instance.area_heal();
        assert_eq!(health(&instance, 1), 58., "the status outlasts the graph");
        let member = &mut instance.members[1].member;
        member.gameplay.as_mut().unwrap().area_healing.first_mut().unwrap().until = member.server_clock();
        instance.area_heal();
        assert!(healing(&instance, 1).is_none(), "the status expires");
        let member = &mut instance.members[1].member;
        let rule_instance = Id { low: 0x300, high: LOCAL_PLAYER.high };
        member.ids.add(&[rule_instance]);
        let healing_status = super::super::talents::AreaHealing { heal: thrown.area_heal.unwrap(), healer: 1, instance: rule_instance,
            graph: None, until: member.server_clock() + 1000, claimed_until: member.server_clock() + 1000, healed_until: member.server_clock() - 500, damage_sequence: 0 };
        let gameplay = member.gameplay.as_mut().unwrap();
        gameplay.area_healing = vec![healing_status];
        gameplay.player.health = 0.;
        instance.area_heal();
        assert_eq!(health(&instance, 1), 0., "a dead player is not healed back to life");
        assert!(healing(&instance, 1).is_none());
        let bonus = crate::content::HealthBonus { attribute: Id { low: 0x301, high: LOCAL_PLAYER.high }, amount: 100 };
        let member = &mut instance.members[1].member;
        member.ids.add(&[bonus.attribute]);
        let now = member.server_clock();
        let ids = member.ids.clone();
        let player = &mut member.gameplay.as_mut().unwrap().player;
        player.health = 30.;
        player.set_health_bonus(crate::build::season3(), bonus, 100, &ids, now);
        assert_eq!(player.health, 200., "a raised maximum fills at once");
        assert!(!player.heal(crate::build::season3(), 50.), "healing stops at the raised maximum");
        player.set_health_bonus(crate::build::season3(), bonus, 0, &ids, now);
        assert_eq!(player.health, 100., "leaving takes the bonus along");
        instance.members[0].member.gameplay.as_mut().unwrap().player.health = 99.9;
        instance.members[0].member.gameplay.as_mut().unwrap().area_healing.first_mut().unwrap().healed_until -= thrown.area_heal.unwrap().tick_ms;
        instance.area_heal();
        assert!(healing(&instance, 0).is_none(), "full health ends the status");
    }

    #[tokio::test]
    async fn renewing_heals_keep_the_buff_for_the_field_lifetime_but_end_on_leaving() {
        use crate::{build::season3, content::{items, Mechanic}, wire::{FrameReader, Message, Reader}};
        let log = log("renewing-heal-feedback");
        let mut member = playing(1, &log);
        member.started -= Duration::from_secs(10);
        let now = member.server_clock();
        let Some(Mechanic::DeployedNpc(remedio)) = crate::content::get().ability(
            Id::from_guid("2736EF8C5E3874D00004E7BEEE0A72DB").unwrap()).unwrap().mechanic else { panic!("El Remedio") };
        let heal = remedio.area_heal.unwrap();
        let request = input::decode(season3(), &Message::parse(&fixture!("season3-biovida-throw-input")).unwrap().body,
            LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let mut field = super::super::skills::Grenade::ability(&request, items::thrown_script(), items::BIOVIDA_BOOST,
            request.input_clock, now);
        field.area_heal = Some(heal);
        let player = &mut member.gameplay.as_mut().unwrap().player;
        player.position.position = [0.; 3];
        player.health = 100.;
        player.abilities.start_impact(field);
        let (outgoing, mut queue) = channel(64);
        let mut instance = instance(WorldKind::Practice, None, vec![Seat { member, outgoing, slot: 0 }], &log);
        instance.area_heal();
        let mut frames = FrameReader::default();
        while let Ok((_, bytes)) = queue.try_recv() { frames.push(&bytes); }
        let rule = std::iter::from_fn(|| frames.next_frame().unwrap()).map(|bytes| Message::parse(&bytes).unwrap())
            .find(|frame| Some(frame.opcode) == season3().events.talent_rule).unwrap();
        let mut r = Reader::new(&rule.body);
        assert_eq!(r.uint().unwrap(), 1);
        for _ in 0..6 { r.uint().unwrap(); }
        assert!(!r.boolean().unwrap());
        assert_eq!(r.int().unwrap(), 0);
        assert_eq!(r.int().unwrap(), 1);
        assert_eq!(r.uint().unwrap(), 1);
        r.uint().unwrap();
        let feedback_ms = r.i64().unwrap();
        assert!(feedback_ms > 1900, "the buff covers the field, instead of expiring after 200 ms");
        r.finish().unwrap();
        let member = &instance.members[0].member;
        let healing = member.gameplay.as_ref().unwrap().area_healing[0];
        assert!(healing.until <= member.server_clock() + heal.duration_ms, "gameplay still uses the short lease");
        instance.area_heal();
        assert!(instance.members[0].member.gameplay.as_ref().unwrap().area_healing[0].graph.is_some());
        while queue.try_recv().is_ok() {}
        let member = &mut instance.members[0].member;
        member.gameplay.as_mut().unwrap().player.abilities.grenades.clear();
        member.gameplay.as_mut().unwrap().area_healing.first_mut().unwrap().until = member.server_clock();
        instance.area_heal();
        assert!(instance.members[0].member.gameplay.as_ref().unwrap().area_healing.is_empty());
        assert!(opcodes(&mut queue).contains(&season3().events.skill_stop));
    }

    fn lockout_world(positions: &[(usize, super::super::team::Team, f32)], elapsed_ms: u64) -> (Instance, Vec<Receiver<Outgoing>>) {
        use crate::content::{items, Mechanic};
        let log = log("lockout");
        let lockout_id = Id::from_guid("93D3086562A757CD0005BD94011DEAC6").unwrap();
        let Some(Mechanic::DeployedField(lockout)) = crate::content::get().ability(lockout_id).unwrap().mechanic else { panic!("Lockout") };
        let (mut members, mut queues) = (Vec::new(), Vec::new());
        for &(conn, team, x) in positions {
            let mut member = playing(conn, &log);
            member.team = Some(team);
            member.started -= Duration::from_secs(60);
            let player = &mut member.gameplay.as_mut().unwrap().player;
            player.position.position = [x, 0., 0.];
            let (outgoing, queue) = channel(64);
            queues.push(queue);
            members.push(Seat { member, outgoing, slot: conn as u64 - 1 });
        }
        let now = members[0].member.server_clock();
        let caster = &mut members[0].member.gameplay.as_mut().unwrap().player.abilities;
        caster.field = Some(super::super::skills::Field::accepted(lockout_id, lockout, Id { low: 0x300, ..LOCAL_PLAYER }, [0.; 3], now - elapsed_ms));
        // Every other player stands beside a linked Mag Barrier of their own, 5 m further out.
        let request = input::decode(crate::build::season3(), &crate::wire::Message::parse(&fixture!("season3-barrier-throw-input")).unwrap().body,
            LOCAL_PLAYER, None).unwrap().throws.remove(0);
        for seat in members.iter_mut().skip(1) {
            let member = &mut seat.member;
            let at = member.gameplay.as_ref().unwrap().player.position.position;
            let mut request = request.clone();
            request.end.position = [at[0] + 5., 0., 0.];
            let now = member.server_clock();
            let mut deployment = super::super::skills::Deployment::accepted(&request, items::deployed_npc(), items::MAG_BARRIER,
                request.input_clock, now, Id { low: 0x310, ..LOCAL_PLAYER }, Id { low: 0x311, ..LOCAL_PLAYER });
            member.ids.add(&deployment.npc_resources()); member.ids.add(&[deployment.instance, deployment.entity]);
            deployment.update(LOCAL_PLAYER, now + 100_000, 0, crate::build::season3(), &member.ids);
            deployment.update(LOCAL_PLAYER, now + 100_001, 0, crate::build::season3(), &member.ids);
            member.gameplay.as_mut().unwrap().player.abilities.deployment = Some(deployment);
        }
        (instance(WorldKind::Practice, None, members, &log), queues)
    }

    fn disruption(instance: &Instance, index: usize) -> Option<super::super::talents::Disruption> {
        instance.members[index].member.gameplay.as_ref().unwrap().disruption
    }

    #[tokio::test]
    async fn lockout_stuns_hostile_wolves_drones_once_and_preserves_allies() {
        use super::super::team::Team::{Alpha, Bravo};
        for guid in ["3AB3094D62EC7C86000492DBA7C3C2B2", "2705146762F33EE90002FC1610ACC35B"] {
            let (mut instance, _queues) = lockout_world(&[(1, Alpha, 0.), (2, Bravo, 5.), (3, Alpha, 5.)], 1200);
            let build = crate::build::season3();
            let ability = crate::content::get().ability(Id::from_guid(guid).unwrap()).unwrap();
            let Some(crate::content::Mechanic::DeployedNpc(npc)) = ability.mechanic else { panic!("drone") };
            let frame = crate::wire::Message::parse(&fixture!("season3-stolas-throw-input")).unwrap();
            let mut request = input::decode(build, &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
            request.end.elapsed_ms = 0;
            request.end.position = [5., 0., 0.];
            for seat in instance.members.iter_mut().skip(1) {
                let member = &mut seat.member;
                let now = member.server_clock();
                let mut device = super::super::skills::Deployment::accepted(&request, npc, ability.item, request.input_clock, now - 2000 - npc.spawn_delay_ms,
                    Id { low: 0x401, ..LOCAL_PLAYER }, Id { low: 0x402, ..LOCAL_PLAYER });
                member.ids.add(&device.npc_resources()); member.ids.add(&device.graph_ids());
                device.update(LOCAL_PLAYER, now - 2000, 0, build, &member.ids);
                device.update(LOCAL_PLAYER, now - 1999, 0, build, &member.ids);
                member.gameplay.as_mut().unwrap().player.abilities.deployment = Some(device);
            }
            instance.lockout();
            let now = instance.members[1].member.server_clock();
            let device = instance.members[1].member.gameplay.as_ref().unwrap().player.abilities.deployment.unwrap();
            assert!(device.alive());
            assert!(device.standing_turret(now).is_none() && device.legion(now).is_none());
            let ally = instance.members[2].member.gameplay.as_ref().unwrap().player.abilities.deployment.unwrap();
            assert!(ally.standing_turret(now).is_some() || ally.legion(now).is_some());
            instance.members[1].member.started -= Duration::from_millis(100);
            instance.lockout();
            assert_eq!(instance.members[1].member.gameplay.as_ref().unwrap().player.abilities.deployment, Some(device), "a sweep does not extend the same drone's stun each tick");
        }
    }

    #[tokio::test]
    async fn purifier_requires_a_paid_fire_start_and_burn_cannot_cross_respawn() {
        use super::super::{skills::{EquippedSkill, fire::FireRequest}, team::Team::{Alpha, Bravo}};
        let (mut instance, _queues) = lockout_world(&[(1, Alpha, 0.), (2, Bravo, 5.), (3, Alpha, 5.), (4, Bravo, 20.)], 0);
        let member = &mut instance.members[0].member;
        let now = member.server_clock();
        let player = &mut member.gameplay.as_mut().unwrap().player;
        let faction = crate::content::get().faction(0).unwrap();
        player.inventory.grant_skills(member.build, LOCAL_PLAYER, faction.abilities[0], faction.ultimate, &mut member.ids);
        let item = player.inventory.skill_items().unwrap()[0].0;
        let Some(crate::content::Mechanic::EquippedTimed(timed)) = crate::content::get().ability(faction.ultimate).unwrap().mechanic else { panic!("Purifier"); };
        player.abilities.field = None;
        player.abilities.equipped = Some(EquippedSkill::accepted(item, Id { low: 0x350, ..LOCAL_PLAYER }, timed, now, Id::NULL));
        let request = FireRequest { weapon: faction.ultimate, firing: true, direction: Some([1., 0., 0.]) };
        player.abilities.on_fire(member.build, request, &player.inventory, now).unwrap();
        instance.flames();
        let health = |world: &Instance, index: usize| world.members[index].member.gameplay.as_ref().unwrap().player.shown_health();
        assert_eq!(health(&instance, 1), 100, "a switch without ammunition deals no damage");
        instance.members[0].member.gameplay.as_mut().unwrap().player.abilities.fired(item, now);
        instance.flames();
        assert_eq!(health(&instance, 1), 70);
        assert_eq!(health(&instance, 2), 100, "allies are excluded");
        assert_eq!(health(&instance, 3), 100, "range is authoritative");
        instance.flames();
        assert_eq!(health(&instance, 1), 70, "input and tick frequency cannot multiply flame damage");
        let member = &mut instance.members[0].member;
        let player = &mut member.gameplay.as_mut().unwrap().player;
        player.abilities.on_fire(member.build, FireRequest { firing: false, ..request }, &player.inventory, now).unwrap();
        let target = &mut instance.members[1].member;
        target.gameplay.as_mut().unwrap().burning.as_mut().unwrap().next_tick = target.server_clock();
        instance.flames();
        assert_eq!(health(&instance, 1), 60, "afterburn continues after releasing fire");
        let target = instance.members[1].member.gameplay.as_mut().unwrap();
        target.player.incarnation += 1;
        target.burning.as_mut().unwrap().next_tick = 0;
        instance.flames();
        assert_eq!(health(&instance, 1), 60);
        assert!(instance.members[1].member.gameplay.as_ref().unwrap().burning.is_none());
    }

    #[tokio::test]
    async fn an_afterburn_kill_gives_the_gun_its_weapon_xp() {
        use super::super::team::Team::{Alpha, Bravo};
        let (mut instance, _queues) = lockout_world(&[(1, Alpha, 0.), (2, Bravo, 5.)], 0);
        instance.share();
        instance.members[0].member.world.kind = WorldKind::Match;
        let talent = Id::from_guid("271647AA61FB81410009788458411A87").unwrap();
        let gun = Id::from_guid("6ACD23B05EDFC6A500033109DC46488C").unwrap();
        instance.ignite(0, 1, talent, gun, [0.; 3], 500, 500, 3000);
        instance.members[1].member.gameplay.as_mut().unwrap().burning.as_mut().unwrap().next_tick = 0;
        instance.flames();
        assert_eq!(instance.members[0].member.stats.kills, 1);
        assert!(instance.members[0].member.match_weapon_xp.get(&gun).is_some_and(|&xp| xp > 0));
    }

    fn device_stands(instance: &Instance, index: usize) -> bool {
        instance.members[index].member.gameplay.as_ref().unwrap().player.abilities.deployment.unwrap().alive()
    }

    #[tokio::test]
    async fn a_spiderbot_follows_its_controller_and_its_area_disrupts_hostile_players_and_devices() {
        use super::super::team::Team::{Alpha, Bravo};
        let events = &crate::build::season3().events;
        // The bot lands at x = 11: the second enemy is 5 m from it with a device on it; the others are out of the 10 m area.
        let (mut instance, mut queues) = lockout_world(&[(1, Alpha, 0.), (2, Bravo, 40.), (3, Bravo, 6.), (4, Bravo, 30.)], 0);
        instance.share();
        let spiderbot = Id::from_guid("93D3086562B5BA440011B9FB1942B98B").unwrap();
        let Some(crate::content::Mechanic::DeployedNpc(npc)) = crate::content::get().ability(spiderbot).unwrap().mechanic else { panic!("Spiderbot") };
        let mut request = input::decode(crate::build::season3(), &crate::wire::Message::parse(&fixture!("season3-spiderbot-throw-input")).unwrap().body,
            LOCAL_PLAYER, None).unwrap().throws.remove(0);
        // It lands on enemy 3's device (their own spot plus 5 m).
        request.end.position = [11., 0., 0.];
        let member = &mut instance.members[0].member;
        let now = member.server_clock();
        let mut bot = super::super::skills::Deployment::accepted(&request, npc, spiderbot, request.input_clock, now,
            Id { low: 0x320, ..LOCAL_PLAYER }, Id { low: 0x321, ..LOCAL_PLAYER });
        member.ids.add(&bot.npc_resources()); member.ids.add(&bot.graph_ids());
        bot.update(LOCAL_PLAYER, now + 100_000, 0, crate::build::season3(), &member.ids);
        bot.update(LOCAL_PLAYER, now + 100_001, 0, crate::build::season3(), &member.ids);
        bot.restart_animation(now - 2000);
        bot.mark_animated();
        member.gameplay.as_mut().unwrap().player.abilities.deployment = Some(bot);
        // Observers meet the owner again, with the bot standing.
        let owner = instance.members[0].member.conn();
        for seat in instance.members.iter_mut().skip(1) { seat.member.remotes.remove(&owner); }
        instance.share();
        instance.share();
        for queue in &mut queues { while queue.try_recv().is_ok() {} }
        let at = bot.position();
        let before_pulse = instance.members[2].member.server_clock();
        instance.lockout();
        let after_pulse = instance.members[2].member.server_clock();
        assert!(disruption(&instance, 2).is_some_and(|d| (before_pulse + 10_000..=after_pulse + 10_000).contains(&d.until)), "an enemy in the area is disrupted for 10 s");
        assert!(disruption(&instance, 1).is_none() && disruption(&instance, 3).is_none(), "far enemies are not");
        assert!(device_stands(&instance, 1) && device_stands(&instance, 3), "far enemy devices stand");
        assert!(!device_stands(&instance, 2), "an enemy device in the area is destroyed");
        assert_eq!(stat(&instance, 0, super::super::progression::challenge_stat::SPIDERBOT_EFFECTS), 1);
        let first = disruption(&instance, 2).unwrap().instance;
        instance.lockout();
        assert_eq!(disruption(&instance, 2).unwrap().instance, first, "a player staying inside keeps one status");
        // The controller walks away: the bot runs after them, and every view is told.
        for queue in &mut queues { while queue.try_recv().is_ok() {} }
        instance.members[0].member.gameplay.as_mut().unwrap().player.position.position = [at[0] + 50., at[1], at[2]];
        instance.spiderbots();
        assert!(opcodes(&mut queues[0]).contains(&events.npc_motion_plan.unwrap()), "the owner's client");
        assert!(opcodes(&mut queues[1]).contains(&events.npc_motion_plan.unwrap()), "an observer's client");
        // It dies with the player it serves: after a hijack that is the hijacker, not its owner.
        let member = &mut instance.members[0].member;
        let mut hijacked = member.gameplay.as_ref().unwrap().player.abilities.deployment.unwrap();
        let own = hijacked;
        hijacked.take_over(2, Some(Bravo));
        member.gameplay.as_mut().unwrap().player.abilities.deployment = Some(hijacked);
        member.gameplay.as_mut().unwrap().player.health = 0.;
        instance.spiderbots();
        assert!(device_stands(&instance, 0), "its owner's death does not matter to a hijacked bot");
        instance.members[0].member.gameplay.as_mut().unwrap().player.abilities.deployment = Some(own);
        for queue in &mut queues { while queue.try_recv().is_ok() {} }
        instance.spiderbots();
        assert!(!device_stands(&instance, 0));
        assert!(!opcodes(&mut queues[1]).is_empty(), "an observer's client is told");
    }

    #[tokio::test]
    async fn a_leave_request_waits_for_eagle_vision_to_clean_up() {
        use super::super::team::Team::{Alpha, Bravo};
        let build = crate::build::season3();
        let (mut instance, mut queues) = lockout_world(&[(1, Alpha, 0.), (2, Bravo, 40.)], 0);
        for seat in &mut instance.members { seat.member.gameplay.as_mut().unwrap().player.abilities.field = None; }
        let conn = instance.members[0].member.conn();
        // Nothing runs: the answer comes at once.
        let (cleaned, mut wait) = tokio::sync::oneshot::channel();
        instance.handle(Input::Leave { conn, cleaned });
        assert!(wait.try_recv().is_ok());

        let eagle_vision = Id::from_guid("D678526962E956370002E13FA9E01A0D").unwrap();
        let Some(crate::content::Mechanic::DeployedField(field)) = crate::content::get().ability(eagle_vision).unwrap().mechanic else { panic!("Eagle Vision") };
        let member = &mut instance.members[0].member;
        let request = super::super::skills::StartRequest { actor: LOCAL_PLAYER, scripts: [field.deploy_script, field.equip_script, field.equip_script],
            instance: Id { high: 1, low: 42 }, arguments: Vec::new(), flags: field.flags, reused_instance: false };
        let now = member.server_clock();
        let player = &mut member.gameplay.as_mut().unwrap().player;
        let ultimate = crate::content::get().faction(9).unwrap().ultimate;
        player.inventory.grant_skills(build, LOCAL_PLAYER, eagle_vision, ultimate, &mut member.ids);
        player.abilities.on_skill_start(build, &mut player.inventory, &request, &mut member.ids, now, [0.; 3]).unwrap();
        opcodes(&mut queues[0]);
        let (cleaned, mut wait) = tokio::sync::oneshot::channel();
        instance.handle(Input::Leave { conn, cleaned });
        assert!(opcodes(&mut queues[0]).contains(&build.events.talent_rule.unwrap()), "the graph is told to clean up");
        assert!(wait.try_recv().is_err(), "the client still has to run its cleanup");
        let frame = crate::wire::Message::parse(&fixture!("season3-biovida-cooldown-input")).unwrap();
        let mut reported = input::decode(build, &frame.body, LOCAL_PLAYER, None).unwrap().skill_cooldowns.remove(0);
        reported.script = field.equip_script;
        let member = &mut instance.members[0].member;
        let player = &mut member.gameplay.as_mut().unwrap().player;
        player.abilities.on_cooldowns(build, &mut player.inventory, &[reported], &mut member.ids, now + 50);
        member.let_leave();
        assert!(wait.try_recv().is_ok(), "its cooldown report comes after the cleanup");
    }

    #[tokio::test]
    async fn a_lockout_sweep_reaches_hostile_players_and_devices_only_as_it_grows() {
        use super::super::team::Team::{Alpha, Bravo};
        let positions = [(1, Alpha, 0.), (2, Alpha, 8.), (3, Bravo, 10.), (4, Bravo, 40.), (5, Bravo, 400.)];
        // The animation delay has not passed: nothing is reached.
        let (mut instance, _queues) = lockout_world(&positions, 900);
        instance.lockout();
        assert!((1..5).all(|index| disruption(&instance, index).is_none() && device_stands(&instance, index)));
        // 200 ms into the sweep it is 22.5 m wide: the near enemy and its device (15 m out) only.
        let (mut instance, mut queues) = lockout_world(&positions, 1200);
        instance.lockout();
        assert!(disruption(&instance, 2).is_some(), "a hostile player inside the sweep is disrupted");
        assert!(!device_stands(&instance, 2), "so is the hostile device inside it");
        assert!(disruption(&instance, 3).is_none() && device_stands(&instance, 3), "40 m is not reached yet");
        assert!(disruption(&instance, 1).is_none() && device_stands(&instance, 1), "friendly players and devices are left alone");
        let status = disruption(&instance, 2).unwrap();
        assert!((19_500..=20_000).contains(&(status.until - instance.members[2].member.server_clock())), "it lasts 20 s");
        assert!(opcodes(&mut queues[2]).contains(&crate::build::season3().events.talent_rule.unwrap()));
        assert!(!opcodes(&mut queues[1]).contains(&crate::build::season3().events.talent_rule.unwrap()), "friendly players are not disrupted");
        // One application per sweep; the status graph starts a tick after its rule.
        assert!(status.graph.is_none());
        instance.lockout();
        assert!(disruption(&instance, 2).unwrap().graph.is_some());
        assert_eq!(disruption(&instance, 2).unwrap().instance, status.instance);
    }

    fn messages(queue: &mut Receiver<Outgoing>) -> Vec<crate::wire::Message> {
        let mut reader = crate::wire::FrameReader::default();
        while let Ok((_, frames)) = queue.try_recv() { reader.push(&frames); }
        std::iter::from_fn(|| reader.next_frame().unwrap()).map(|frame| crate::wire::Message::parse(&frame).unwrap()).collect()
    }

    fn hijack_targets(instance: &Instance, hijacker: usize, owner: usize) -> super::super::skills::Targets {
        let deployment = instance.members[owner].member.gameplay.as_ref().unwrap().player.abilities.deployment.unwrap();
        let entity = if hijacker == owner { deployment.entity } else {
            instance.members[hijacker].member.remotes[&instance.members[owner].member.conn()].as_ref().unwrap().deployment_entity(deployment.instance).unwrap()
        };
        super::super::skills::Targets { actor: LOCAL_PLAYER, instance: Id { low: 0x500 + hijacker as u64, ..LOCAL_PLAYER }, node: 43563,
            entities: vec![(entity, [1., 2., 3.])], camera: [4., 5., 6.] }
    }

    fn hijack_data() -> crate::content::Hijack {
        let item = Id::from_guid("5C421F5C60B5E59B0005501B5E3FE613").unwrap();
        let Some(crate::content::Mechanic::Hijack(hijack)) = crate::content::get().ability(item).unwrap().mechanic else { panic!("Hijack") };
        hijack
    }

    /// The result bit of a reply to Hijack's validation and the entities it names.
    fn hijack_reply(queue: &mut Receiver<Outgoing>) -> (bool, u32) {
        let events = &crate::build::season3().events;
        let reply = messages(queue).into_iter().find(|message| Some(message.opcode) == events.validate_targets).expect("a validation reply");
        let mut r = crate::wire::Reader::new(&reply.body);
        r.int().unwrap(); r.uint().unwrap(); r.uint().unwrap(); r.int().unwrap();
        r.boolean().unwrap();
        (r.boolean().unwrap(), r.uint().unwrap())
    }

    #[tokio::test]
    async fn hijack_hands_a_hostile_standing_device_to_the_hijackers_team_in_every_view() {
        use super::super::team::{self, Team::{Alpha, Bravo}};
        let events = &crate::build::season3().events;
        let (mut instance, mut queues) = lockout_world(&[(1, Alpha, 0.), (2, Bravo, 10.), (3, Alpha, 20.)], 0);
        instance.share();
        let device = |instance: &Instance, owner: usize| instance.members[owner].member.gameplay.as_ref().unwrap().player.abilities.deployment.unwrap();
        assert_eq!(device(&instance, 1).taken_by(), None);
        for queue in &mut queues { messages(queue); }

        // A hostile device the aim names changes hands.
        let targets = hijack_targets(&instance, 0, 1);
        instance.hijack(0, &targets, &hijack_data());
        assert_eq!(device(&instance, 1).taken_by(), Some((1, Some(Alpha))));
        assert_eq!(stat(&instance, 0, super::super::progression::challenge_stat::HIJACKED_DEVICES), 1);
        assert_eq!(badge(&instance, 0, super::super::badges::stat::SHINY), 1);
        assert_eq!(hijack_reply(&mut queues[0]), (true, 1));
        // Its owner and the bystander are told the new team of the device in their own entity IDs.
        for (viewer, queue) in queues.iter_mut().enumerate().skip(1) {
            let sets: Vec<_> = messages(queue).into_iter().filter(|message| message.opcode == events.set_team).collect();
            // The hijack's own message and the team sync that follows it (the client's friendly list is rebuilt).
            assert!(!sets.is_empty(), "viewer {viewer}");
            assert!(sets.iter().any(|set| set.body.ends_with(&[team::native(Some(Alpha)) as u8 * 2])), "viewer {viewer}");
            assert!(sets.len() >= 2, "viewer {viewer}");
        }
        // The former owner's client takes a device's side from its owner, so it is removed and, a moment
        // later, created again under the hijacker's soldier.
        instance.members[1].member.started -= Duration::from_secs(1);
        assert!(instance.members[1].member.gameplay.as_ref().unwrap().player.abilities.due_view(instance.members[1].member.server_clock()).is_some());
        instance.device_views();
        let owner_events = opcodes(&mut queues[1]);
        assert!(owner_events.contains(&events.create_npc) && owner_events.contains(&events.set_team), "{owner_events:?}");
        instance.device_views();
        assert!(opcodes(&mut queues[1]).is_empty(), "created once");
        // A teammate's device, a second time and a dead device are not valid; the reply says so.
        let again = hijack_targets(&instance, 2, 1);
        instance.hijack(2, &again, &hijack_data());
        assert_eq!(hijack_reply(&mut queues[2]), (false, 0), "the device already serves their team");
        // The owner can take it back: it is hostile to them now.
        let back = hijack_targets(&instance, 1, 1);
        instance.hijack(1, &back, &hijack_data());
        assert_eq!(hijack_reply(&mut queues[1]), (true, 1));
        assert_eq!(device(&instance, 1).taken_by(), Some((2, Some(Bravo))));
        // A hijacker under a disruption takes nothing, also after their cooldown.
        instance.members[0].member.started -= Duration::from_secs(1);
        let now = instance.members[0].member.server_clock();
        instance.members[0].member.gameplay.as_mut().unwrap().player.abilities.lock_until(now + 10_000);
        let blocked = hijack_targets(&instance, 0, 1);
        instance.hijack(0, &blocked, &hijack_data());
        assert_eq!(hijack_reply(&mut queues[0]), (false, 0));
        assert_eq!(device(&instance, 1).taken_by(), Some((2, Some(Bravo))));
    }

    #[tokio::test]
    async fn a_flashbang_goes_off_for_players_its_look_at_does_not_reach() {
        use super::super::team::Team::{Alpha, Bravo};
        let build = crate::build::season3();
        let flashbang = Id::from_guid("5C421F5C5FCDF5BA0002D89095A8DA37").unwrap();
        // The thrower and one enemy stand far from the flash. A player and bot stand next to it.
        let (mut instance, mut queues) = lockout_world(&[(1, Alpha, 0.), (2, Bravo, 100.), (3, Bravo, 60.), (4, Bravo, 60.)], 0);
        instance.share();
        let bot = &mut instance.members[3].member;
        bot.brain = Some(Box::new(super::super::bots::Brain::new(super::super::bots::Difficulty::Medium, 4)));
        bot.remotes.remove(&1);
        let mut request = input::decode(build, &crate::wire::Message::parse(&fixture!("season3-frag-throw-input")).unwrap().body,
            LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let member = &mut instance.members[0].member;
        request.item = equip_test_gadget(member, flashbang, &request);
        request.object_ids = [Id { low: 0x700, ..LOCAL_PLAYER }, Id { low: 0x701, ..LOCAL_PLAYER }];
        request.end.position = [60., 0., 3.];
        request.end.elapsed_ms = 200;
        request.fuse_ms = 1000;
        let now = member.server_clock();
        let player = &mut member.gameplay.as_mut().unwrap().player;
        player.abilities.on_throws(build, &mut player.inventory, std::slice::from_ref(&request), &mut member.ids, now, 0, [0.; 3]);
        for queue in &mut queues { messages(queue); }
        for step in 0..40 {
            let member = &mut instance.members[0].member;
            let player = &mut member.gameplay.as_mut().unwrap().player;
            let frames = player.abilities.tick(build, &mut player.inventory, &mut member.ids, now + step * 100, 0);
            instance.members[0].send(("tick", frames), &instance.log);
            instance.show(0);
            instance.flash_victims();
        }
        // An actor count, the actor and graph as table indices, then the node.
        let node = |message: &crate::wire::Message| {
            let mut r = crate::wire::Reader::new(&message.body);
            r.int().unwrap(); r.uint().unwrap(); r.uint().unwrap();
            r.int().unwrap()
        };
        let answers: Vec<Vec<i32>> = queues.iter_mut().map(|queue| messages(queue).iter()
            .filter(|message| Some(message.opcode) == build.events.graph_outputs).map(node).collect()).collect();
        assert_eq!(answers, [vec![635, 635, 7650], vec![7650], vec![], vec![]],
            "the near enemy gets the blast from its look-at script; the thrower also runs it for both enemies caught");
        assert_eq!(instance.members[2].member.gameplay.as_ref().unwrap().flash_looks.len(), 1);
        assert!(instance.members[0].member.gameplay.as_ref().unwrap().flash_looks.is_empty());
        let bot = &instance.members[3].member;
        assert!(bot.gameplay.as_ref().unwrap().is_blinded(bot.server_clock()), "a bot uses its own view with no remote thrower");
    }

    #[tokio::test]
    async fn an_unsuppressed_shot_shows_its_shooter_on_minimaps_until_it_fades() {
        use super::super::{events, team::{self, Team::{Alpha, Bravo}}};
        use crate::wire::{Message, Writer};
        let build = crate::build::season3();
        let (perceived, sensor) = (build.events.agent_perceived.unwrap(), build.events.agent_visibility.unwrap());
        // The enemy of the shooter, the shooter and their teammate; the last one fires too, as an Echelon.
        let (mut instance, mut queues) = lockout_world(&[(1, Alpha, 0.), (2, Bravo, 10.), (3, Bravo, 20.)], 0);
        for (slot, seat) in instance.members.iter_mut().enumerate() {
            seat.member.gameplay.as_mut().unwrap().plan = Some(super::super::match_world::test_plan(build, 1, slot % 2, 0, 2));
        }
        instance.share();
        instance.sense();
        for queue in &mut queues { messages(queue); }
        let action = input::decode(build, &Message::parse(&fixture!("season3-m4a1-shot-input")).unwrap().body,
            LOCAL_PLAYER, None).unwrap().weapon_actions.remove(0);
        let shots = [super::super::gameplay::AcceptedShot { action, rounds: 1, bonus: crate::build::CombatBonus::default(), late: None, held: 0 }];
        let refresh = |instance: &mut Instance, queues: &mut Vec<Receiver<Outgoing>>| -> Vec<Vec<Message>> {
            for seat in &mut instance.members { seat.member.sensor.refreshed = None; }
            instance.sense();
            queues.iter_mut().map(|queue| messages(queue).into_iter()
                .filter(|message| message.opcode == perceived || message.opcode == sensor).collect()).collect()
        };
        let entity = |instance: &Instance, viewer: usize, conn: usize| instance.members[viewer].member.remotes[&conn].as_ref().unwrap().entity;

        instance.hear_shots(1, &shots);
        let seen = refresh(&mut instance, &mut queues);
        let (enemy, mate) = (entity(&instance, 0, 2), entity(&instance, 2, 2));
        let mut expected = Writer::with_ids(&instance.members[0].member.ids);
        expected.id(enemy); expected.id(Id::NULL); expected.int(1); expected.boolean(true);
        assert_eq!(seen[0].len(), 1);
        assert_eq!((seen[0][0].opcode, &seen[0][0].body), (perceived, &expected.into_bytes()), "the enemy hears the shooter");
        assert!(seen[1].is_empty(), "nobody hears themselves");
        let firing = team::sensor(build, LOCAL_PLAYER, &[(mate, 2 | 4 | 16)], &instance.members[2].member.ids);
        assert_eq!(seen[2].iter().map(|message| &message.body).collect::<Vec<_>>(), [&Message::parse(&firing).unwrap().body]);
        assert!(refresh(&mut instance, &mut queues).iter().all(Vec::is_empty), "only changes are sent");

        instance.members[1].member.gameplay.as_mut().unwrap().player.audible_until = 0;
        let seen = refresh(&mut instance, &mut queues);
        let off = events::enemy_audible(build, enemy, false, &instance.members[0].member.ids);
        assert_eq!(seen[0].iter().map(|message| &message.body).collect::<Vec<_>>(), [&Message::parse(&off).unwrap().body]);
        assert_eq!(seen[2].len(), 1, "the teammate's icon rests again");

        // Echelon's Low Profile hides the shooter from enemies only.
        instance.members[1].member.gameplay.as_mut().unwrap().player.applied.as_mut().unwrap().faction = 4;
        instance.hear_shots(1, &shots);
        let seen = refresh(&mut instance, &mut queues);
        assert!(seen[0].is_empty());
        assert_eq!(seen[2].len(), 1);

        // A shooter who leaves while heard is taken off the list before their entity goes.
        instance.members[1].member.gameplay.as_mut().unwrap().player.applied.as_mut().unwrap().faction = 1;
        refresh(&mut instance, &mut queues);
        for queue in &mut queues { messages(queue); }
        instance.forget(2, None);
        let left: Vec<_> = messages(&mut queues[0]).into_iter().map(|message| message.opcode).collect();
        let at = |opcode| left.iter().position(|&sent| sent == opcode);
        assert!(at(perceived).unwrap() < at(build.events.remove_entity).unwrap());
    }

    #[tokio::test]
    async fn hijack_refuses_devices_beyond_its_range_and_waits_for_its_cooldown() {
        use super::super::team::Team::{Alpha, Bravo};
        let (mut instance, mut queues) = lockout_world(&[(1, Alpha, 0.), (2, Bravo, 200.)], 0);
        instance.share();
        let far = hijack_targets(&instance, 0, 1);
        instance.hijack(0, &far, &hijack_data());
        assert_eq!(hijack_reply(&mut queues[0]), (false, 0), "205 m is beyond the aim");

        let (mut instance, mut queues) = lockout_world(&[(1, Alpha, 0.), (2, Bravo, 10.)], 0);
        instance.share();
        let targets = hijack_targets(&instance, 0, 1);
        instance.hijack(0, &targets, &hijack_data());
        assert_eq!(hijack_reply(&mut queues[0]), (true, 1));
        let back = hijack_targets(&instance, 1, 1);
        instance.hijack(1, &back, &hijack_data());
        assert_eq!(hijack_reply(&mut queues[1]), (true, 1));
        instance.hijack(0, &targets, &hijack_data());
        assert_eq!(hijack_reply(&mut queues[0]), (false, 0), "the hijacker is still on cooldown");
        instance.members[0].member.started -= Duration::from_secs(1);
        instance.hijack(0, &targets, &hijack_data());
        assert_eq!(hijack_reply(&mut queues[0]), (true, 1), "Practice's refill ends the cooldown");
    }

    #[test]
    fn a_hijack_sees_the_point_the_client_saw_and_finds_the_device_under_the_aim() {
        let solid = crate::game::collision::Blocks { sight: true, shots: true };
        // A wall across z = -1..1 halfway to the device.
        let wall = Collision::new([([[5., 0., -1.], [5., 9., -1.], [5., 9., 1.]], solid),
            ([[5., 0., -1.], [5., 9., 1.], [5., 0., 1.]], solid)]);
        let device = [10., 0., 0.];
        assert_eq!(hijack_reach(Some(&wall), [0.; 3], device, None, 100.), Err("out-of-sight"));
        assert_eq!(hijack_reach(Some(&wall), [0.; 3], device, Some([10., 1.2, 2.5]), 100.), Ok(()), "the wide end shows");
        assert_eq!(hijack_reach(Some(&wall), [0.; 3], device, Some([10., 1.2, 9.]), 100.), Err("out-of-sight"), "not its point");
        let ahead = std::f32::consts::FRAC_PI_2;
        assert!(off_aim([0.; 3], (ahead, -1000), device).unwrap() < HIJACK_AIM_RADIUS);
        assert!(off_aim([0.; 3], (ahead + 0.3, -1000), device).unwrap() > HIJACK_AIM_RADIUS);
        assert_eq!(off_aim([0.; 3], (-ahead, 0), device), None);
    }

    #[test]
    fn a_hijack_aim_needs_range_and_sight_of_the_device() {
        let range = hijack_data().range;
        assert_eq!(hijack_reach(None, [0.; 3], [range + AIM_ALLOWANCE, 0., 0.], None, range), Ok(()));
        assert_eq!(hijack_reach(None, [0.; 3], [range + AIM_ALLOWANCE + 0.5, 0., 0.], None, range), Err("out-of-range"));
        let wall = wall(3.);
        assert_eq!(hijack_reach(Some(&wall), [0.; 3], [10., 0., 0.], None, range), Err("out-of-sight"));
        assert_eq!(hijack_reach(Some(&wall), [0.; 3], [4., 0., 0.], None, range), Ok(()));
        // A device resting just behind a coarse map shape (Arena's bleacher steps) stays in sight; one farther behind does not.
        assert_eq!(hijack_reach(Some(&wall), [0.; 3], [5.3, 0., 0.], None, range), Ok(()));
        assert_eq!(hijack_reach(Some(&wall), [0.; 3], [6., 0., 0.], None, range), Err("out-of-sight"));
    }

    #[tokio::test]
    async fn lockout_destroys_devices_by_their_current_team() {
        use super::super::team::Team::{Alpha, Bravo};
        // A Bravo owner's device taken over by the caster's team survives the caster's sweep ...
        let (mut instance, _queues) = lockout_world(&[(1, Alpha, 0.), (2, Bravo, 10.), (3, Alpha, 12.)], 1200);
        instance.members[1].member.gameplay.as_mut().unwrap().player.abilities.take_over_deployment(1, Some(Alpha), 0);
        instance.lockout();
        assert!(device_stands(&instance, 1) && device_stands(&instance, 2));
        // ... and an Alpha owner's device taken over by Bravo falls to it.
        instance.members[2].member.gameplay.as_mut().unwrap().player.abilities.take_over_deployment(2, Some(Bravo), 0);
        instance.lockout();
        assert!(device_stands(&instance, 1) && !device_stands(&instance, 2));
    }

    #[tokio::test]
    async fn the_lockout_sweep_ends_with_its_use_before_it_covers_the_whole_radius() {
        use super::super::team::Team::{Alpha, Bravo};
        let positions = [(1, Alpha, 0.), (2, Bravo, 330.), (3, Bravo, 345.)];
        // 3.9 s into the use the sweep is 326 m wide; the graph ends at 4 s with 337.5 m.
        let (mut instance, _queues) = lockout_world(&positions, 3900);
        instance.lockout();
        assert!(disruption(&instance, 1).is_none(), "330 m is beyond the sweep so far");
        let (mut instance, _queues) = lockout_world(&positions, 3990);
        instance.lockout();
        assert!(disruption(&instance, 1).is_some() && disruption(&instance, 2).is_none());
        let (mut instance, _queues) = lockout_world(&positions, 4000);
        instance.lockout();
        assert!(disruption(&instance, 1).is_none(), "an ended use sweeps no further");
    }

    #[tokio::test]
    async fn a_disruption_cancels_running_uses_blocks_new_ones_and_outlasts_death_and_the_caster() {
        use super::super::team::Team::{Alpha, Bravo};
        use crate::content::Mechanic;
        let supremo_id = Id::from_guid("D67852696238E74E0002BB4D2BB8C7B7").unwrap();
        let Some(Mechanic::DeployedField(supremo)) = crate::content::get().ability(supremo_id).unwrap().mechanic else { panic!("Supremo") };
        let (mut instance, mut queues) = lockout_world(&[(1, Alpha, 0.), (2, Bravo, 10.)], 1200);
        let now = instance.members[1].member.server_clock();
        let build = instance.members[1].member.build;
        let field = super::super::skills::Field::accepted(supremo_id, supremo, Id { low: 0x320, ..LOCAL_PLAYER }, [10., 0., 0.], now);
        instance.members[1].member.ids.add(&field.resources());
        instance.members[1].member.ids.add(&[field.instance]);
        instance.members[1].member.gameplay.as_mut().unwrap().player.abilities.field = Some(field);
        instance.lockout();
        let enemy = &instance.members[1].member.gameplay.as_ref().unwrap().player;
        assert!(enemy.abilities.field.is_none(), "the running ultimate is cancelled");
        assert!(opcodes(&mut queues[1]).contains(&build.events.skill_stop));
        // A new ultimate is refused with a stop until the status ends.
        let frame = crate::wire::Message::parse(&fixture!("season3-supremo-skill-start")).unwrap();
        let request = crate::game::skills::StartRequest::parse(&frame.body, LOCAL_PLAYER).unwrap();
        let member = &mut instance.members[1].member;
        let player = &mut member.gameplay.as_mut().unwrap().player;
        player.inventory.grant_skills(build, LOCAL_PLAYER, crate::content::items::BIOVIDA_BOOST, supremo_id, &mut member.ids);
        let reply = player.abilities.on_skill_start(build, &mut player.inventory, &request, &mut member.ids, now + 1, [0.; 3]).unwrap();
        assert!(opcodes_of(&reply).contains(&build.events.skill_stop) && !opcodes_of(&reply).contains(&build.events.skill_start));
        assert!(player.abilities.field.is_none());
        // Death does not end the status, and neither does the caster leaving.
        player.take_damage(build, 1000., now);
        instance.members.remove(0);
        instance.lockout();
        let gameplay = instance.members[0].member.gameplay.as_mut().unwrap();
        assert!(!gameplay.player.alive() && gameplay.disruption.is_some());
        // Only the clock ends it, and the client is told.
        gameplay.disruption.as_mut().unwrap().until = 0;
        queues[1].try_recv().ok();
        instance.lockout();
        assert!(instance.members[0].member.gameplay.as_ref().unwrap().disruption.is_none());
        assert!(opcodes(&mut queues[1]).contains(&build.events.talent_rule.unwrap()));
    }

    #[tokio::test]
    async fn practice_players_share_a_world_up_to_its_capacity() {
        let log = log("shared");
        let instances = Arc::new(Instances::new(8, 30, HitChecks::Block));
        let mut queues = Vec::new();
        let mut join = async |kind, conn| {
            let (outgoing, queue) = channel(8);
            queues.push(queue);
            instances.join(kind, 2, member(kind, conn, &log), outgoing, log.clone()).await.unwrap().0
        };
        let first = join(WorldKind::Practice, 1).await;
        assert_eq!(join(WorldKind::Practice, 2).await, first);
        assert_ne!(join(WorldKind::Practice, 3).await, first, "a full world is not joined");
        assert_ne!(join(WorldKind::Menu, 4).await, first, "menus are never shared");
        tokio::time::timeout(Duration::from_secs(1), async {
            while instances.status()["running"].as_array().unwrap().iter().all(|world| world["members"] != json!([1, 2])) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.expect("the second player arrives in the first world");
    }

    #[tokio::test]
    async fn team_membership_also_works_without_practice_and_is_rejected_in_menus() {
        for build in [crate::build::season2(), crate::build::season3()] {
            for kind in [WorldKind::Menu, WorldKind::Match] {
                let log = log(&format!("teams-{:?}-{}", kind, build.name));
                let instances = Arc::new(Instances::new(2, 30, HitChecks::Block));
                let (outgoing, _queue) = channel(64);
                let mut member = member(kind, 1, &log); member.build = build;
                let (_, inputs, _) = instances.join(kind, 1, member, outgoing, log).await.unwrap();
                let (answer, reply) = oneshot::channel();
                inputs.send(Input::Admin { conn: 1, command: admin::Command::Team(Some(team::Team::Bravo)), answer }).await.unwrap();
                let assigned = reply.await.unwrap();
                if kind == WorldKind::Menu { assert!(assigned.is_err()); }
                else { assert_eq!(assigned.unwrap()["team"], "bravo"); }
                let (answer, reply) = oneshot::channel();
                inputs.send(Input::Admin { conn: 1, command: admin::Command::State, answer }).await.unwrap();
                let state = reply.await.unwrap().unwrap();
                assert!(state["practice"].is_null());
                assert_eq!(state["team"], if kind == WorldKind::Menu { Value::Null } else { json!("bravo") });
            }
        }
    }

    #[tokio::test]
    async fn admission_assigns_teams_before_loadouts_and_fills_vacancies_without_moving_existing_players() {
        async fn state(inputs: &Sender<Input>, conn: usize) -> Value {
            let (answer, reply) = oneshot::channel();
            inputs.send(Input::Admin { conn, command: admin::Command::State, answer }).await.unwrap();
            reply.await.unwrap().unwrap()
        }
        for build in [crate::build::season2(), crate::build::season3()] {
            let log = log(&format!("admission-teams-{}", build.name));
            let instances = Arc::new(Instances::new(8, 30, HitChecks::Block));
            let mut queues = Vec::new();
            let mut world_id = 0;
            let mut inputs = None;
            for (conn, expected) in [(1, "alpha"), (2, "bravo"), (3, "alpha"), (4, "bravo")] {
                let (outgoing, queue) = channel(64); queues.push(Some(queue));
                let mut member = member(WorldKind::Practice, conn, &log); member.build = build;
                let (id, sender, bootstrap) = instances.join(WorldKind::Practice, 8, member, outgoing, log.clone()).await.unwrap();
                if world_id == 0 { world_id = id; } else { assert_eq!(id, world_id); }
                let current = state(&sender, conn).await;
                assert_eq!(current["team"], expected);
                assert_eq!(current["ready"], false, "the roster includes players before PlayerReady");
                let mut frames = crate::wire::FrameReader::default(); frames.push(&bootstrap);
                let world_info = std::iter::from_fn(|| frames.next_frame().unwrap())
                    .map(|frame| crate::wire::Message::parse(&frame).unwrap()).find(|message| message.opcode == build.events.world_info).unwrap();
                let world = World { kind: WorldKind::Practice, map: crate::content::get().practice_zone.map };
                let team = if expected == "alpha" { team::Team::Alpha } else { team::Team::Bravo };
                let admission = Admission::new(&[0; 32], &build.app_build_id, "test-auth");
                let player = super::super::world::LocalPlayer { team: Some(team), identity: Some(&admission.player), ..world.player(build) };
                let (_, expected_bootstrap) = world.bootstrap(build, &admission.issue_matchmaking_token().unwrap(),
                    &PlayerData::default(), player, &crate::game::playlists::defaults(build)).unwrap();
                let mut expected_frames = crate::wire::FrameReader::default(); expected_frames.push(&expected_bootstrap);
                let expected_world = std::iter::from_fn(|| expected_frames.next_frame().unwrap())
                    .map(|frame| crate::wire::Message::parse(&frame).unwrap()).find(|message| message.opcode == build.events.world_info).unwrap();
                assert_eq!(world_info, expected_world, "the initial world already carries the assigned team");
                inputs = Some(sender);
            }
            let inputs = inputs.unwrap();
            drop(queues[1].take());
            tokio::time::timeout(Duration::from_secs(1), async {
                while instances.status()["running"][0]["members"].as_array().unwrap().contains(&json!(2)) {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }).await.unwrap();
            let (outgoing, queue) = channel(64); queues.push(Some(queue));
            let mut fifth = member(WorldKind::Practice, 5, &log); fifth.build = build;
            assert_eq!(instances.join(WorldKind::Practice, 8, fifth, outgoing, log.clone()).await.unwrap().0, world_id);
            assert_eq!(state(&inputs, 5).await["team"], "bravo", "fill the team that lost a player, not join-index parity");
            let (answer, reply) = oneshot::channel();
            inputs.send(Input::Admin { conn: 3, command: admin::Command::Team(Some(team::Team::Bravo)), answer }).await.unwrap();
            reply.await.unwrap().unwrap();
            let (outgoing, queue) = channel(64); queues.push(Some(queue));
            let mut sixth = member(WorldKind::Practice, 6, &log); sixth.build = build;
            instances.join(WorldKind::Practice, 8, sixth, outgoing, log.clone()).await.unwrap();
            assert_eq!(state(&inputs, 6).await["team"], "alpha");
            assert_eq!(state(&inputs, 3).await["team"], "bravo", "manual membership survives later joins");
        }
    }

    /// A member who plays with a faction, a preset loadout and an acknowledged input.
    fn playing(conn: usize, log: &EventLog) -> Member {
        playing_for(conn, crate::build::season3(), log)
    }

    #[tokio::test]
    async fn team_commands_reach_the_owner_observers_and_late_joiners_in_both_builds() {
        use super::super::{admin::Command, team::{self, Team}};
        use crate::wire::{FrameReader, Message, Reader};

        fn messages(queue: &mut Receiver<Outgoing>) -> Vec<Message> {
            let mut reader = FrameReader::default();
            while let Ok((_, frames)) = queue.try_recv() { reader.push(&frames); }
            std::iter::from_fn(|| reader.next_frame().unwrap()).map(|frame| Message::parse(&frame).unwrap()).collect()
        }
        for build in [crate::build::season2(), crate::build::season3()] {
            let log = log(&format!("teams-{}", build.name));
            let (owner, mut owner_queue) = channel(64);
            let (observer, mut observer_queue) = channel(64);
            let mut first = playing(1, &log); first.build = build;
            first.admission.player.name = "TeamOwner".into();
            let mut second = playing(2, &log); second.build = build;
            second.team = Some(Team::Alpha);
            let mut instance = instance(WorldKind::Practice, None, vec![Seat { member: first, outgoing: owner, slot: 0 }, Seat { member: second, outgoing: observer, slot: 1 }], &log);
            instance.share(); messages(&mut owner_queue); messages(&mut observer_queue);
            for assigned in [Some(Team::Alpha), Some(Team::Bravo), None, Some(Team::Alpha)] {
                let (answer, reply) = oneshot::channel();
                instance.handle(Input::Admin { conn: 1, command: Command::Team(assigned), answer });
                assert!(reply.await.unwrap().is_ok());
                assert_eq!(instance.members[0].member.team, assigned);
                for (index, queue) in [(0, &mut owner_queue), (1, &mut observer_queue)] {
                    let sent = messages(queue);
                    assert_eq!(sent.iter().map(|message| message.opcode).collect::<Vec<_>>(),
                        [build.events.set_team, build.events.set_team, build.events.teammates],
                        "team assignment synchronizes membership without replacing equipment");
                    let member = &instance.members[index].member;
                    let entity = if index == 0 { LOCAL_PLAYER } else { member.remotes[&1].as_ref().unwrap().entity };
                    let expected = Message::parse(&team::message(build, entity, assigned, &member.ids)).unwrap();
                    assert!(sent[..2].contains(&expected));
                    let teammate = if assigned == Some(Team::Alpha) {
                        vec![member.remotes[&if index == 0 { 2 } else { 1 }].as_ref().unwrap().entity]
                    } else { Vec::new() };
                    assert_eq!(sent[2], Message::parse(&team::teammates(build, &teammate, &member.ids)).unwrap());
                }
            }
            let (answer, reply) = oneshot::channel();
            instance.handle(Input::Admin { conn: 1, command: Command::Team(Some(Team::Alpha)), answer });
            assert!(reply.await.unwrap().is_ok());
            assert!(messages(&mut owner_queue).is_empty() && messages(&mut observer_queue).is_empty());

            let (answer, reply) = oneshot::channel();
            instance.handle(Input::Admin { conn: 1, command: Command::TeamSync, answer });
            assert!(reply.await.unwrap().is_ok());
            for queue in [&mut owner_queue, &mut observer_queue] {
                assert_eq!(messages(queue).iter().map(|message| message.opcode).collect::<Vec<_>>(),
                    [build.events.set_team, build.events.set_team, build.events.teammates], "sync resends unchanged teams");
            }

            let (late, mut late_queue) = channel(64);
            let mut third = playing(3, &log); third.build = build;
            instance.members.push(Seat { member: third, outgoing: late, slot: 2 });
            instance.share();
            let profile = instance.members[0].member.admission.player.profile.as_bytes();
            let creation = messages(&mut late_queue).into_iter().find(|message| Some(message.opcode) == build.events.create_player
                && message.body.windows(profile.len()).any(|bytes| bytes == profile)).unwrap();
            assert!(creation.body.windows(b"TeamOwner".len()).any(|bytes| bytes == b"TeamOwner"), "the soldier carries its player's name");
            let account_end = creation.body.windows(profile.len()).position(|bytes| bytes == profile).unwrap() + profile.len();
            let mut tail = Reader::new(&creation.body[account_end + 16..]);
            if build.codec == crate::build::Codec::Season3 { assert_eq!(tail.byte().unwrap(), 0xff); }
            assert_eq!(tail.int().unwrap(), team::native(Some(Team::Alpha)), "creation carries the current assigned team");
        }
    }

    #[tokio::test]
    async fn four_players_receive_live_reload_but_a_late_joiner_only_gets_continuous_state_in_both_builds() {
        for build in [crate::build::season2(), crate::build::season3()] {
            let log = log(&format!("four-{}", build.app_build_id));
            let mut members = Vec::new();
            let mut queues = Vec::new();
            for slot in 0..4 {
                let (outgoing, queue) = channel(64);
                let mut member = playing(slot + 1, &log);
                member.build = build;
                members.push(Seat { member, outgoing, slot: slot as u64 });
                queues.push(queue);
            }
            let mut instance = instance(WorldKind::Practice, None, members, &log);
            instance.share();
            for queue in &mut queues {
                assert_eq!(opcodes(queue).iter().filter(|&&opcode| Some(opcode) == build.events.create_player).count(), 3);
            }
            let frame = match build.codec {
                crate::build::Codec::Season2 => fixture!("season2-m4a1-reload-start-input"),
                crate::build::Codec::Season3 => crate::wire::hex::decode(
                    "60020001ff830e0092ae0600000000000000e80700000000bb012cbe94f61c3e00000000000000000000000000007f0008").unwrap(),
            };
            let event = || ClientEvent { stream_type: 3, message: crate::wire::Message::parse(&frame).unwrap(), frame: frame.clone() };
            let checkpoint = instance.members[0].member.input_checkpoint();
            let mut body = event().message.body; body.push(0);
            let broken = crate::wire::message(build.events.input_batch, &body);
            let malformed = ClientEvent { stream_type: 3, message: crate::wire::Message::parse(&broken).unwrap(), frame: broken };
            instance.handle(Input::Client { conn: 1, event: malformed });
            assert_eq!(instance.members[0].member.input_checkpoint(), checkpoint);
            for queue in &mut queues { assert!(opcodes(queue).is_empty()); }
            instance.handle(Input::Client { conn: 1, event: event() });
            assert_ne!(instance.members[0].member.input_checkpoint(), checkpoint);
            opcodes(&mut queues[0]);
            for queue in queues.iter_mut().skip(1) { assert_eq!(opcodes(queue), [build.events.relayed_input.unwrap()]); }
            instance.handle(Input::Client { conn: 1, event: event() });
            assert_eq!(opcodes(&mut queues[0]), build.events.input_receipt.into_iter().collect::<Vec<_>>(),
                "the sender receives another receipt for a valid retransmission");
            for queue in queues.iter_mut().skip(1) { assert!(opcodes(queue).is_empty(), "a retransmission plays once"); }
            // Distinct player IDs in each observer's table, one reload snapshot for each observer.
            let mut report = crate::wire::Writer::default();
            report.raw_id(LOCAL_PLAYER);
            report.raw(&crate::wire::hex::decode("0281a0100404082800").unwrap());
            let report = report.into_bytes();
            let state = super::super::agent_state::report(&report, LOCAL_PLAYER).unwrap().unwrap();
            let frame = crate::wire::message(build.events.health_snapshot, &report);
            let event = ClientEvent { stream_type: 3, message: crate::wire::Message::parse(&frame).unwrap(), frame };
            instance.handle(Input::Client { conn: 1, event });
            assert!(opcodes(&mut queues[0]).is_empty());
            for (index, queue) in queues.iter_mut().enumerate().skip(1) {
                let (_, frames) = queue.try_recv().unwrap();
                let message = crate::wire::Message::parse(&frames).unwrap();
                assert_eq!(message.opcode, build.events.health_snapshot);
                let remote = instance.members[index].member.remotes[&1].as_ref().unwrap();
                let expected = state.snapshot(build, remote.entity, &instance.members[index].member.ids);
                assert_eq!(*frames, expected);
                assert!(queue.try_recv().is_err());
            }
            // Keep aiming for a later join, without starting a historical reload there.
            let mut aim = crate::wire::Writer::default();
            aim.raw_id(LOCAL_PLAYER); aim.raw(&[2, 1, 1, 1]);
            let frame = crate::wire::message(build.events.health_snapshot, &aim.into_bytes());
            instance.handle(Input::Client { conn: 1, event: ClientEvent { stream_type: 3,
                message: crate::wire::Message::parse(&frame).unwrap(), frame } });
            for queue in &mut queues { opcodes(queue); }
            let (outgoing, mut late) = channel(64);
            let mut member = playing(5, &log); member.build = build;
            instance.members.push(Seat { member, outgoing, slot: 4 });
            instance.share();
            let (_, frames) = late.try_recv().unwrap();
            let observer = &instance.members[4].member;
            let entity = observer.remotes[&1].as_ref().unwrap().entity;
            let snapshot = instance.members[0].member.state.snapshot(build, entity, &observer.ids);
            assert!(frames.ends_with(&snapshot), "late observer receives the current aim");
            assert!(crate::wire::Message::parse(&snapshot).unwrap().body.ends_with(&[2, 1, 1, 1]), "no historical reload impulse or ammunition fields");
        }
    }

    fn opcodes_of(frames: &[u8]) -> Vec<u16> {
        let mut reader = crate::wire::FrameReader::default();
        reader.push(frames);
        std::iter::from_fn(|| reader.next_frame().unwrap()).map(|frame| crate::wire::Message::parse(&frame).unwrap().opcode).collect()
    }

    fn opcodes(queue: &mut Receiver<Outgoing>) -> Vec<u16> {
        let mut reader = crate::wire::FrameReader::default();
        while let Ok((_, frames)) = queue.try_recv() {
            reader.push(&frames);
        }
        std::iter::from_fn(|| reader.next_frame().unwrap()).map(|frame| crate::wire::Message::parse(&frame).unwrap().opcode).collect()
    }

    #[tokio::test]
    async fn an_oversized_shot_stays_with_its_sender_while_the_fastest_shotgun_is_shown() {
        let build = crate::build::season3();
        let log = log("oversized-shot");
        let armed = |conn: usize| {
            let mut member = playing(conn, &log);
            let player = &mut member.gameplay.as_mut().unwrap().player;
            player.inventory.grant(build, LOCAL_PLAYER, player.loadout_contents.as_ref().unwrap(), &mut member.ids).unwrap();
            member
        };
        let (first, _own) = channel(4096);
        let (second, mut seen) = channel(4096);
        let mut instance = instance(WorldKind::Practice, None, vec![Seat { member: armed(1), outgoing: first, slot: 0 },
            Seat { member: armed(2), outgoing: second, slot: 1 }], &log);
        instance.share();
        // The captured shot with the member's own weapon and its one contact, 101 bytes at 86, repeated.
        let body = crate::wire::Message::parse(&fixture!("season3-m4a1-shot-input")).unwrap().body;
        let raw = |id: Id| { let mut w = crate::wire::Writer::default(); w.raw_id(id); w.into_bytes() };
        let captured = raw(input::decode(build, &body, LOCAL_PLAYER, None).unwrap().weapon_actions[0].item);
        let own = raw(instance.members[0].member.inventory().unwrap().ammunition()[0].0);
        let at = body.windows(captured.len()).position(|bytes| bytes == captured).unwrap();
        let body = [&body[..at], &own, &body[at + captured.len()..]].concat();
        let mut sequence = input::decode(build, &body, LOCAL_PLAYER, None).unwrap().own.unwrap().sequence as u32;
        // What the other player gets of a shot with that many contacts, `after` milliseconds after the last one.
        let mut shown = |contacts: u32, after: u64| {
            let mut w = crate::wire::Writer::default();
            w.raw(&body[..3]); w.uint(sequence * 2 + 1); w.raw(&body[6..86]); w.uint(contacts);
            for _ in 0..contacts { w.raw(&body[87..188]); }
            w.raw(&body[188..]);
            sequence += 1;
            instance.members[0].member.started -= Duration::from_millis(after);
            let frame = crate::wire::message(build.events.input_batch, &w.into_bytes());
            let event = ClientEvent { stream_type: 3, message: crate::wire::Message::parse(&frame).unwrap(), frame };
            while seen.try_recv().is_ok() {}
            instance.handle(Input::Client { conn: 1, event });
            std::iter::from_fn(|| seen.try_recv().ok()).filter(|(name, _)| *name == "remote-input").map(|(_, frames)| frames.bytes.len()).sum::<usize>()
        };
        shown(1, 200); // Announces the weapon too.
        let shot = shown(1, 200);
        let refused = shown(4000, 200);
        assert!(0 < refused && refused < shot, "the soldier still moves, without the shot");
        assert_eq!(shown(1, 0), shot, "the refused shot costs nothing");
        // Twelve pellets with five contacts each at twice the fastest shotgun's cadence, then two held up seconds of it.
        assert!((0..100).all(|_| shown(60, 100) > shot));
        shown(1, 1000);
        assert!((0..15).all(|_| shown(60, 0) > shot));
    }

    #[tokio::test]
    async fn playing_members_see_each_other_and_receive_each_others_input() {
        let log = log("remote");
        let (first, mut first_queue) = channel(64);
        let (second, mut second_queue) = channel(64);
        let mut instance = instance(WorldKind::Practice, None, vec![Seat { member: playing(1, &log), outgoing: first, slot: 0 }, Seat { member: playing(2, &log), outgoing: second, slot: 1 }], &log);
        let events = &crate::build::season3().events;
        instance.share();
        for queue in [&mut first_queue, &mut second_queue] {
            assert!(opcodes(queue).contains(&events.create_player.unwrap()), "each member is shown the other");
        }
        instance.share();
        assert_eq!(opcodes(&mut second_queue), [events.party_member.unwrap()], "a member is shown once, then linked to their soldier");
        // The first member's input reaches the second as their soldier's input.
        let frame = crate::wire::hex::decode(
            "60020001ff830e0092ae0600000000000000e80700000000bb012cbe94f61c3e00000000000000000000000000007f0008").unwrap();
        let event = ClientEvent { stream_type: 3, message: crate::wire::Message::parse(&frame).unwrap(), frame };
        instance.handle(Input::Client { conn: 1, event });
        assert_eq!(opcodes(&mut second_queue), [events.relayed_input.unwrap()]);
        // A new loadout replaces the soldier's items in the other's view, once.
        instance.members[0].member.gameplay.as_mut().unwrap().player.loadout_contents = Some(crate::content::get().loadouts[1].clone());
        instance.share();
        let changed = opcodes(&mut second_queue);
        assert!(changed.contains(&events.inventory_add) && changed.contains(&events.inventory_destroy), "{changed:?}");
        instance.share();
        assert!(opcodes(&mut second_queue).is_empty(), "a change is sent once");
        // A member who leaves disappears from the other's view.
        drop(instance.members.remove(0));
        instance.forget(1, None);
        assert_eq!(opcodes(&mut second_queue), [events.remove_entity, events.set_team, events.teammates, events.match_player]);
    }

    #[tokio::test]
    async fn a_player_joining_after_the_only_complete_input_record_receives_movement() {
        use crate::wire::{Message, Reader, Writer};
        let log = log("late-input-baseline");
        let build = crate::build::season3();
        let (first, mut first_queue) = channel(64);
        let mut owner = playing(1, &log);
        owner.gameplay.as_mut().unwrap().player.input = None;
        let mut instance = instance(WorldKind::Practice, None, vec![Seat { member: owner, outgoing: first, slot: 0 }], &log);
        let send = |instance: &mut Instance, frame: Vec<u8>| {
            let event = ClientEvent { stream_type: 4, message: Message::parse(&frame).unwrap(), frame };
            instance.handle(Input::Client { conn: 1, event });
        };
        send(&mut instance, fixture!("season3-partial-record-input"));
        assert_eq!(instance.members[0].member.input_checkpoint().unwrap().sequence, 118);
        opcodes(&mut first_queue);
        let (second, mut second_queue) = channel(64);
        instance.members.push(Seat { member: playing(2, &log), outgoing: second, slot: 1 });
        instance.share();
        assert!(opcodes(&mut second_queue).contains(&build.events.create_player.unwrap()));
        for sequence in [119, 120] {
            let clock = instance.members[0].member.input_checkpoint().unwrap().clock + 16;
            let mut body = Writer::default();
            body.i64(clock); body.byte(1); body.byte(0); body.uint(sequence * 2 + 1);
            body.uint(1); body.int(0); body.byte(0);
            send(&mut instance, body.into_message(build.events.input_batch));
            let (_, frame) = second_queue.try_recv().expect("a receiver must not wait for another owner keyframe");
            let message = Message::parse(&frame).unwrap();
            assert_eq!(message.opcode, build.events.relayed_input.unwrap());
            let mut r = Reader::new(&message.body);
            r.uint().unwrap(); r.i64().unwrap(); assert_eq!(r.byte().unwrap(), 1);
            assert_eq!(r.byte().unwrap(), if sequence == 119 { 0xff } else { 0 });
            assert_eq!(r.uint().unwrap(), sequence * 2 + 1);
            assert_eq!(r.uint().unwrap(), if sequence == 119 { 0 } else { 1 });
        }
    }

    #[tokio::test]
    async fn late_observers_use_the_current_position_weapon_and_respawn_generation_in_both_builds() {
        for build in [crate::build::season2(), crate::build::season3()] {
            let log = log(&format!("spawn-state-{}", build.name));
            let mut members = Vec::new();
            let mut queues = Vec::new();
            for slot in 0..2 {
                let (outgoing, queue) = channel(64);
                let mut member = playing(slot + 1, &log); member.build = build;
                members.push(Seat { member, outgoing, slot: slot as u64 }); queues.push(queue);
            }
            let current = crate::content::Spawn { position: [12., 25., 30.], angle: 0.5 };
            let sender = &mut members[0].member;
            sender.gameplay.as_mut().unwrap().player.position = current;
            sender.gameplay.as_mut().unwrap().player.inventory.selected_weapon = 1;
            let mut instance = instance(WorldKind::Practice, None, members, &log);
            instance.share();
            let (_, frames) = queues[1].try_recv().unwrap();
            let receiver = &instance.members[1].member;
            let remote = receiver.remotes[&1].as_ref().unwrap();
            assert_eq!(remote.inventory.selected_weapon, 1);
            let spawn = super::super::events::ExitAfterlife { health: remote.appearance.health, kind: 1,
                ..super::super::events::ExitAfterlife::spawn(remote.entity, current) }.message(build, &receiver.ids);
            assert!(frames.windows(spawn.len()).any(|part| part == spawn));
            for queue in &mut queues { opcodes(queue); }
            let sender = &mut instance.members[0].member;
            let practice = sender.gameplay.as_mut().unwrap();
            practice.player.position = crate::content::get().practice_zone.spawn;
            practice.player.incarnation += 1;
            instance.show(0); instance.share();
            assert!(opcodes(&mut queues[1]).contains(&build.events.exit_afterlife), "same equipment still needs a respawn");
            instance.share();
            assert!(opcodes(&mut queues[1]).is_empty(), "respawn is applied once");
        }
    }

    #[tokio::test]
    async fn two_barriers_land_and_link_in_a_shared_world_with_large_item_ids_in_both_builds() {
        use crate::content::items::MAG_BARRIER;
        use crate::wire::{Message, Writer};
        for (build, capture) in [(crate::build::season2(), fixture!("season2-barrier-throw-input")),
            (crate::build::season3(), fixture!("season3-barrier-throw-input"))] {
            let log = log(&format!("barriers-{}", build.app_build_id));
            let body = Message::parse(&capture).unwrap().body;
            let decoded = input::decode(build, &body, LOCAL_PLAYER, None).unwrap();
            let request = &decoded.throws[0];
            let raw_id = |id| { let mut w = Writer::default(); w.raw_id(id); w.into_bytes() };
            let mut members = Vec::new();
            let mut queues = Vec::new();
            let mut throws = Vec::new();
            for slot in 0..3 {
                let (outgoing, queue) = channel(64);
                let mut member = playing(slot + 1, &log);
                member.build = build;
                let practice = member.gameplay.as_mut().unwrap();
                practice.player.applied.as_mut().unwrap().ability = MAG_BARRIER;
                let ultimate = crate::content::get().faction(1).unwrap().ultimate;
                practice.player.inventory.grant(build, LOCAL_PLAYER, practice.player.loadout_contents.as_ref().unwrap(), &mut member.ids).unwrap();
                practice.player.inventory.grant_skills(build, LOCAL_PLAYER, MAG_BARRIER, ultimate, &mut member.ids);
                let item = practice.player.inventory.ability().unwrap().0;
                let mut body = body.clone();
                let (old, new) = (raw_id(request.item), raw_id(item));
                assert_eq!(old.len(), new.len());
                let at = body.windows(old.len()).position(|bytes| bytes == old).unwrap();
                body[at..at + old.len()].copy_from_slice(&new);
                // Two real clients generate different projectile IDs, even when their throws match.
                for object in request.object_ids.into_iter().filter(|&id| id != Id::NULL) {
                    let old = raw_id(object);
                    let new = raw_id(Id { low: object.low ^ (slot as u64 + 1), ..object });
                    assert_eq!(old.len(), new.len());
                    for at in 0..=body.len() - old.len() {
                        if body[at..at + old.len()] == old { body[at..at + old.len()].copy_from_slice(&new); }
                    }
                }
                throws.push(crate::wire::message(build.events.input_batch, &body));
                practice.player.input = Some(input::Checkpoint { sequence: decoded.records[0].sequence - 1, clock: 0 });
                members.push(Seat { member, outgoing, slot: slot as u64 });
                queues.push(queue);
            }
            let mut instance = instance(WorldKind::Practice, None, members, &log);
            instance.share();
            for queue in &mut queues { opcodes(queue); }
            for (owner, frame) in throws.into_iter().take(2).enumerate() {
                instance.handle(Input::Client { conn: owner + 1, event: ClientEvent { stream_type: 3,
                    message: Message::parse(&frame).unwrap(), frame } });
                assert!(instance.members[owner].member.gameplay.as_ref().unwrap().player.abilities.deployment.is_some(),
                    "{} owner {}", build.app_build_id, owner + 1);
            }
            for queue in &mut queues { opcodes(queue); }
            // The instance tick creates the remote NPC.
            let landing = Duration::from_millis(request.end.elapsed_ms as u64 + 100);
            for seat in &mut instance.members { seat.member.started = crate::game::time::now() - landing; }
            instance.on_tick();
            let created = opcodes(&mut queues[2]);
            assert_eq!(created.iter().filter(|&&opcode| opcode == build.events.create_npc).count(), 2, "{created:?}");
            instance.on_tick();
            let linked = opcodes(&mut queues[2]);
            assert_eq!(linked.iter().filter(|&&opcode| opcode == build.events.spawn_result).count(), 2, "{linked:?}");
            assert_eq!(instance.members.len(), 3);
            for low in [0x8000_0000, 0x8000_0001] {
                assert!(instance.members[2].member.ids.index(Id { low, ..LOCAL_PLAYER }).is_some(), "distinct NPC handles per owner");
            }
            let (outgoing, mut late) = channel(64);
            let mut member = playing(4, &log); member.build = build;
            instance.members.push(Seat { member, outgoing, slot: 3 });
            instance.share();
            let created = opcodes(&mut late);
            assert_eq!(created.iter().filter(|&&opcode| opcode == build.events.create_npc).count(), 2);
            instance.on_tick();
            let linked = opcodes(&mut late);
            assert_eq!(linked.iter().filter(|&&opcode| opcode == build.events.spawn_result).count(), 2);
            for sender in 0..instance.members.len() {
                let source = &instance.members[sender].member;
                let items = source.inventory().unwrap();
                let deployments = instance.deployment_views(sender);
                assert_eq!(deployments.len(), 2);
                for seat in &instance.members {
                    let Some(Some(remote)) = seat.member.remotes.get(&source.conn()) else { continue; };
                    for deployment in &deployments {
                        let expected = if deployment.owner == seat.member.conn() { deployment.owner_entity } else {
                            seat.member.remotes[&deployment.owner].as_ref().unwrap().deployment_entity(deployment.instance).unwrap()
                        };
                        assert_eq!(counterpart(deployment.sender_entity, seat, remote, items, &deployments), Some(expected));
                    }
                    assert_eq!(counterpart(Id { low: 0x8fff_ffff, ..LOCAL_PLAYER }, seat, remote, items, &deployments), None,
                        "an unknown entity still cannot be relayed");
                }
            }
            if build.codec == crate::build::Codec::Season3 {
                for (sender, capture, captured_wall) in [
                    (0, fixture!("season3-own-shield-shot-input"), 0x114),
                    (1, fixture!("season3-shield-player-shot-input"), 0x8000_0000),
                ] {
                    let message = Message::parse(&capture).unwrap();
                    let captured = input::decode(build, &message.body, LOCAL_PLAYER, None).unwrap();
                    let source = &instance.members[sender].member;
                    let items = source.inventory().unwrap();
                    let deployments = instance.deployment_views(sender);
                    let wall = deployments.iter().find(|view| view.owner == instance.members[0].member.conn()).unwrap();
                    let relayed = input::relay(build, &message.body, LOCAL_PLAYER, None, 100, &mut None, input::RelayOrigin::sender([0.; 3])).unwrap().unwrap();
                    let normalized = relayed.translated(|id| Some(if id == captured.weapon_actions[0].item {
                        items.ammunition()[0].0
                    } else if id == (Id { low: captured_wall, ..LOCAL_PLAYER }) { wall.sender_entity } else { id }));
                    for seat in &instance.members {
                        let Some(Some(remote)) = seat.member.remotes.get(&source.conn()) else { continue; };
                        let expected = if wall.owner == seat.member.conn() { wall.owner_entity } else {
                            seat.member.remotes[&wall.owner].as_ref().unwrap().deployment_entity(wall.instance).unwrap()
                        };
                        let view = normalized.translated(|id| counterpart(id, seat, remote, items, &deployments));
                        let played = view.play(&mut input::Playback::after(-1)).unwrap();
                        assert!(played.ids().contains(&remote.entity), "the shot is shown on the sender's soldier");
                        assert!(played.ids().contains(&expected), "each view sees the shot hit its own copy of the wall");
                    }
                }
            }
            // A claimed hit on an allied wall cannot deal damage. For a hostile wall, the
            // server intersects the original panels and accepts only ammunition-backed shots.
            use crate::game::actions::ProjectileRay;
            let action_frame = match build.codec {
                crate::build::Codec::Season2 => fixture!("season2-m4a1-shot-input"),
                crate::build::Codec::Season3 => fixture!("season3-m4a1-shot-input"),
            };
            let mut action = input::decode(build, &Message::parse(&action_frame).unwrap().body, LOCAL_PLAYER, None).unwrap().weapon_actions.remove(0);
            let deployment = instance.members[0].member.gameplay.as_ref().unwrap().player.abilities.deployment.unwrap();
            let remote_entity = instance.members[2].member.remotes[&1].as_ref().unwrap().deployment_entity(deployment.instance).unwrap();
            let position = request.end.position;
            let mut ray = ProjectileRay { origin: Some([position[0], position[1] + 1., position[2] - 5.]),
                end: [position[0], position[1] + 1., position[2] + 5.], agents: vec![remote_entity], shot: Some((1, 0)), hits: Vec::new() };
            // Align with the actual wall's heading by finding a short authored-panel crossing.
            if deployment.hit(&ray, 10.).is_none() {
                ray.origin = Some([position[0] - 5., position[1] + 1., position[2]]);
                ray.end = [position[0] + 5., position[1] + 1., position[2]];
            }
            assert!(deployment.hit(&ray, 10.).is_some());
            action.rays = vec![ray];
            let shot = super::super::gameplay::AcceptedShot { action, rounds: 1, bonus: crate::build::CombatBonus::default(), late: None, held: 0 };
            for index in [0, 2] { instance.members[index].member.team = Some(super::super::team::Team::Alpha); }
            instance.damage_deployments(2, &shot);
            assert_eq!(instance.members[0].member.gameplay.as_ref().unwrap().player.abilities.deployment, Some(deployment));
            instance.members[2].member.team = Some(super::super::team::Team::Bravo);
            instance.damage_deployments(2, &shot);
            assert_ne!(instance.members[0].member.gameplay.as_ref().unwrap().player.abilities.deployment, Some(deployment));
            let after = instance.members[0].member.gameplay.as_ref().unwrap().player.abilities.deployment;
            let mut missed = shot.clone(); missed.action.rays[0].end[1] += 100.;
            missed.action.rays[0].origin.as_mut().unwrap()[1] += 100.;
            instance.damage_deployments(2, &missed);
            assert_eq!(instance.members[0].member.gameplay.as_ref().unwrap().player.abilities.deployment, after);
            for queue in &mut queues { opcodes(queue); }
            instance.team_command(0, admin::Command::Team(Some(team::Team::Bravo))).unwrap();
            for (index, queue) in queues.iter_mut().enumerate() {
                let seat = &instance.members[index];
                let entity = if index == 0 { deployment.entity } else {
                    seat.member.remotes[&1].as_ref().unwrap().deployment_entity(deployment.instance).unwrap()
                };
                let expected = team::message(build, entity, Some(team::Team::Bravo), &seat.member.ids);
                let mut sent = Vec::new();
                while let Ok((_, frames)) = queue.try_recv() { sent.extend(frames.bytes); }
                assert!(sent.windows(expected.len()).any(|bytes| bytes == expected), "existing shields change team in every view");
            }
            instance.damage_deployments(2, &shot);
            assert_eq!(instance.members[0].member.gameplay.as_ref().unwrap().player.abilities.deployment, after,
                "the authoritative damage rule uses the changed team immediately");

            instance.instances = Arc::new(Instances::new(4, 30, HitChecks::Block).with_collision_improvements(true));
            instance.members[1].member.team = Some(team::Team::Alpha);
            instance.members[1].member.gameplay.as_mut().unwrap().player.abilities.deployment = None;
            let mut stopped = shot.clone();
            stopped.action.item_type = Id::from_guid("6ACD23B05F5FB90F0003BA1A95C668C2").unwrap(); // M249
            let ray = &mut stopped.action.rays[0];
            let origin = ray.origin.unwrap();
            let direction: [f32; 3] = std::array::from_fn(|axis| (ray.end[axis] - origin[axis]) / 10.);
            let (_, panel) = deployment.hit(ray, 10.).unwrap();
            ray.end = std::array::from_fn(|axis| origin[axis] + direction[axis] * panel);
            let feet = [origin[0], origin[1] - 1., origin[2]];
            let victim = &mut instance.members[1].member.gameplay.as_mut().unwrap().player;
            victim.position.position = std::array::from_fn(|axis| feet[axis] + direction[axis] * 8.);
            victim.trail.clear();
            for (shooter, entity) in [(2, remote_entity), (0, deployment.entity)] {
                instance.members[shooter].member.gameplay.as_mut().unwrap().player.position.position = feet;
                let victim = &mut instance.members[1].member.gameplay.as_mut().unwrap().player;
                victim.health = 100.;
                stopped.action.rays[0].agents = vec![entity];
                instance.damage_players(shooter, &stopped);
                assert!(instance.members[1].member.health() < 100, "a confirmed contact crosses the shooter's or ally's Mag Barrier");
            }
            instance.members[1].member.gameplay.as_mut().unwrap().player.health = 100.;
            stopped.action.rays[0].agents = vec![remote_entity];
            stopped.action.rays[0].end = std::array::from_fn(|axis| origin[axis] + direction[axis] * (panel - 2.));
            instance.damage_players(2, &stopped);
            assert_eq!(instance.members[1].member.health(), 100, "a broad-phase candidate alone never extends a miss");
            stopped.action.rays[0].end = std::array::from_fn(|axis| origin[axis] + direction[axis] * panel);
            instance.members[0].member.team = Some(team::Team::Alpha);
            instance.damage_players(2, &stopped);
            assert_eq!(instance.members[1].member.health(), 100, "a hostile Mag Barrier still stops the round");
        }
    }

    #[tokio::test]
    async fn a_dead_players_late_rounds_hit_bots_and_only_earlier_rounds_hit_players() {
        use super::super::team::Team::{Alpha, Bravo};
        let build = crate::build::season3();
        // (fired after the death, against a bot, hits)
        for (fired, bot, hits) in [(-60, false, true), (60, false, false), (60, true, true), (250, true, false)] {
            let (mut instance, _queues) = lockout_world(&[(1, Alpha, 0.), (2, Bravo, 8.)], 0);
            instance.share();
            if bot {
                instance.members[1].member.brain = Some(Box::new(super::super::bots::Brain::new(super::super::bots::Difficulty::Medium, 4)));
            }
            let entity = instance.members[0].member.remotes[&2].as_ref().unwrap().entity;
            let at = |index: usize| instance.members[index].member.gameplay.as_ref().unwrap().player.position.position;
            let (feet, target) = (at(0), at(1));
            let chest = |feet: [f32; 3]| [feet[0], feet[1] + 1.2, feet[2]];
            let mut action = input::decode(build, &crate::wire::Message::parse(&fixture!("season3-m4a1-shot-input")).unwrap().body, LOCAL_PLAYER, None)
                .unwrap().weapon_actions.remove(0);
            let part = Some(Id::from_guid("4F12F96F5E5D4C6E000309340E9B0F55").unwrap());
            action.rays = vec![super::super::actions::ProjectileRay { origin: Some(chest(feet)), end: chest(target), agents: vec![entity],
                shot: Some((2, 0)), hits: vec![super::super::actions::ProjectileHit { entity, position: chest(target), part, impact: chest(target) }] }];
            instance.members[0].member.latency.sample(Duration::from_millis(160));
            instance.members[0].member.gameplay.as_mut().unwrap().player.health = 0.;
            instance.members[1].member.gameplay.as_mut().unwrap().player.health = 1.;
            let shot = super::super::gameplay::AcceptedShot { action, rounds: 1, bonus: crate::build::CombatBonus::default(), late: Some(fired + 80), held: 0 };
            instance.damage_players(0, &shot);
            let alive = instance.members[1].member.gameplay.as_ref().unwrap().player.alive();
            assert_eq!(alive, !hits, "fired {fired} ms after the death, bot {bot}");
            assert_eq!(instance.members[0].member.stats.kills, i32::from(hits), "the dead shooter gets the kill");
        }
    }

    /// A modified client aims beside a soldier and reports the hit as a headshot.
    #[tokio::test]
    #[ignore = "open gap: the reported body part is not checked against the impact"]
    async fn a_reported_headshot_beside_the_soldier_deals_no_damage() {
        use super::super::team::Team::{Alpha, Bravo};
        let build = crate::build::season3();
        let mut damage = Vec::new();
        for beside in [1., 2., 3., 3.5, 5.] {
            let (mut instance, _queues) = lockout_world(&[(1, Alpha, 0.), (2, Bravo, 8.)], 0);
            instance.share();
            let entity = instance.members[0].member.remotes[&2].as_ref().unwrap().entity;
            let at = |index: usize| instance.members[index].member.gameplay.as_ref().unwrap().player.position.position;
            let (feet, target) = (at(0), at(1));
            let (forward, length) = ([target[0] - feet[0], target[2] - feet[2]], distance(feet, target));
            let origin = [feet[0], feet[1] + 1.2, feet[2]];
            let impact = [target[0] - forward[1] / length * beside, target[1] + 1.2, target[2] + forward[0] / length * beside];
            let mut action = input::decode(build, &crate::wire::Message::parse(&fixture!("season3-m4a1-shot-input")).unwrap().body, LOCAL_PLAYER, None)
                .unwrap().weapon_actions.remove(0);
            let part = Some(super::super::damage_feedback::body_part(crate::content::TargetPart::Head));
            action.rays = vec![super::super::actions::ProjectileRay { origin: Some(origin), end: impact, agents: vec![entity],
                shot: Some((2, 0)), hits: vec![super::super::actions::ProjectileHit { entity, position: impact, part, impact }] }];
            let shot = super::super::gameplay::AcceptedShot { action, rounds: 1, bonus: crate::build::CombatBonus::default(), late: None, held: 0 };
            let before = instance.members[1].member.health();
            instance.damage_players(0, &shot);
            damage.push((beside, before - instance.members[1].member.health()));
        }
        assert!(damage.iter().all(|&(_, damage)| damage == 0), "(metres beside, damage): {damage:?}");
    }

    #[tokio::test]
    async fn a_round_held_up_behind_newer_movement_is_checked_where_it_was_fired() {
        use super::super::team::Team::{Alpha, Bravo};
        let build = crate::build::season3();
        // (held up, hits): the shooter ran on after the round, which then arrived 211 ms late.
        for (held, hits) in [(211, true), (0, false)] {
            let (mut instance, _queues) = lockout_world(&[(1, Alpha, 0.), (2, Bravo, 8.)], 0);
            instance.share();
            let entity = instance.members[0].member.remotes[&2].as_ref().unwrap().entity;
            let at = |index: usize| instance.members[index].member.gameplay.as_ref().unwrap().player.position.position;
            let (feet, target) = (at(0), at(1));
            let chest = |feet: [f32; 3]| [feet[0], feet[1] + 1.2, feet[2]];
            let mut action = input::decode(build, &crate::wire::Message::parse(&fixture!("season3-m4a1-shot-input")).unwrap().body, LOCAL_PLAYER, None)
                .unwrap().weapon_actions.remove(0);
            let part = Some(Id::from_guid("4F12F96F5E5D4C6E000309340E9B0F55").unwrap());
            action.rays = vec![super::super::actions::ProjectileRay { origin: Some(chest(feet)), end: chest(target), agents: vec![entity],
                shot: Some((2, 0)), hits: vec![super::super::actions::ProjectileHit { entity, position: chest(target), part, impact: chest(target) }] }];
            instance.members[0].member.started -= Duration::from_secs(5);
            let now = instance.members[0].member.server_clock();
            let player = &mut instance.members[0].member.gameplay.as_mut().unwrap().player;
            player.trail.clear();
            player.trail.record(now - 300, feet);
            player.position.position = [feet[0] - 2. * MUZZLE_TOLERANCE, feet[1], feet[2]];
            player.trail.record(now, player.position.position);
            instance.members[1].member.gameplay.as_mut().unwrap().player.health = 1.;
            let shot = super::super::gameplay::AcceptedShot { action, rounds: 1, bonus: crate::build::CombatBonus::default(), late: None, held };
            instance.damage_players(0, &shot);
            assert_eq!(instance.members[1].member.gameplay.as_ref().unwrap().player.alive(), !hits, "held up for {held} ms");
        }
    }

    #[tokio::test]
    async fn a_players_hit_on_a_soldier_in_or_behind_the_payload_counts() {
        use super::super::team::Team::{Alpha, Bravo};
        let build = crate::build::season3();
        let (mut instance, _queues) = lockout_world(&[(1, Alpha, 0.), (2, Bravo, 60.)], 0);
        instance.share();
        let map = build.matchmaking.maps.iter().find(|map| map.key == "esperanza").unwrap();
        let rules = build.matchmaking.modes.iter().find(|mode| mode.key == "escort").unwrap().rules.as_ref().unwrap();
        let mut escort = super::super::escort::Escort::new(map.loading.as_ref().unwrap().escort.as_ref().unwrap(), rules.escort.as_ref().unwrap());
        escort.open_defenders();
        let payload = escort.position();
        instance.escort = Some(escort);
        let entity = instance.members[0].member.remotes[&2].as_ref().unwrap().entity;
        let mut action = input::decode(build, &crate::wire::Message::parse(&fixture!("season3-m4a1-shot-input")).unwrap().body, LOCAL_PLAYER, None)
            .unwrap().weapon_actions.remove(0);
        for (place, past) in [("in the payload", 0.), ("behind it", 4.)] {
            let feet = [payload[0] - 6., payload[1], payload[2]];
            instance.members[0].member.gameplay.as_mut().unwrap().player.position.position = feet;
            let victim = &mut instance.members[1].member.gameplay.as_mut().unwrap().player;
            victim.position.position = [payload[0] + past, payload[1], payload[2]];
            victim.trail.clear();
            victim.health = 100.;
            let (origin, impact) = (above(feet, 1.2), above(victim.position.position, 1.2));
            action.rays = vec![crate::game::actions::ProjectileRay { origin: Some(origin), end: impact, agents: vec![entity], shot: Some((1, 0)),
                hits: vec![crate::game::actions::ProjectileHit { entity, impact, position: impact,
                    part: Some(super::super::damage_feedback::body_part(crate::content::TargetPart::UpperBody)) }] }];
            let shot = super::super::gameplay::AcceptedShot { action: action.clone(), rounds: 1, bonus: crate::build::CombatBonus::default(), late: None, held: 0 };
            instance.damage_players(0, &shot);
            assert!(instance.members[1].member.health() < 100, "the client's payload stops no rounds: a soldier {place} is hit");
        }
    }

    #[tokio::test]
    async fn other_members_see_a_members_aim_throw_and_explosion() {
        let log = log("uses");
        let (first, _first_queue) = channel(64);
        let (second, mut second_queue) = channel(64);
        let mut instance = instance(WorldKind::Practice, None, vec![Seat { member: playing(1, &log), outgoing: first, slot: 0 }, Seat { member: playing(2, &log), outgoing: second, slot: 1 }], &log);
        let events = &crate::build::season3().events;
        // The first member holds the frag preset, which the captured throw uses.
        let member = &mut instance.members[0].member;
        let practice = member.gameplay.as_mut().unwrap();
        practice.on_loadout(crate::build::season3(), crate::content::get().loadouts[0].id.into(), &mut member.ids).unwrap();
        instance.share();
        opcodes(&mut second_queue);
        let send = |instance: &mut Instance, frame: Vec<u8>| {
            let event = ClientEvent { stream_type: 3, message: crate::wire::Message::parse(&frame).unwrap(), frame };
            instance.handle(Input::Client { conn: 1, event });
        };
        // Aiming down sights reaches the soldier as its state bits.
        send(&mut instance, crate::wire::hex::decode("161180808080100102010101").unwrap());
        assert_eq!(opcodes(&mut second_queue), [events.health_snapshot]);
        // An accepted throw flies on the other client, and the grenade explodes there at its handover.
        instance.members[0].member.relayed = None;
        instance.members[0].member.gameplay.as_mut().unwrap().player.input = None;
        send(&mut instance, fixture!("season3-frag-throw-input"));
        assert_eq!(opcodes(&mut second_queue), [events.id_table, events.throw_confirmation]);
        let member = &mut instance.members[0].member;
        let practice = member.gameplay.as_mut().unwrap();
        let handover = practice.player.abilities.grenades[0].grenade.handover_at;
        practice.tick(crate::build::season3(), &mut member.ids, handover);
        instance.show(0);
        assert_eq!(opcodes(&mut second_queue), [events.id_table, events.skill_start]);
    }

    fn playing_for(conn: usize, build: &'static crate::build::Build, log: &EventLog) -> Member {
        let mut member = Member::new(build, World { kind: WorldKind::Practice, map: crate::content::get().practice_zone.map },
            IdTable::default(), Admission::new(&[0; 32], &build.app_build_id, "test-auth"),
            log.clone(), conn, Settings::default(), PlayerData::default(), crate::game::playlists::defaults(build));
        member.ready = true;
        member.ids.add(&[Id::NULL, LOCAL_PLAYER]);
        let player = &mut member.gameplay.as_mut().unwrap().player;
        player.phase = super::super::player::Phase::Playing;
        let faction = crate::content::get().faction(1).unwrap();
        player.applied = Some(super::super::player::Applied { faction: 1, ability: faction.abilities[0], character: None });
        player.loadout_contents = Some(crate::content::get().loadouts[0].clone());
        player.input = Some(input::Checkpoint { sequence: 896, clock: 0 });
        member
    }

    fn equip_gsk_skill(member: &mut Member, ability: Id, seq: u32, now: u64) {
        let ids = &mut member.ids;
        let gameplay = member.gameplay.as_mut().unwrap();
        gameplay.player.faction = Some((11, ability, seq));
        gameplay.player.apply_faction(member.build, ids, now);
    }

    fn equip_test_gadget(member: &mut Member, gadget_id: Id, template: &super::super::actions::ThrowRequest) -> Id {
        let build = member.build;
        let ids = &mut member.ids;
        let gameplay = member.gameplay.as_mut().unwrap();
        let mut loadout = crate::content::get().loadouts[0].clone();
        loadout.gadget = Some(gadget_id);
        gameplay.player.inventory.grant(build, LOCAL_PLAYER, &loadout, ids).unwrap();
        let crate::content::Mechanic::ThrownImpact(impact) = crate::content::get().ability(gadget_id).unwrap().mechanic.unwrap() else {
            panic!("expected ThrownImpact");
        };
        let mut probe_req = template.clone();
        probe_req.object_ids = [Id { low: 0x9999, ..LOCAL_PLAYER }, Id { low: 0x999A, ..LOCAL_PLAYER }];
        probe_req.fuse_ms = match impact.detonation {
            crate::content::Detonation::Impact | crate::content::Detonation::Triggered => -1,
            _ => 1000,
        };
        (0..1024u64)
            .map(|low| Id { low, ..LOCAL_PLAYER })
            .find(|&id| {
                probe_req.item = id;
                gameplay.player.inventory.clone().consume_throw(&probe_req).is_some()
            })
            .expect("granted gadget instance")
    }

    fn spawn_shock_wire_for(instance: &mut Instance, owner: usize, pos: [f32; 3], seq: u64, now: u64) -> Id {
        let member = &mut instance.members[owner].member;
        let build = member.build;
        let item = Id::from_guid("93D30865621F74B10002FA441E95E62A").unwrap();
        let crate::content::Mechanic::ShockWire(cfg) = crate::content::get().ability(item).unwrap().mechanic.unwrap() else {
            panic!("shock wire mechanic");
        };
        let skill_instance = Id { low: 0x500 + seq + (owner as u64) * 16, high: 0x2_0000_0000 };
        let object = Id { low: 0x600 + seq + (owner as u64) * 16, high: 0x2_0000_0000 };
        member.ids.add(&[cfg.object.script, cfg.equip_script]);
        let start = super::super::skills::StartRequest {
            actor: LOCAL_PLAYER,
            scripts: [cfg.object.script, cfg.equip_script, cfg.equip_script],
            instance: skill_instance,
            arguments: vec![super::super::skills::Argument { type_name: "float3".into(), text: format!("{} {} {}", pos[0], pos[1], pos[2]) }],
            flags: 0,
            reused_instance: false,
        };
        let gameplay = member.gameplay.as_mut().unwrap();
        gameplay.player.abilities.on_skill_start(build, &mut gameplay.player.inventory, &start, &mut member.ids, now, pos);
        instance.resolve_member_shock_wires(owner);
        let member = &mut instance.members[owner].member;
        let obj_req = super::super::skills::ObjectRequest {
            source: skill_instance,
            node: cfg.object.spawn_node,
            object,
            type_id: cfg.object.type_id,
            bound: false,
            position: pos,
            rotation: [0., 0., 1.],
        };
        member.gameplay.as_mut().unwrap().player.abilities.on_object(build, &obj_req, &mut member.ids).unwrap();
        instance.show(owner);
        object
    }

    #[tokio::test]
    async fn shock_wire_dot_bullet_immunity_destruction_and_hijack_in_both_builds() {
        use super::super::team::Team::{Alpha, Bravo};
        let item = Id::from_guid("93D30865621F74B10002FA441E95E62A").unwrap();
        let base_throw = input::decode(crate::build::season3(),
            &crate::wire::Message::parse(&fixture!("season3-frag-throw-input")).unwrap().body,
            LOCAL_PLAYER, None).unwrap().throws.remove(0);
        for build in [crate::build::season2(), crate::build::season3()] {
            let log = log("shock-wire-world");
            let mut members = Vec::new();
            let mut queues = Vec::new();
            // 0: GSK Alpha owner, 1: Bravo enemy, 2: Alpha ally, 3: Bravo hijacker (with 3 wires later)
            for (idx, team, x) in [(1usize, Alpha, 0.0f32), (2, Bravo, 1.0), (3, Alpha, 1.0), (4, Bravo, 50.0)] {
                let mut m = playing_for(idx, build, &log);
                m.team = Some(team);
                m.started -= Duration::from_secs(60);
                m.gameplay.as_mut().unwrap().player.position.position = [x, 0., 0.];
                let (out, q) = channel(64);
                queues.push(q);
                members.push(Seat { member: m, outgoing: out, slot: idx as u64 - 1 });
            }
            let mut instance = instance(WorldKind::Practice, None, members, &log);
            equip_gsk_skill(&mut instance.members[0].member, item, 1, 1000);
            equip_gsk_skill(&mut instance.members[3].member, item, 1, 1000);
            instance.share();
            for q in &mut queues { opcodes(q); }

            let now = instance.members[0].member.server_clock();
            let wire1 = spawn_shock_wire_for(&mut instance, 0, [0.5, 0., 0.], 1, now);
            assert_eq!(instance.members[0].member.gameplay.as_ref().unwrap().player.abilities.active_shock_wires().len(), 1);

            // First tick deals -12 to Bravo (idx 1), spares Alpha owner (idx 0) and Alpha ally (idx 2).
            instance.shock_wires();
            let health = |w: &Instance, i: usize| w.members[i].member.gameplay.as_ref().unwrap().player.shown_health();
            assert_eq!(health(&instance, 1), 88);
            assert_eq!(health(&instance, 0), 100, "deployer immune to own Shock Wire");
            assert_eq!(health(&instance, 2), 100, "allies immune to friendly Shock Wire");
            assert!(instance.members[1].member.gameplay.as_ref().unwrap().player.abilities.shock_victim.is_some());

            // Advancing enemy's clock by 500ms deals second -12 tick.
            instance.members[1].member.started -= Duration::from_millis(500);
            instance.shock_wires();
            assert_eq!(health(&instance, 1), 76);

            // Stepping outside 2.5m clears Skill016 status immediately.
            instance.members[1].member.gameplay.as_mut().unwrap().player.position.position = [10., 0., 0.];
            instance.shock_wires();
            assert!(instance.members[1].member.gameplay.as_ref().unwrap().player.abilities.shock_victim.is_none());

            // Bullets CANNOT damage or destroy Shock Wire.
            let action_frame = match build.codec {
                crate::build::Codec::Season2 => fixture!("season2-m4a1-shot-input"),
                crate::build::Codec::Season3 => fixture!("season3-m4a1-shot-input"),
            };
            let mut action = input::decode(build, &crate::wire::Message::parse(&action_frame).unwrap().body, LOCAL_PLAYER, None)
                .unwrap().weapon_actions.remove(0);
            let viewed_wire = instance.members[1].member.remotes[&1].as_ref().unwrap().shock_wire_entity(wire1).unwrap();
            action.rays = vec![crate::game::actions::ProjectileRay {
                origin: Some([0.5, 1., -4.]), end: [0.5, 1., 4.], agents: vec![viewed_wire], shot: Some((1, 0)), hits: Vec::new(),
            }];
            let shot = super::super::gameplay::AcceptedShot { action, rounds: 1, bonus: crate::build::CombatBonus::default(), late: None, held: 0 };
            instance.damage_deployments(1, &shot);
            assert_eq!(instance.members[0].member.gameplay.as_ref().unwrap().player.abilities.active_shock_wires().len(), 1);

            // Melee destroys hostile Shock Wire and awards score.
            instance.members[1].member.gameplay.as_mut().unwrap().player.position.position = [0.6, 0., 0.];
            let mut w = crate::wire::Writer::with_ids(&instance.members[1].member.ids);
            w.raw_id(viewed_wire);
            for c in [0.5f32, 0., 0.] { w.float(c); }
            if build.codec == crate::build::Codec::Season3 { w.byte(1); }
            let melee_body = w.into_bytes();
            let before_score = instance.members[1].member.stats.score;
            instance.melee(1, &melee_body);
            assert!(instance.members[0].member.gameplay.as_ref().unwrap().player.abilities.active_shock_wires().is_empty());
            assert!(instance.members[1].member.stats.score > before_score);

            // BLAST explosion destroys hostile Shock Wire.
            instance.members[0].member.started -= Duration::from_millis(3500);
            let now = instance.members[0].member.server_clock();
            {
                let m0 = &mut instance.members[0].member;
                let now = m0.server_clock();
                let g0 = m0.gameplay.as_mut().unwrap();
                g0.player.abilities.tick(build, &mut g0.player.inventory, &mut m0.ids, now, now);
            }
            let _wire2 = spawn_shock_wire_for(&mut instance, 0, [0.5, 0., 0.], 2, now);
            instance.members[2].member.gameplay.as_mut().unwrap().player.position.position = [20., 0., 0.];
            let blast_weapon = Id::from_guid("5C421F5C5FCDF4600002D876115C6466").unwrap();
            let blast = build.blasts[&blast_weapon];
            let device_stat = |instance: &Instance, stat| instance.members[1].member.match_badge_stats.get(stat).copied().unwrap_or(0);
            use super::super::progression::challenge_stat::{DEVICE_DAMAGE, GADGET_DEVICE_DAMAGE};
            let melee_damage = device_stat(&instance, DEVICE_DAMAGE);
            assert!(melee_damage > 0, "melee on a Shock Wire counts as equipment damage");
            instance.explode(1, blast_weapon, [0.5, 0.2, 0.], blast, None, None, None);
            assert!(instance.members[0].member.gameplay.as_ref().unwrap().player.abilities.active_shock_wires().is_empty());
            // A frag's blast counts as equipment damage and as gadget damage to equipment.
            assert!(device_stat(&instance, DEVICE_DAMAGE) > melee_damage);
            assert!(device_stat(&instance, GADGET_DEVICE_DAMAGE) > 0);
            instance.members[2].member.gameplay.as_mut().unwrap().player.position.position = [1., 0., 0.];

            // Lockout / EMP destroys hostile Shock Wire.
            instance.members[0].member.started -= Duration::from_millis(3500);
            let now = instance.members[0].member.server_clock();
            {
                let m0 = &mut instance.members[0].member;
                let now = m0.server_clock();
                let g0 = m0.gameplay.as_mut().unwrap();
                g0.player.abilities.tick(build, &mut g0.player.inventory, &mut m0.ids, now, now);
            }
            let _wire3 = spawn_shock_wire_for(&mut instance, 0, [0.5, 0., 0.], 3, now);
            let emp_item = Id::from_guid("5C421F5C5FCDF5060002D8869C565466").unwrap();
            let mut emp_req = base_throw.clone();
            emp_req.object_ids = [Id { low: 0x650, ..LOCAL_PLAYER }, Id { low: 0x651, ..LOCAL_PLAYER }];
            emp_req.origin = [0.6, 1., 0.];
            emp_req.end.position = [0.6, 0., 0.];
            emp_req.end.elapsed_ms = 0;
            emp_req.fuse_ms = -1;
            emp_req.echo.sequence += 1;
            let t_emp = instance.members[1].member.server_clock();
            {
                let m1 = &mut instance.members[1].member;
                emp_req.item = equip_test_gadget(m1, emp_item, &emp_req);
                let g1 = m1.gameplay.as_mut().unwrap();
                g1.player.abilities.on_throws(build, &mut g1.player.inventory, &[emp_req], &mut m1.ids, t_emp, 0, [0.6, 1., 0.]);
                g1.player.abilities.tick(build, &mut g1.player.inventory, &mut m1.ids, t_emp + 100, t_emp + 100);
            }
            instance.lockout();
            assert!(instance.members[0].member.gameplay.as_ref().unwrap().player.abilities.active_shock_wires().is_empty(),
                "EMP destroys Shock Wire via lockout sweep");

            // Hijack flips ownership, evicts hijacker's oldest (at 3 max), and swaps affected targets immediately!
            instance.members[0].member.started -= Duration::from_millis(3500);
            let now = instance.members[0].member.server_clock();
            {
                let m0 = &mut instance.members[0].member;
                let now = m0.server_clock();
                let g0 = m0.gameplay.as_mut().unwrap();
                g0.player.abilities.tick(build, &mut g0.player.inventory, &mut m0.ids, now, now);
            }
            let wire4 = spawn_shock_wire_for(&mut instance, 0, [0.5, 0., 0.], 4, now);
            // Put idx 2 (Alpha teammate) inside [0.5, 0, 0] and idx 1 (Bravo enemy) at [0.5, 0, 0] -> idx 1 is shocked+damaged, idx 2 is slow-only (unshocked, full HP), idx 0 (owner) unaffected!
            instance.members[0].member.gameplay.as_mut().unwrap().player.position.position = [0.5, 0., 0.];
            instance.members[1].member.gameplay.as_mut().unwrap().player.position.position = [0.6, 0., 0.];
            instance.members[2].member.gameplay.as_mut().unwrap().player.position.position = [0.5, 0., 0.];
            instance.members[2].member.gameplay.as_mut().unwrap().player.health = 100.;
            instance.shock_wires();
            assert!(instance.members[0].member.gameplay.as_ref().unwrap().player.abilities.shock_victim.is_none(), "owner unaffected");
            assert!(instance.members[1].member.gameplay.as_ref().unwrap().player.abilities.shock_victim.is_some_and(|v| v.shocked));
            assert!(instance.members[2].member.gameplay.as_ref().unwrap().player.abilities.shock_victim.is_some_and(|v| !v.shocked && v.graph.is_none()), "friendly is slow-only without shock");
            assert_eq!(instance.members[2].member.gameplay.as_ref().unwrap().player.health, 100., "friendly takes zero damage");
            instance.members[0].member.gameplay.as_mut().unwrap().player.position.position = [10., 0., 0.];

            // Give hijacker (idx 3, Bravo) 3 existing active wires far away, then move idx 3 near [0.5, 0, 0] and hijack wire4.
            for k in 0..3u64 {
                instance.members[3].member.started -= Duration::from_millis(4000);
                let t = instance.members[3].member.server_clock();
                {
                    let m3 = &mut instance.members[3].member;
                    let g3 = m3.gameplay.as_mut().unwrap();
                    g3.player.abilities.tick(build, &mut g3.player.inventory, &mut m3.ids, t, t);
                }
                spawn_shock_wire_for(&mut instance, 3, [40. + k as f32 * 4., 0., 0.], 10 + k, t);
            }
            assert_eq!(instance.members[3].member.gameplay.as_ref().unwrap().player.abilities.active_shock_wires().len(), 3);
            instance.members[3].member.gameplay.as_mut().unwrap().player.position.position = [1.5, 0., 0.];
            let hijack_cfg = hijack_data();
            let viewed_wire4 = instance.members[3].member.remotes[&1].as_ref().unwrap().shock_wire_entity(wire4).unwrap();
            let targets = super::super::skills::Targets {
                actor: LOCAL_PLAYER,
                instance: Id { low: 0x777, high: 0x1_0000_0000 },
                node: 43563,
                camera: [1.5, 1.5, 0.],
                entities: vec![(viewed_wire4, [0.5, 0., 0.])],
            };
            instance.members[3].member.ids.add(&[targets.instance]);
            instance.hijack(3, &targets, &hijack_cfg);
            assert!(instance.members[0].member.gameplay.as_ref().unwrap().player.abilities.active_shock_wires().is_empty());
            assert_eq!(instance.members[3].member.gameplay.as_ref().unwrap().player.abilities.active_shock_wires().len(), 3,
                "hijacker stays capped at 3 wires");
            // Newly Bravo wire flips Bravo (idx 1) to friendly slow-only and shocks Alpha (idx 2)!
            assert!(instance.members[1].member.gameplay.as_ref().unwrap().player.abilities.shock_victim.is_some_and(|v| !v.shocked && v.graph.is_none()));
            assert!(instance.members[2].member.gameplay.as_ref().unwrap().player.abilities.shock_victim.is_some_and(|v| v.shocked));
        }
    }

    #[tokio::test]
    async fn ads_intercepts_all_gadgets_skills_and_blasts_and_handles_hitbox_emp_lockout_hijack() {
        use super::super::team::Team::{Alpha, Bravo};
        let ads_id = Id::from_guid("93D30865621F870E0002BAC0D7BDD89E").unwrap();
        let crate::content::Mechanic::DeployedNpc(ads_npc) = crate::content::get().ability(ads_id).unwrap().mechanic.unwrap() else {
            panic!("ads npc");
        };
        let base_throw = input::decode(crate::build::season3(),
            &crate::wire::Message::parse(&fixture!("season3-frag-throw-input")).unwrap().body,
            LOCAL_PLAYER, None).unwrap().throws.remove(0);

        for build in [crate::build::season2(), crate::build::season3()] {
            let log = log("ads-world");
            // 0: Alpha ADS owner at [0, 0, 0]; 1: Bravo thrower at [3, 0, 0]; 2: Alpha ally thrower at [3, 0, 0]
            let mut members = Vec::new();
            let mut queues = Vec::new();
            for (idx, team, x) in [(1usize, Alpha, 0.0f32), (2, Bravo, 3.0), (3, Alpha, 3.0)] {
                let mut m = playing_for(idx, build, &log);
                m.team = Some(team);
                m.started -= Duration::from_secs(60);
                m.gameplay.as_mut().unwrap().player.position.position = [x, 0., 0.];
                let (out, q) = channel(64);
                queues.push(q);
                members.push(Seat { member: m, outgoing: out, slot: idx as u64 - 1 });
            }
            let mut instance = instance(WorldKind::Practice, None, members, &log);
            equip_gsk_skill(&mut instance.members[0].member, ads_id, 1, 1000);
            instance.share();
            for q in &mut queues { opcodes(q); }

            // Link Alpha's ADS at [0, 0, 0] via real throw + ticks
            let now0 = instance.members[0].member.server_clock();
            let mut ads_req = base_throw.clone();
            ads_req.origin = [0., 0.5, 0.];
            ads_req.end.position = [0., 0., 0.];
            ads_req.end.elapsed_ms = 50;
            ads_req.object_ids = [Id { low: 0x401, ..LOCAL_PLAYER }, Id { low: 0x402, ..LOCAL_PLAYER }];
            ads_req.fuse_ms = -1;
            ads_req.echo.sequence = base_throw.echo.sequence + 1;
            {
                let m0 = &mut instance.members[0].member;
                let g0 = m0.gameplay.as_mut().unwrap();
                ads_req.item = g0.player.inventory.ability().unwrap().0;
                g0.player.abilities.on_throws(build, &mut g0.player.inventory, &[ads_req.clone()], &mut m0.ids, now0, 0, [0., 0., 0.]);
                let linked_at = now0 + 100 + ads_npc.spawn_delay_ms;
                g0.player.abilities.tick(build, &mut g0.player.inventory, &mut m0.ids, linked_at, linked_at);
                g0.player.abilities.tick(build, &mut g0.player.inventory, &mut m0.ids, linked_at + 1, linked_at + 1);
            }
            let ads = instance.members[0].member.gameplay.as_ref().unwrap().player.abilities.deployment.unwrap();
            assert!(ads.linked());
            instance.show(0);
            for q in &mut queues { opcodes(q); }

            // Intercept ALL 6 enemy gadgets + enemy Firebomb thrown skill entering 7m radius
            let enemy_throwables = [
                "5C421F5C5FCDF4600002D876115C6466", // Frag
                "5C421F5C5FCDF9F80002D8BA5BA75C52", // Sticky
                "5C421F5C5FCDF5060002D8869C565466", // EMP
                "5C421F5C5FCDF94F0002D8AE59999EB6", // Smoke
                "5C421F5C5FCDF5BA0002D89095A8DA37", // Flashbang
                "5C421F5C5FCDF9AD0002D8B470659181", // Proximity Mine
                "271647AA623A91630002DF77126361F6", // Biovida Boost (thrown skill device)
            ];
            let mut catches_expected = 0u32;
            for (i, guid) in enemy_throwables.iter().enumerate() {
                let g_id = Id::from_guid(guid).unwrap();
                let mut req = base_throw.clone();
                req.origin = [4., 1., 0.];
                req.end.position = [1., 0., 0.];
                req.end.elapsed_ms = 200;
                req.counter = (i + 1) as u8;
                req.echo.sequence = base_throw.echo.sequence + i as u32 + 1;
                let thrown_at = instance.members[1].member.server_clock();
                let m1 = &mut instance.members[1].member;
                match crate::content::get().ability(g_id).and_then(|a| a.mechanic) {
                    Some(crate::content::Mechanic::ThrownScript(_)) => {
                        let g1 = m1.gameplay.as_mut().unwrap();
                        g1.player.faction = Some((7, g_id, i as u32 + 1));
                        g1.player.apply_faction(build, &mut m1.ids, thrown_at);
                        req.item = g1.player.inventory.ability().unwrap().0;
                        req.object_ids = [Id::NULL, Id::NULL];
                        req.fuse_ms = -1;
                    }
                    Some(crate::content::Mechanic::ThrownImpact(impact)) => {
                        req.item = equip_test_gadget(m1, g_id, &req);
                        req.object_ids = [Id { low: 0x700 + i as u64 * 2, ..LOCAL_PLAYER }, Id { low: 0x701 + i as u64 * 2, ..LOCAL_PLAYER }];
                        req.fuse_ms = match impact.detonation {
                            crate::content::Detonation::Impact | crate::content::Detonation::Triggered => -1,
                            _ => 1000,
                        };
                    }
                    other => panic!("unexpected mechanic for {guid}: {other:?}"),
                }
                let g1 = m1.gameplay.as_mut().unwrap();
                g1.player.abilities.on_throws(build, &mut g1.player.inventory, std::slice::from_ref(&req), &mut m1.ids, thrown_at, 0, [4., 1., 0.]);
                assert_eq!(instance.members[1].member.gameplay.as_ref().unwrap().player.abilities.grenades.len(), 1);
                instance.ads_interceptions();
                assert!(instance.members[1].member.gameplay.as_ref().unwrap().player.abilities.grenades.is_empty(),
                    "ADS intercepted throwable {guid}");
                {
                    let catcher = build.events.catcher;
                    for queue in &mut queues {
                        let mut reader = crate::wire::FrameReader::default();
                        while let Ok((_, frames)) = queue.try_recv() { reader.push(&frames); }
                        let mut received = false;
                        while let Some(frame) = reader.next_frame().unwrap() {
                            let message = crate::wire::Message::parse(&frame).unwrap();
                            if message.opcode != catcher { continue; }
                            let mut body = crate::wire::Reader::new(&message.body);
                            assert_eq!(body.int().unwrap(), 1);
                            body.uint().unwrap(); body.uint().unwrap();
                            assert_eq!(body.int().unwrap(), super::super::skills::ads::CATCHER_NODE);
                            body.boolean().unwrap(); body.uint().unwrap();
                            body.finite_vec3().unwrap();
                            assert_eq!(body.byte().unwrap(), req.counter, "every view removes the exact throw, including later counters");
                            assert_eq!(body.boolean().unwrap(), req.object_ids[1] != Id::NULL);
                            received = true;
                        }
                        assert!(received, "the catcher result reaches every view");
                    }
                }
                catches_expected += 1;
            }

            // Friendly gadget is NOT intercepted
            let mut ally_req = base_throw.clone();
            let frag_id = Id::from_guid("5C421F5C5FCDF4600002D876115C6466").unwrap();
            ally_req.object_ids = [Id { low: 0x750, ..LOCAL_PLAYER }, Id { low: 0x751, ..LOCAL_PLAYER }];
            ally_req.origin = [4., 1., 0.];
            ally_req.end.position = [1., 0., 0.];
            ally_req.fuse_ms = 1000;
            ally_req.echo.sequence = base_throw.echo.sequence + 1;
            let t_ally = instance.members[2].member.server_clock();
            let m2 = &mut instance.members[2].member;
            ally_req.item = equip_test_gadget(m2, frag_id, &ally_req);
            let g2 = m2.gameplay.as_mut().unwrap();
            g2.player.abilities.on_throws(build, &mut g2.player.inventory, &[ally_req], &mut m2.ids, t_ally, 0, [4., 1., 0.]);
            instance.ads_interceptions();
            assert_eq!(instance.members[2].member.gameplay.as_ref().unwrap().player.abilities.grenades.len(), 1);

            // Hostile flying Deployment (e.g. Mag Barrier / Medkit) is intercepted in flight
            let mut fly_req = base_throw.clone();
            fly_req.origin = [8., 1., 0.];
            fly_req.end.position = [1., 0., 0.];
            fly_req.end.elapsed_ms = 200;
            let t_fly = instance.members[1].member.server_clock();
            let flying_dep = super::super::skills::Deployment::accepted(&fly_req, crate::content::items::deployed_npc(),
                crate::content::items::MAG_BARRIER, fly_req.input_clock, t_fly.saturating_sub(150),
                Id { low: 0x760, ..LOCAL_PLAYER }, Id { low: 0x761, ..LOCAL_PLAYER });
            instance.members[1].member.ids.add(&flying_dep.npc_resources());
            instance.members[1].member.ids.add(&[flying_dep.instance, flying_dep.entity]);
            instance.members[1].member.gameplay.as_mut().unwrap().player.abilities.deployment = Some(flying_dep);
            instance.ads_interceptions();
            assert!(instance.members[1].member.gameplay.as_ref().unwrap().player.abilities.deployment.is_none());
            catches_expected += 1;

            // Hostile blast projectile (M79 grenade launcher) is intercepted by ADS
            let (&blast_weapon, _) = build.blasts.iter().find(|(_, b)| b.max_radius > 0.).unwrap();
            assert!(instance.ads_catch_segment(1, [9., 1., 0.], [1., 1., 0.], None));
            let _ = blast_weapon;
            catches_expected += 1;

            assert_eq!(instance.members[0].member.gameplay.as_ref().unwrap().player.abilities.deployment.unwrap().catches(), catches_expected);
            assert_eq!(instance.members[0].member.stats.score, catches_expected as i32 * 50, "GrenadeDefuse scores +50 per catch");
            assert_eq!(instance.members[1].member.gameplay.as_ref().unwrap().player.ads_destroyed_gadgets,
                catches_expected as i32, "each interception advances the thrower's blocked-gadget HUD counter");

            let sent_owner = opcodes(&mut queues[0]);
            let sent_remote = opcodes(&mut queues[1]);
            assert!(sent_owner.contains(&build.events.catcher), "the owner sees the catch");
            assert!(sent_remote.contains(&build.events.catcher), "observers see the catch");

            // Hijacking ADS cancels it (kill_on_hijack) and starts the normal cooldown; Practice shortens it.
            let ads_remote = instance.members[1].member.remotes[&1].as_ref().unwrap().deployment_entity(ads.instance).unwrap();
            let hijack_cfg = hijack_data();
            let targets = super::super::skills::Targets {
                actor: LOCAL_PLAYER,
                instance: Id { low: 0x799, high: 0x1_0000_0000 },
                node: 43563,
                camera: [3., 1.5, 0.],
                entities: vec![(ads_remote, [0., 0., 0.])],
            };
            instance.members[1].member.ids.add(&[targets.instance]);
            let hijack_at = instance.members[0].member.server_clock();
            instance.hijack(1, &targets, &hijack_cfg);
            let abilities0 = &instance.members[0].member.gameplay.as_ref().unwrap().player.abilities;
            assert!(abilities0.deployment.is_none(), "ADS is destroyed on hijack instead of flipped");
            let (_, refill_at) = abilities0.deployment_refill.expect("cancelled cooldown applied");
            assert!(refill_at >= hijack_at + 225 && refill_at <= hijack_at + 250,
                "Practice mode hijack-cancelled ADS refill_at={refill_at}, hijack_at={hijack_at}");

            // Re-spawn ADS after the refill and verify 0.5x0.5x0.5 hitbox IS shootable by bullets!
            instance.members[0].member.started -= Duration::from_millis(3100);
            let now2 = instance.members[0].member.server_clock();
            ads_req.object_ids = [Id { low: 0x801, ..LOCAL_PLAYER }, Id { low: 0x802, ..LOCAL_PLAYER }];
            ads_req.echo.sequence += 1;
            {
                let m0 = &mut instance.members[0].member;
                let g0 = m0.gameplay.as_mut().unwrap();
                g0.player.abilities.tick(build, &mut g0.player.inventory, &mut m0.ids, now2, now2);
                g0.player.abilities.on_throws(build, &mut g0.player.inventory, &[ads_req.clone()], &mut m0.ids, now2, 0, [0., 0., 0.]);
                let linked_at = now2 + 100 + ads_npc.spawn_delay_ms;
                g0.player.abilities.tick(build, &mut g0.player.inventory, &mut m0.ids, linked_at, linked_at);
                g0.player.abilities.tick(build, &mut g0.player.inventory, &mut m0.ids, linked_at + 1, linked_at + 1);
            }
            let ads2 = instance.members[0].member.gameplay.as_ref().unwrap().player.abilities.deployment.unwrap();
            assert!(ads2.linked());
            instance.show(0);

            let action_frame = match build.codec {
                crate::build::Codec::Season2 => fixture!("season2-m4a1-shot-input"),
                crate::build::Codec::Season3 => fixture!("season3-m4a1-shot-input"),
            };
            let mut action = input::decode(build, &crate::wire::Message::parse(&action_frame).unwrap().body, LOCAL_PLAYER, None)
                .unwrap().weapon_actions.remove(0);
            let ads2_remote = instance.members[1].member.remotes[&1].as_ref().unwrap().deployment_entity(ads2.instance).unwrap();
            action.rays = vec![crate::game::actions::ProjectileRay {
                origin: Some([0., 0.2, -3.]), end: [0., 0.2, 3.], agents: vec![ads2_remote], shot: Some((1, 0)), hits: Vec::new(),
            }];
            let shot = super::super::gameplay::AcceptedShot { action, rounds: 1, bonus: crate::build::CombatBonus::default(), late: None, held: 0 };
            instance.damage_deployments(1, &shot);
            assert_ne!(instance.members[0].member.gameplay.as_ref().unwrap().player.abilities.deployment, Some(ads2),
                "ADS 0.5x0.5x0.5 hitbox is shootable by bullets");
        }
    }

    #[tokio::test]
    async fn shock_punch_follows_the_dash_and_only_affects_hostiles_in_its_cylinder() {
        use crate::wire::Message;
        use super::super::team::Team::{Alpha, Bravo};
        let build = crate::build::season3();
        let log = log("shock-punch");
        let mut members = Vec::new();
        let mut queues = Vec::new();
        for (idx, team, position) in [(1usize, Alpha, [0.; 3]), (2, Bravo, [0., 0., 10.]),
            (3, Alpha, [0., 0., 11.]), (4, Bravo, [7., 0., 9.]), (5, Bravo, [0., 10., 9.])] {
            let mut member = playing_for(idx, build, &log);
            member.team = Some(team);
            member.started -= Duration::from_secs(60);
            member.gameplay.as_mut().unwrap().player.position = crate::content::Spawn { position, angle: 0. };
            let (outgoing, queue) = channel(64);
            queues.push(queue);
            members.push(Seat { member, outgoing, slot: idx as u64 - 1 });
        }
        let mut instance = instance(WorldKind::Practice, None, members, &log);
        instance.share();
        let barrier = crate::content::get().faction(8).unwrap();
        let frame = Message::parse(&fixture!("season3-barrier-throw-input")).unwrap();
        let captured = input::decode(build, &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        for index in [1, 2] {
            let member = &mut instance.members[index].member;
            let now = member.server_clock();
            let gameplay = member.gameplay.as_mut().unwrap();
            let position = gameplay.player.position.position;
            gameplay.player.inventory = Inventory::starting_at(captured.item.low);
            gameplay.player.inventory.grant_skills(build, LOCAL_PLAYER, barrier.abilities[0], barrier.ultimate, &mut member.ids);
            let mut request = captured.clone();
            request.origin = position;
            request.end.position = position;
            request.end.elapsed_ms = 0;
            gameplay.player.abilities.on_throws(build, &mut gameplay.player.inventory, &[request], &mut member.ids, now, captured.input_clock as u64, position);
            gameplay.player.abilities.tick(build, &mut gameplay.player.inventory, &mut member.ids, now, now);
            gameplay.player.abilities.tick(build, &mut gameplay.player.inventory, &mut member.ids, now + 1, now + 1);
            assert!(gameplay.player.abilities.deployment.unwrap().linked());
        }
        let frame = Message::parse(&fixture!("season3-shock-punch-skill-start")).unwrap();
        let request = super::super::skills::StartRequest::parse(&frame.body, LOCAL_PLAYER).unwrap();
        let faction = crate::content::get().faction(15).unwrap();
        let owner = &mut instance.members[0].member;
        let now = owner.server_clock();
        let gameplay = owner.gameplay.as_mut().unwrap();
        gameplay.player.inventory.grant_skills(build, LOCAL_PLAYER, faction.abilities[0], faction.ultimate, &mut owner.ids);
        assert!(gameplay.player.abilities.on_skill_start(build, &mut gameplay.player.inventory, &request, &mut owner.ids, now, [0.; 3]).is_some());
        instance.lockout();
        assert!(instance.members[1].member.gameplay.as_ref().unwrap().disruption.is_none());
        while queues[0].try_recv().is_ok() {}
        let owner = &mut instance.members[0].member;
        owner.started -= Duration::from_millis(405);
        owner.gameplay.as_mut().unwrap().player.position.position = [0., 0., 8.];
        instance.lockout();
        let mut sent = Vec::new();
        while let Ok((name, _)) = queues[0].try_recv() { sent.push(name); }
        assert_eq!(sent.iter().filter(|name| **name == "shock-punch-animation").count(), 1, "the holster animation wait gets its answer once");
        for (index, seat) in instance.members.iter().enumerate() {
            let gameplay = seat.member.gameplay.as_ref().unwrap();
            assert_eq!(gameplay.player.health, 100., "the punch has no physical damage");
            assert_eq!(gameplay.disruption.is_some(), index == 1);
            assert_eq!(gameplay.combat_statuses.len(), if index == 1 { 8 } else { 0 });
        }
        let until = instance.members[1].member.gameplay.as_ref().unwrap().disruption.unwrap().until;
        assert!(instance.members[1].member.gameplay.as_ref().unwrap().player.abilities.locked(until - 1));
        instance.lockout();
        assert_eq!(instance.members[1].member.gameplay.as_ref().unwrap().disruption.unwrap().until, until);
        assert_eq!(instance.members[1].member.gameplay.as_ref().unwrap().combat_statuses.len(), 8);
        assert!(!instance.members[1].member.gameplay.as_ref().unwrap().player.abilities.deployment.unwrap().alive());
        assert!(instance.members[2].member.gameplay.as_ref().unwrap().player.abilities.deployment.unwrap().alive());
        let target = instance.members[1].member.remotes[&1].as_ref().unwrap().entity;
        let mut swing = crate::wire::Writer::default();
        swing.raw_id(target);
        for coordinate in [0., 0., -1.] { swing.float(coordinate); }
        swing.byte(1);
        let swing = swing.into_bytes();
        instance.melee(1, &swing);
        assert_eq!(instance.members[0].member.gameplay.as_ref().unwrap().player.health, 100.);
        instance.members[1].member.started -= Duration::from_millis(751);
        instance.melee(1, &swing);
        assert_eq!(instance.members[0].member.gameplay.as_ref().unwrap().player.health, 30.);
    }

    #[tokio::test]
    async fn shuriken_checks_hostility_range_and_flight_before_dealing_damage() {
        use crate::wire::Message;
        use super::super::team::Team::{Alpha, Bravo};
        let build = crate::build::season3();
        let log = log("shuriken");
        let frame = Message::parse(&fixture!("season3-shuriken-throw-input")).unwrap();
        let captured = input::decode(build, &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let frame = Message::parse(&fixture!("season3-shuriken-impact-input")).unwrap();
        let captured_hit = input::decode(build, &frame.body, LOCAL_PLAYER, None).unwrap().impacts.remove(0);
        let mut members = Vec::new();
        let mut queues = Vec::new();
        for (idx, team, pos) in [(1usize, Alpha, captured.origin), (2, Bravo, [-1832.35, -6.49, 749.7])] {
            let mut member = playing_for(idx, build, &log);
            member.team = Some(team);
            member.started -= Duration::from_secs(60);
            member.gameplay.as_mut().unwrap().player.position = crate::content::Spawn { position: pos, angle: 0. };
            let (outgoing, queue) = channel(64);
            queues.push(queue);
            members.push(Seat { member, outgoing, slot: idx as u64 - 1 });
        }
        let mut instance = instance(WorldKind::Practice, None, members, &log);
        instance.share();
        let target = instance.members[0].member.remotes[&2].as_ref().unwrap().entity;
        let faction = crate::content::get().faction(15).unwrap();
        for (case, team, direction, hit) in [
            (0, Alpha, captured.direction, captured_hit.position),
            (1, Bravo, [0., 0., -1.], captured_hit.position),
            (2, Bravo, captured.direction, [0.; 3]),
            (3, Bravo, captured.direction, captured_hit.position),
            (4, Bravo, captured.direction, super::super::skills::ballistic::throw_position(captured.origin, captured.direction, 105., 1.85, 1000)),
            (5, Bravo, captured.direction, super::super::skills::ballistic::throw_position(captured.origin, captured.direction, 105., 1.85, 1000)),
            (6, Bravo, captured.direction, captured_hit.position),
            (7, Alpha, captured.direction, captured_hit.position),
            (8, Bravo, captured.direction, captured_hit.position),
        ] {
            instance.members[1].member.team = Some(team);
            if case >= 4 {
                let victim = &mut instance.members[1].member.gameplay.as_mut().unwrap().player;
                victim.health = 100.;
                victim.position.position = [hit[0], hit[1] - 1., hit[2]];
            }
            let target = if case >= 6 {
                let ability = crate::content::get().ability(Id::from_guid("3AB3094D62EC7C86000492DBA7C3C2B2").unwrap()).unwrap();
                let Some(crate::content::Mechanic::DeployedNpc(npc)) = ability.mechanic else { panic!("Stolas") };
                let owner = &mut instance.members[1].member;
                let now = owner.server_clock();
                let mut spawn = captured.clone();
                spawn.end.elapsed_ms = 0;
                spawn.end.position = [hit[0] + if case == 8 { 3. } else { 0. }, hit[1] - 2.05, hit[2]];
                let mut deployment = super::super::skills::Deployment::accepted(&spawn, npc, ability.item,
                    spawn.input_clock, now - 1000, Id { low: 0x501 + case, ..LOCAL_PLAYER }, Id { low: 0x601 + case, ..LOCAL_PLAYER });
                owner.ids.add(&deployment.graph_ids());
                owner.ids.add(&deployment.npc_resources());
                deployment.update(LOCAL_PLAYER, now, 0, build, &owner.ids);
                deployment.update(LOCAL_PLAYER, now + 1, 0, build, &owner.ids);
                assert!(deployment.linked());
                instance.members[1].member.gameplay.as_mut().unwrap().player.abilities.deployment = Some(deployment);
                instance.members[0].member.render_shown(2, &remote_player::Shown::Deployment(deployment)).unwrap();
                instance.members[0].member.render_shown(2, &remote_player::Shown::Deployment(deployment)).unwrap();
                instance.members[0].member.remotes[&2].as_ref().unwrap().deployment_entity(deployment.instance).unwrap()
            } else { target };
            let source = &mut instance.members[0].member;
            let now = source.server_clock();
            let gameplay = source.gameplay.as_mut().unwrap();
            gameplay.player.inventory = super::super::inventory::Inventory::starting_at(captured.item.low);
            gameplay.player.inventory.grant_skills(build, LOCAL_PLAYER, faction.abilities[1], faction.ultimate, &mut source.ids);
            gameplay.player.abilities = super::super::abilities::Abilities::new(None);
            let mut request = captured.clone();
            request.direction = direction;
            if case == 4 || case == 5 { request.end.elapsed_ms = 1000; }
            for id in &mut request.object_ids { id.low += case; }
            let frames = gameplay.player.abilities.on_throws(build, &mut gameplay.player.inventory, &[request], &mut source.ids,
                now, captured.input_clock as u64, captured.origin);
            assert!(!frames.is_empty(), "case {case}");
            let impact = crate::game::actions::ImpactRequest { object: target, position: hit,
                impact_at: if case == 4 || case == 5 { captured_hit.started_at + 1000 } else { captured_hit.impact_at }, ..captured_hit.clone() };
            gameplay.player.abilities.on_impacts(std::slice::from_ref(&impact));
            if case == 4 { instance.members[0].member.started -= Duration::from_millis(1000); }
            instance.stuck_grenades();
            if case >= 6 {
                let device = instance.members[1].member.gameplay.as_ref().unwrap().player.abilities.deployment.unwrap();
                assert_eq!(device.alive(), case != 6, "device case {case}");
                instance.members[0].member.gameplay.as_mut().unwrap().player.abilities.on_impacts(&[impact]);
                assert!(instance.members[0].member.gameplay.as_ref().unwrap().player.abilities.pending_hits().is_empty(), "resolved impacts cannot replay");
            }
            let source = &mut instance.members[0].member;
            let gameplay = source.gameplay.as_mut().unwrap();
            gameplay.player.abilities.tick(build, &mut gameplay.player.inventory, &mut source.ids, now + 2000, now + 2000);
            instance.grenade_blasts();
            let health = instance.members[1].member.gameplay.as_ref().unwrap().player.health;
            assert_eq!(health, if case == 3 || case == 4 { 0. } else { 100. }, "case {case}");
            instance.grenade_blasts();
            assert_eq!(instance.members[1].member.gameplay.as_ref().unwrap().player.health, health);
        }
    }

    #[tokio::test]
    async fn held_melee_is_the_assassins_hidden_blade() {
        use super::super::team::Team::{Alpha, Bravo};
        let build = crate::build::season3();
        let log = log("hidden-blade");
        let mut members = Vec::new();
        for (idx, team, pos) in [(1usize, Alpha, [0., 0., 0.]), (2, Bravo, [0., 0., 1.])] {
            let mut m = playing_for(idx, build, &log);
            m.team = Some(team);
            m.started -= Duration::from_secs(60);
            m.gameplay.as_mut().unwrap().player.position = crate::content::Spawn { position: pos, angle: 0. };
            let (out, _) = channel(64);
            members.push(Seat { member: m, outgoing: out, slot: idx as u64 - 1 });
        }
        let mut instance = instance(WorldKind::Practice, None, members, &log);
        instance.share();
        let bravo = instance.members[0].member.remotes[&2].as_ref().unwrap().entity;
        let swing = |kind: u8| {
            let mut w = crate::wire::Writer::default();
            w.raw_id(bravo);
            for v in [0.0f32, 0., 1.] { w.float(v); }
            w.byte(kind);
            w.into_bytes()
        };
        let health = |instance: &Instance| instance.members[1].member.gameplay.as_ref().unwrap().player.health;

        let before = health(&instance);
        instance.melee(0, &swing(2));
        assert_eq!(health(&instance), before, "DedSec cannot hold the swing");

        let assassins = crate::content::get().faction(9).unwrap();
        instance.members[0].member.gameplay.as_mut().unwrap().player.applied =
            Some(super::super::player::Applied { faction: 9, ability: assassins.abilities[0], character: None });
        instance.melee(0, &swing(1));
        assert_eq!(before - health(&instance), 70., "a tap is the ordinary melee");
        instance.members[1].member.gameplay.as_mut().unwrap().player.health = before;
        instance.members[0].member.started -= Duration::from_secs(5);
        instance.melee(0, &swing(2));
        assert!(!instance.members[1].member.gameplay.as_ref().unwrap().player.alive(), "the hidden blade deals 140");
    }

    #[tokio::test]
    async fn flash_shield_cone_flashes_hostile_while_excluding_owner_and_bash_credits_ultra005() {
        use crate::game::skills::flash_shield::{DEPLOY_SCRIPT, EQUIP_SCRIPT, FLASH_SHOOT_LISTENER_NODE, ITEM};
        use super::super::team::Team::{Alpha, Bravo};
        for build in [crate::build::season2(), crate::build::season3()] {
            let log = log(&format!("flash-shield-{}", build.name));
            let mut members = Vec::new();
            let mut queues = Vec::new();
            for (idx, team, pos, angle) in [(1usize, Alpha, [0., 0., 0.], 0.0f32), (2, Bravo, [0., 0., 2.], std::f32::consts::PI)] {
                let mut m = playing_for(idx, build, &log);
                m.team = Some(team);
                m.started -= Duration::from_secs(60);
                m.gameplay.as_mut().unwrap().player.position = crate::content::Spawn { position: pos, angle };
                let (out, q) = channel(64);
                queues.push(q);
                members.push(Seat { member: m, outgoing: out, slot: idx as u64 - 1 });
            }
            let mut instance = instance(WorldKind::Practice, None, members, &log);
            instance.share();

            // Place GSK shield owner at origin facing +Z (angle = 0); hostile Bravo 6m directly ahead (+Z).
            {
                let m0 = &mut instance.members[0].member;
                let now = m0.server_clock();
                let g0 = m0.gameplay.as_mut().unwrap();
                let gsk = crate::content::get().faction(11).unwrap();
                g0.player.applied = Some(super::super::player::Applied { faction: 11, ability: gsk.abilities[0], character: None });
                g0.player.inventory.grant_skills(build, LOCAL_PLAYER, gsk.abilities[0], gsk.ultimate, &mut m0.ids);
                g0.player.abilities.select_ultimate(build, gsk.ultimate, true, &m0.ids);
                let _ = g0.player.abilities.admin_charge(build, &g0.player.inventory, 2000, &m0.ids);
                let req = super::super::skills::StartRequest {
                    actor: LOCAL_PLAYER,
                    scripts: [DEPLOY_SCRIPT, EQUIP_SCRIPT, EQUIP_SCRIPT],
                    instance: Id { low: 0x9001, high: 1 },
                    arguments: Vec::new(),
                    flags: 12,
                    reused_instance: false,
                };
                g0.player.abilities.on_skill_start(build, &mut g0.player.inventory, &req, &mut m0.ids, now, [0., 0., 0.]).unwrap();
                g0.player.abilities.on_node_finished(build, super::super::skills::NodeFinished { instance: req.instance, node: FLASH_SHOOT_LISTENER_NODE }, &m0.ids, now + 1, false);
            }
            for q in &mut queues { opcodes(q); }

            instance.flash_victims();
            // Owner is excluded from FlashLook; hostile Bravo receives look_at_script StartRequest + FlashLook.
            assert!(instance.members[0].member.gameplay.as_ref().unwrap().flash_looks.is_empty());
            assert_eq!(instance.members[1].member.gameplay.as_ref().unwrap().flash_looks.len(), 1);
            assert!(opcodes(&mut queues[1]).contains(&build.events.skill_start));

            // Shield bash deals 70 damage crediting Flash Shield (`ITEM`).
            let bravo_remote = instance.members[0].member.remotes[&2].as_ref().unwrap().entity;
            let mut melee_writer = crate::wire::Writer::default();
            melee_writer.raw_id(bravo_remote);
            for v in [0.0f32, 0., 1.] { melee_writer.float(v); }
            if build.codec == crate::build::Codec::Season3 { melee_writer.byte(1); }
            let melee_body = melee_writer.into_bytes();

            let before_hp = instance.members[1].member.gameplay.as_ref().unwrap().player.health;
            instance.melee(0, &melee_body);
            let after_hp = instance.members[1].member.gameplay.as_ref().unwrap().player.health;
            assert_eq!(before_hp - after_hp, 70.0);

            // Second lethal melee (70 + 70 >= 100) kills Bravo and verifies `ultra005` is the death weapon.
            instance.members[0].member.started -= Duration::from_millis(build.combat.melee.unwrap().interval_ms + 10);
            instance.melee(0, &melee_body);
            assert!(!instance.members[1].member.gameplay.as_ref().unwrap().player.alive());
            let mut death_frames = crate::wire::FrameReader::default();
            while let Ok((_, bytes)) = queues[0].try_recv() { death_frames.push(&bytes); }
            let deaths: Vec<_> = std::iter::from_fn(|| death_frames.next_frame().unwrap())
                .map(|f| crate::wire::Message::parse(&f).unwrap())
                .filter(|m| m.opcode == build.events.death_info)
                .collect();
            assert!(!deaths.is_empty());
            let mut r = crate::wire::Reader::new(&deaths[0].body);
            let _record = r.uint().unwrap();
            for _ in 0..2 {
                assert_eq!(r.byte().unwrap(), 2);
                r.string(63).unwrap();
            }
            r.finite_vec3().unwrap();
            let _ = r.int().unwrap(); let _ = r.int().unwrap();
            let _attacker = r.uint().unwrap(); let _victim = r.uint().unwrap(); let _skill = r.uint().unwrap();
            let weapon_idx = r.uint().unwrap();
            assert_eq!(weapon_idx, instance.members[0].member.ids.index(ITEM).unwrap(), "shield bash death credits Flash Shield item");

            // Killing the shield owner tears down their active Flash Shield and sidearm.
            instance.damage_player(1, 0, Id::NULL, PlayerHit {
                origin: [0.; 3], impact: [0.; 3], part: TargetPart::Body, amount: 200., rewind: 0, melee: false, hard_headed: false,
            });
            let g0 = instance.members[0].member.gameplay.as_ref().unwrap();
            assert!(!g0.player.alive());
            assert!(g0.player.abilities.flash_shield.is_none());
            assert!(!g0.player.inventory.has_sidearm());
        }
    }

    #[test]
    fn a_penetrating_round_strikes_every_hostile_soldier_on_its_line_once() {
        use super::super::actions::ProjectileHit;
        let soldier = |low| Id { low, high: 0x1_0000_0000 };
        let contact = |entity, part: bool| ProjectileHit { entity, position: [0.; 3], part: part.then_some(Id::from_guid("6ACD23B05EDFFC8A000331EA89FF2EC6").unwrap()),
            impact: [0.; 3] };
        let (front, behind, ally, wall) = (soldier(196615), soldier(196611), soldier(196620), Id { low: 7, high: 9 });
        let victims = [(front, 1, false), (behind, 2, true)];
        let hits = [contact(front, true), contact(front, true), contact(ally, true), contact(behind, true), contact(wall, false)];
        let struck = |penetrates| struck_soldiers(&hits, &victims, penetrates).into_iter().map(|(hit, victim, hard_headed)| (hit.entity, victim, hard_headed))
            .collect::<Vec<_>>();
        assert_eq!(struck(false), [(front, 1, false)], "a round stops in the first hostile soldier");
        assert_eq!(struck(true), [(front, 1, false), (behind, 2, true)], "a penetrating round damages each hostile soldier once, in flight order");
        assert!(struck_soldiers(&[contact(wall, false), contact(ally, true)], &victims, true).is_empty());
    }

    #[test]
    fn every_sniper_rifle_and_nothing_else_penetrates_soldiers() {
        let rifles = |guids: &[&str]| { let mut ids = guids.iter().map(|guid| Id::from_guid(guid).unwrap()).collect::<Vec<_>>(); ids.sort_by_key(|id| id.to_guid()); ids };
        let both = ["6ACD23B05EDFFC8A000331EA89FF2EC6", "6ACD23B05F5FE4ED00042EC058AB59C4", "6ACD23B05EE02ED30003EAB4FBB06551"];
        for (build, expected) in [(crate::build::season2(), rifles(&both)),
            (crate::build::season3(), rifles(&[&both[..], &["694566366467DE6E0002BFA90B1954CB"]].concat()))] {
            let mut penetrating = build.combat.weapons.iter().filter(|(_, weapon)| weapon.penetrates_soldiers).map(|(&id, _)| id).collect::<Vec<_>>();
            penetrating.sort_by_key(|id| id.to_guid());
            assert_eq!(penetrating, expected, "{}", build.name);
        }
    }

    #[tokio::test]
    async fn player_hits_name_a_gun_or_melee_as_their_source() {
        use super::super::{damage_feedback::{COMBAT_SOURCE_MELEE, COMBAT_SOURCE_WEAPON}, team::Team::{Alpha, Bravo}};
        for build in [crate::build::season2(), crate::build::season3()] {
            let log = log(&format!("hard-hat-{}", build.name));
            let mut members = Vec::new();
            let mut queues = Vec::new();
            for (idx, team) in [(1usize, Alpha), (2, Bravo), (3, Bravo)] {
                let mut m = playing_for(idx, build, &log);
                m.team = Some(team);
                m.started -= Duration::from_secs(60);
                let (out, q) = channel(64);
                queues.push(q);
                members.push(Seat { member: m, outgoing: out, slot: idx as u64 - 1 });
            }
            let mut instance = instance(WorldKind::Practice, None, members, &log);
            {
                let g1 = instance.members[1].member.gameplay.as_mut().unwrap();
                let gsk = crate::content::get().faction(11).unwrap();
                g1.player.applied = Some(super::super::player::Applied { faction: 11, ability: gsk.abilities[0], character: None });
            }
            {
                let g2 = instance.members[2].member.gameplay.as_mut().unwrap();
                let libertard = crate::content::get().faction(1).unwrap();
                g2.player.applied = Some(super::super::player::Applied { faction: 1, ability: libertard.abilities[0], character: None });
            }
            instance.share();
            for q in &mut queues { opcodes(q); }
            let weapon = crate::content::get().loadouts[0].primary.item_type;

            let combat_source = |queue: &mut tokio::sync::mpsc::Receiver<Outgoing>| {
                let mut reader = crate::wire::FrameReader::default();
                while let Ok((_, bytes)) = queue.try_recv() { reader.push(&bytes); }
                let msg = std::iter::from_fn(|| reader.next_frame().unwrap())
                    .map(|f| crate::wire::Message::parse(&f).unwrap())
                    .find(|m| m.opcode == build.events.damage_feedback)
                    .expect("damage feedback sent to shooter");
                let mut r = crate::wire::Reader::new(&msg.body);
                let _source = r.uint().unwrap();
                let _origin = r.finite_vec3().unwrap();
                i32::from(r.byte().unwrap() >> 3 & 7)
            };

            instance.damage_player(0, 1, weapon, PlayerHit {
                origin: [0.; 3], impact: [0., 1.5, 5.], part: TargetPart::Head, amount: 20., rewind: 0, melee: false, hard_headed: true,
            });
            assert_eq!(combat_source(&mut queues[0]), COMBAT_SOURCE_WEAPON, "headshot on a Hard Hat");

            instance.damage_player(0, 2, weapon, PlayerHit {
                origin: [0.; 3], impact: [0., 1.5, 5.], part: TargetPart::Head, amount: 28., rewind: 0, melee: false, hard_headed: false,
            });
            assert_eq!(combat_source(&mut queues[0]), COMBAT_SOURCE_WEAPON, "headshot");

            for (melee, expected) in [(false, COMBAT_SOURCE_WEAPON), (true, COMBAT_SOURCE_MELEE)] {
                instance.damage_player(0, 2, weapon, PlayerHit {
                    origin: [0.; 3], impact: [0., 1., 5.], part: TargetPart::Body, amount: 5., rewind: 0, melee, hard_headed: false,
                });
                assert_eq!(combat_source(&mut queues[0]), expected, "body hit, melee {melee}");
            }
        }
    }

    #[tokio::test]
    async fn grenade_kills_do_not_count_as_hipfire_or_longshots() {
        use super::super::{progression::{BADGE_STAT_LONG_FLIGHT, BADGE_STAT_ON_THE_GO, challenge_stat}, team::Team::{Alpha, Bravo}};
        let (mut instance, mut queues) = lockout_world(&[(1, Alpha, 0.), (2, Bravo, 40.)], 0);
        instance.share();
        for q in &mut queues { opcodes(q); }
        let frag = Id::from_guid("5C421F5C5FCDF4600002D876115C6466").unwrap();
        instance.damage_player(0, 1, frag, PlayerHit {
            origin: [0.; 3], impact: [40., 1.5, 0.], part: TargetPart::Body, amount: 150., rewind: 0, melee: false, hard_headed: false,
        });
        let stats = &instance.members[0].member.match_badge_stats;
        assert_eq!(stats.get(challenge_stat::GADGET_KILLS), Some(&1));
        assert!(!stats.contains_key(BADGE_STAT_ON_THE_GO));
        assert!(!stats.contains_key(BADGE_STAT_LONG_FLIGHT));
    }

    fn stat(instance: &Instance, index: usize, stat: &str) -> u32 {
        instance.members[index].member.match_badge_stats.get(stat).copied().unwrap_or(0)
    }

    /// Grants the ability `guid`; returns its item instance and type.
    fn grant_ability(instance: &mut Instance, index: usize, faction: i32, guid: &str) -> (Id, Id) {
        let ability = Id::from_guid(guid).unwrap();
        let member = &mut instance.members[index].member;
        let player = &mut member.gameplay.as_mut().unwrap().player;
        player.inventory.grant_skills(member.build, LOCAL_PLAYER, ability, crate::content::get().faction(faction).unwrap().ultimate, &mut member.ids);
        player.inventory.ability().unwrap()
    }

    #[tokio::test]
    async fn cherry_bomb_counts_each_enemy_it_affects_once() {
        use super::super::{progression::{challenge_stat, skill_item}, team::Team::{Alpha, Bravo}};
        let (mut instance, _queues) = lockout_world(&[(1, Alpha, 0.), (2, Bravo, 3.), (3, Bravo, 5.), (4, Alpha, 2.), (5, Bravo, 40.)], 0);
        instance.members[0].member.gameplay.as_mut().unwrap().player.abilities.field = None;
        instance.share();
        let request = input::decode(crate::build::season3(), &crate::wire::Message::parse(&fixture!("season3-cherry-bomb-throw-input")).unwrap().body,
            LOCAL_PLAYER, None).unwrap().throws.remove(0);
        {
            let member = &mut instance.members[0].member;
            let now = member.server_clock();
            let player = &mut member.gameplay.as_mut().unwrap().player;
            player.inventory = Inventory::starting_at(request.item.low);
            let ultimate = crate::content::get().faction(9).unwrap().ultimate;
            player.inventory.grant_skills(member.build, LOCAL_PLAYER, Id::from_guid(skill_item::CHERRY_BOMB).unwrap(), ultimate, &mut member.ids);
            let mut request = request.clone();
            (request.origin, request.end.position) = ([0.; 3], [0.; 3]);
            let frames = player.abilities.on_throws(member.build, &mut player.inventory, std::slice::from_ref(&request), &mut member.ids,
                now, request.input_clock as u64, request.origin);
            assert!(!frames.is_empty());
        }
        for _ in 0..12 {
            for seat in &mut instance.members { seat.member.started -= Duration::from_millis(100); }
            let member = &mut instance.members[0].member;
            let now = member.server_clock();
            let player = &mut member.gameplay.as_mut().unwrap().player;
            player.abilities.tick(member.build, &mut player.inventory, &mut member.ids, now, now);
            instance.combat_fields();
        }
        assert_eq!(instance.members.iter().map(|seat| seat.member.gameplay.as_ref().unwrap().combat_statuses.len()).collect::<Vec<_>>(), [0, 1, 1, 0, 0]);
        assert_eq!(stat(&instance, 0, challenge_stat::CHERRY_BOMB_STATUSES), 2, "one per enemy, however long they stay in it");
        assert_eq!(badge(&instance, 0, super::super::badges::stat::BLOW_OUT), 2);
    }

    fn badge(instance: &Instance, index: usize, stat: &str) -> u32 {
        let badges = &instance.members[index].member.badges;
        badges.bests().get(stat).or_else(|| badges.counts().get(stat)).copied().unwrap_or(0)
    }

    #[tokio::test]
    async fn kills_blocks_and_sweeps_reach_the_badges() {
        use super::super::{badges::stat, progression::skill_item, team::Team::{Alpha, Bravo}};
        let (mut instance, _queues) = lockout_world(&[(1, Alpha, 0.), (2, Bravo, 4.), (3, Bravo, 6.), (4, Bravo, 8.), (5, Alpha, 2.)], 0);
        instance.share();
        let faction = |instance: &mut Instance, index: usize, faction: i32, guid: &str| {
            grant_ability(instance, index, faction, guid);
            let player = &mut instance.members[index].member.gameplay.as_mut().unwrap().player;
            player.applied = Some(super::super::player::Applied { faction, ability: Id::from_guid(guid).unwrap(), character: None });
        };
        let hit = |amount, part| PlayerHit { origin: [0.; 3], impact: [4., 1.5, 0.], part, amount, rewind: 0, melee: false, hard_headed: false };

        // The purifier's damage counts, then kills with the fitted and the bare loadout weapon.
        faction(&mut instance, 0, 0, skill_item::DRONE_STRIKE);
        let purifier = crate::content::get().faction(0).unwrap().ultimate;
        instance.damage_player(0, 1, purifier, hit(30., TargetPart::Body));
        assert_eq!(badge(&instance, 0, stat::CLEANING_HOUSE), 30);
        let weapon = crate::content::get().loadouts[0].primary.clone();
        let mut bare = crate::content::get().loadouts[0].clone();
        bare.primary.modifiers.clear();
        for (loadout, counted) in [(crate::content::get().loadouts[0].clone(), stat::LOADED_OUT), (bare, stat::ALL_NATURAL)] {
            instance.members[0].member.gameplay.as_mut().unwrap().player.loadout_contents = Some(loadout);
            let victim = if counted == stat::LOADED_OUT { 1 } else { 2 };
            instance.damage_player(0, victim, weapon.item_type, hit(500., TargetPart::LowerLegs));
            assert_eq!(badge(&instance, 0, counted), 1, "{counted}");
        }
        assert_eq!([stat::LEG_UP, stat::OWIE, stat::BONE_COLLECTOR[0]].map(|stat| badge(&instance, 0, stat)), [2, 2, 1]);

        // Death names the killer: a round still in the air takes revenge with the same weapon, a teammate's does not.
        instance.damage_player(3, 0, weapon.item_type, hit(500., TargetPart::Body));
        instance.damage_player(0, 3, weapon.item_type, hit(500., TargetPart::Body));
        assert_eq!([stat::SALTY, stat::MONKEY_SEE].map(|stat| (badge(&instance, 0, stat), badge(&instance, 4, stat))), [(1, 0); 2]);

        faction(&mut instance, 4, 8, skill_item::BLITZ_SHIELD);
        instance.blitz_shield_blocked(4, 120.4);
        assert_eq!(badge(&instance, 4, stat::NOT_TODAY), 120);
        instance.credit_objective(5, score_feedback::Kind::Captured, LOCAL_PLAYER);
        instance.credit_objective(5, score_feedback::Kind::PayloadRetreatInitiated, LOCAL_PLAYER);
        assert_eq!((badge(&instance, 4, stat::INSTRUMENTAL), badge(&instance, 4, stat::NO_TRAFFIC)), (1, 1));
    }

    #[tokio::test]
    async fn a_lockout_counts_the_enemies_it_reaches_for_the_badges() {
        use super::super::{badges::stat, team::Team::{Alpha, Bravo}};
        let (mut instance, _queues) = lockout_world(&[(1, Alpha, 0.), (2, Bravo, 2.), (3, Bravo, 3.), (4, Bravo, 4.), (5, Alpha, 2.)], 1_500);
        instance.share();
        instance.lockout();
        assert_eq!((badge(&instance, 0, stat::EMP_PHONE_HOME), badge(&instance, 0, stat::BLACKOUT)), (3, 1));
    }

    #[tokio::test]
    async fn kills_count_for_the_running_ghillie_suit_and_eagle_vision() {
        use super::super::{progression::{challenge_stat, skill_item}, skills::{Field, UserStatus}, team::Team::{Alpha, Bravo}};
        let m4a1 = Id::from_guid("6ACD23B05EDFC6A500033109DC46488C").unwrap();
        let kill = |instance: &mut Instance| instance.damage_player(0, 1, m4a1, PlayerHit {
            origin: [0.; 3], impact: [10., 1.5, 0.], part: TargetPart::Body, amount: 150., rewind: 0, melee: false, hard_headed: false });
        for (faction, guid, counted, active) in [(4, skill_item::ACTIVE_CAMO, challenge_stat::CAMO_KILLS, true),
            (4, skill_item::ACTIVE_CAMO, challenge_stat::CAMO_KILLS, false),
            (9, skill_item::EAGLE_VISION, challenge_stat::EAGLE_VISION_KILLS, true),
            (9, skill_item::EAGLE_VISION, challenge_stat::EAGLE_VISION_KILLS, false)] {
            let (mut instance, _queues) = lockout_world(&[(1, Alpha, 0.), (2, Bravo, 10.)], 0);
            instance.share();
            let (item, item_type) = grant_ability(&mut instance, 0, faction, guid);
            let now = instance.members[0].member.server_clock();
            let player = &mut instance.members[0].member.gameplay.as_mut().unwrap().player;
            let started = if active { now } else { now - 50_000 };
            match crate::content::get().ability(item_type).unwrap().mechanic {
                Some(crate::content::Mechanic::ThrownScript(thrown)) => player.abilities.status = Some(UserStatus { kind: thrown.self_status.unwrap(),
                    rule: player.inventory.instance(), item, refill_ms: 0, graph: None, remaining_ms: 5_000, until: started + 5_000 }),
                Some(crate::content::Mechanic::DeployedField(field)) => player.abilities.ability_field =
                    Some(Field::accepted(item_type, field, Id { low: 0x400, ..LOCAL_PLAYER }, [0.; 3], started)),
                mechanic => panic!("{mechanic:?}"),
            }
            kill(&mut instance);
            assert_eq!(stat(&instance, 0, challenge_stat::KILLS), 1);
            assert_eq!(stat(&instance, 0, counted), u32::from(active), "{guid} active {active}");
        }
    }

    #[tokio::test]
    async fn party_records_link_the_other_players_soldiers_and_repeat() {
        use super::super::team::Team::{Alpha, Bravo};
        let opcode = crate::build::season3().events.party_member.unwrap();
        let (mut instance, mut queues) = lockout_world(&[(1, Alpha, 0.), (2, Bravo, 10.)], 0);
        instance.share();
        for queue in &mut queues { opcodes(queue); }
        instance.share();
        for queue in &mut queues { assert!(opcodes(queue).contains(&opcode), "both players, whatever their team"); }
        instance.share();
        for queue in &mut queues { assert!(!opcodes(queue).contains(&opcode), "not every tick"); }
        for seat in &mut instance.members { seat.member.started -= Duration::from_millis(PARTY_RECORD_INTERVAL_MS); }
        instance.share();
        for queue in &mut queues { assert!(opcodes(queue).contains(&opcode), "a party formed later gets its records too"); }
        instance.members[1].member.player.progression.level = 9;
        instance.share();
        assert!(opcodes(&mut queues[0]).contains(&opcode), "a new level is sent at once");
    }

    #[tokio::test]
    async fn a_remote_players_level_up_reaches_the_other_clients() {
        use super::super::team::Team::{Alpha, Bravo};
        let xp_update = crate::build::season3().events.xp_update.unwrap();
        let (mut instance, mut queues) = lockout_world(&[(1, Alpha, 0.), (2, Bravo, 10.)], 0);
        instance.members[1].member.player.progression.level = 41;
        instance.share();
        assert_eq!(instance.members[0].member.remotes[&2].as_ref().unwrap().level, 41);
        assert!(!opcodes(&mut queues[0]).contains(&xp_update), "creation carries the level");
        instance.members[1].member.player.progression.level = 42;
        instance.share();
        assert!(opcodes(&mut queues[0]).contains(&xp_update));
        instance.share();
        assert!(!opcodes(&mut queues[0]).contains(&xp_update), "sent once");
    }

    #[tokio::test]
    async fn intel_suit_and_shock_wire_assists_credit_actual_contributors() {
        use super::super::{abilities::ShockVictim, progression::{challenge_stat, skill_item}, team::Team::{Alpha, Bravo}};
        let (mut instance, mut queues) = lockout_world(&[(1, Alpha, 0.), (2, Alpha, 2.), (3, Bravo, 10.)], 0);
        instance.share();
        for q in &mut queues { opcodes(q); }

        // Member 1 (conn 2) has Intel Suit equipped and reveals victim (member 2, conn 3) without dealing bullet damage.
        let intel_suit = Id::from_guid(skill_item::INTEL_SUIT).unwrap();
        instance.members[1].member.gameplay.as_mut().unwrap().player.applied = Some(super::super::player::Applied {
            faction: 4, character: None, ability: intel_suit,
        });
        let group = Id { high: 1, low: 99 };
        instance.members[2].member.gameplay.as_mut().unwrap().player.revealed_by.push((group, 2));

        // Victim is also actively shocked by member 1's Shock Wire.
        instance.members[2].member.gameplay.as_mut().unwrap().player.abilities.shock_victim = Some(ShockVictim {
            owner: 2,
            instance: Id { high: 1, low: 100 },
            status_action: Id::NULL,
            status_script: Id::NULL,
            effect_script: Id::NULL,
            graph: None,
            effect_graph: None,
            shocked: true,
            next_damage_at: 0,
        });

        let m4a1 = Id::from_guid("6ACD23B05EDFC6A500033109DC46488C").unwrap();
        instance.damage_player(0, 2, m4a1, PlayerHit {
            origin: [0.; 3], impact: [10., 1.5, 0.], part: TargetPart::Body, amount: 150., rewind: 0, melee: false, hard_headed: false,
        });

        // Killer (member 0) gets STATUS_AFFECTED_KILLS and STATUS_AFFECTED_DAMAGE because shock_victim.shocked is true.
        let killer_stats = &instance.members[0].member.match_badge_stats;
        assert_eq!(killer_stats.get(challenge_stat::STATUS_AFFECTED_KILLS), Some(&1));
        assert!(killer_stats.get(challenge_stat::STATUS_AFFECTED_DAMAGE).copied().unwrap_or(0) > 0);
        assert!(!killer_stats.contains_key(challenge_stat::INTEL_SUIT_ASSISTS));
        assert!(!killer_stats.contains_key(challenge_stat::SHOCK_WIRE_KILLS_OR_ASSISTS));

        // Teammate (member 1, conn 2) gets INTEL_SUIT_ASSISTS and SHOCK_WIRE_KILLS_OR_ASSISTS without shooting the victim.
        let assist_stats = &instance.members[1].member.match_badge_stats;
        assert_eq!(assist_stats.get(challenge_stat::INTEL_SUIT_ASSISTS), Some(&1));
        assert_eq!(assist_stats.get(challenge_stat::SHOCK_WIRE_KILLS_OR_ASSISTS), Some(&1));
    }

    #[tokio::test]
    async fn sonar_goggles_renotifies_enemy_after_respawn() {
        use super::super::team::Team::{Alpha, Bravo};
        let (mut instance, mut queues) = lockout_world(&[(1, Alpha, 0.), (2, Bravo, 10.)], 0);
        instance.share();
        for q in &mut queues { opcodes(q); }

        let pulse_opcode = crate::build::season3().events.pulse_state.unwrap();
        let group = Id { high: 1, low: 0x350 };
        let detection = crate::content::Detection { pulse_node: 42959, pulse_type: 1, radius: 500, interval_ms: 500 };

        // First Sonar pulse notifies the living enemy.
        instance.reveal(0, group, detection, Some(9_500));
        assert!(opcodes(&mut queues[1]).contains(&pulse_opcode), "enemy must receive initial Sonar pulse_state");

        // Second pulse while still alive is deduplicated.
        instance.reveal(0, group, detection, Some(9_000));
        assert!(!opcodes(&mut queues[1]).contains(&pulse_opcode), "living enemy should not be spammed");

        // Enemy dies and respawns while Sonar Goggles is still active: respawn clears revealed_by.
        let spawn = crate::content::Spawn { position: [12., 0., 0.], angle: 0. };
        let member = &mut instance.members[1].member;
        let clock = member.server_clock();
        let preset = Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap();
        let player = &mut member.gameplay.as_mut().unwrap().player;
        player.loadout = Some(super::super::loadout::LoadoutId::Preset(preset));
        player.respawn(member.build, spawn, &mut member.ids, clock).unwrap();
        assert!(member.gameplay.as_ref().unwrap().player.revealed_by.is_empty(), "respawn must clear revealed_by");

        // Next Sonar pulse re-notifies the respawned enemy.
        instance.reveal(0, group, detection, Some(6_000));
        assert!(opcodes(&mut queues[1]).contains(&pulse_opcode), "respawned enemy must be re-notified by Sonar Goggles");
    }

    #[tokio::test]
    async fn posthumous_kill_does_not_roll_over_killstreak_after_death() {
        use super::super::team::Team::{Alpha, Bravo};
        let build = crate::build::season3();
        let (mut instance, mut queues) = lockout_world(&[(1, Alpha, 0.), (2, Bravo, 10.), (3, Bravo, 15.)], 0);
        instance.share();
        for q in &mut queues { opcodes(q); }
        let weapon = crate::content::get().loadouts[0].primary.item_type;

        // Player 0 kills player 1 while alive -> streak becomes 1.
        instance.damage_player(0, 1, weapon, PlayerHit {
            origin: [0.; 3], impact: [10., 1.2, 0.], part: TargetPart::Body, amount: 150., rewind: 0, melee: false, hard_headed: false,
        });
        assert_eq!(instance.members[0].member.gameplay.as_ref().unwrap().player.streak, 1);

        // Player 2 kills player 0 -> player 0's streak resets immediately on death.
        instance.damage_player(2, 0, weapon, PlayerHit {
            origin: [15., 0., 0.], impact: [0., 1.2, 0.], part: TargetPart::Body, amount: 150., rewind: 0, melee: false, hard_headed: false,
        });
        assert!(!instance.members[0].member.gameplay.as_ref().unwrap().player.alive());
        assert_eq!(instance.members[0].member.gameplay.as_ref().unwrap().player.streak, 0);

        // Player 0 gets a posthumous kill (e.g. Cleaner burn) on player 2 while dead.
        let score_before = instance.members[0].member.stats.score;
        instance.damage_player(0, 2, weapon, PlayerHit {
            origin: [0.; 3], impact: [15., 1.2, 0.], part: TargetPart::Body, amount: 150., rewind: 0, melee: false, hard_headed: false,
        });
        assert_eq!(instance.members[0].member.gameplay.as_ref().unwrap().player.streak, 0, "posthumous kill must not increment streak");
        assert_eq!(instance.members[0].member.stats.longest_streak, 1);
        assert_eq!(instance.members[0].member.stats.kills, 2);
        assert_eq!(instance.members[0].member.stats.score - score_before, score_feedback::Kind::Kill.score(build), "no streak bonus for posthumous kill");
    }

    #[tokio::test]
    async fn kills_assists_and_scores_complete_the_match_medals() {
        use super::super::{progression::ActionMedal::*, team::Team::{Alpha, Bravo}};
        let (mut instance, mut queues) = lockout_world(&[(1, Alpha, 0.), (2, Bravo, 10.), (3, Bravo, 15.), (4, Bravo, 20.)], 0);
        instance.share();
        for q in &mut queues { opcodes(q); }
        instance.members[0].member.world.kind = WorldKind::Match;
        let weapon = crate::content::get().loadouts[0].primary.item_type;
        for victim in 1..=3 {
            instance.damage_player(0, victim, weapon, PlayerHit {
                origin: [0.; 3], impact: [10., 1.2, 0.], part: TargetPart::Body, amount: 150., rewind: 0, melee: false, hard_headed: false,
            });
        }
        let member = &mut instance.members[0].member;
        let total = |member: &Member, medal| member.action_medals.get(&medal).map(|&(total, _)| total);
        assert_eq!(total(member, FirstBlood), Some(1), "only the round's first kill");
        assert_eq!(total(member, Multikill), Some(2), "every kill after the first within a second");
        assert_eq!(total(member, Killstreak), Some(3), "the third kill of a life");
        assert_eq!(total(member, LastOneStanding), None, "only with one life per round");

        // Three kills of 100; the streak adds 50 to the second and 100 to the third, as in the score. Weapon medals: 200.
        assert_eq!(member.match_weapon_xp.get(&weapon), Some(&650));

        // First Blood 50, two Multi-Kills 100 and the streak 200.
        let xp = member.player.progression.xp;
        assert!(!member.award_action_medals(1.).is_empty());
        assert_eq!(member.player.progression.xp - xp, 350);
        assert!(member.award_action_medals(1.).is_empty(), "nothing new, nothing sent");

        // Three assists complete the medal and 600 objective score another; 199 healing is one short.
        (member.stats.assists, member.stats.objective_score, member.stats.healing_done) = (3, 650, 199);
        let xp = member.player.progression.xp;
        member.award_action_medals(0.5);
        assert_eq!(member.player.progression.xp - xp, 200, "two medals of 200 at half rate");
        member.stats.healing_done = 200;
        member.award_action_medals(1.);
        assert_eq!(member.player.progression.xp - xp, 400);
    }

    #[tokio::test]
    async fn emp_destroys_unfolding_highwaymen_turret_and_disarms_mine() {
        use super::super::team::Team::{Alpha, Bravo};
        let build = crate::build::season3();
        let (mut instance, mut queues) = lockout_world(&[(1, Alpha, 0.), (2, Bravo, 4.)], 0);
        instance.share();
        for q in &mut queues { opcodes(q); }

        // Place a Highwaymen Scrap Turret for player 1 (Bravo) that has landed and is still unfolding during its 2000 ms spawnDelayMs.
        let turret = Id::from_guid("657B1595593EA9AC000034C46FE37752").unwrap();
        let Some(crate::content::Mechanic::DeployedNpc(npc)) = crate::content::get().ability(turret).unwrap().mechanic else { panic!("turret"); };
        let frame = crate::wire::Message::parse(&fixture!("season3-turret-throw-input")).unwrap();
        let mut turret_req = input::decode(build, &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        turret_req.end.position = [4., 0., 0.];
        turret_req.end.elapsed_ms = 0;
        let t1 = instance.members[1].member.server_clock();
        {
            let m1 = &mut instance.members[1].member;
            let device = super::super::skills::Deployment::accepted(&turret_req, npc, turret, turret_req.input_clock, t1,
                Id { low: 0x410, ..LOCAL_PLAYER }, Id { low: 0x411, ..LOCAL_PLAYER });
            assert!(!device.linked() && device.landed(t1), "turret has landed and is unfolding");
            m1.ids.add(&device.npc_resources());
            m1.ids.add(&device.graph_ids());
            m1.gameplay.as_mut().unwrap().player.abilities.deployment = Some(device);
        }

        // Also place a Proximity Mine for player 1 at [4., 0., 1.].
        let mine_item = Id::from_guid("5C421F5C5FCDF9AD0002D8B470659181").unwrap();
        let base_throw = input::decode(build, &crate::wire::Message::parse(&fixture!("season3-frag-throw-input")).unwrap().body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let mut mine_req = base_throw.clone();
        mine_req.object_ids = [Id { low: 0x710, ..LOCAL_PLAYER }, Id { low: 0x711, ..LOCAL_PLAYER }];
        mine_req.origin = [4., 1., 1.];
        mine_req.end.position = [4., 0., 1.];
        mine_req.end.elapsed_ms = 0;
        mine_req.fuse_ms = -1;
        {
            let m1 = &mut instance.members[1].member;
            mine_req.item = equip_test_gadget(m1, mine_item, &mine_req);
            let g1 = m1.gameplay.as_mut().unwrap();
            g1.player.abilities.on_throws(build, &mut g1.player.inventory, &[mine_req], &mut m1.ids, t1, 0, [4., 1., 1.]);
            g1.player.abilities.tick(build, &mut g1.player.inventory, &mut m1.ids, t1 + 100, t1 + 100);
            assert_eq!(g1.player.abilities.placed_mines().len(), 1);
        }

        // Player 0 (Alpha) throws an EMP grenade at [4., 0., 0.5].
        let emp_item = Id::from_guid("5C421F5C5FCDF5060002D8869C565466").unwrap();
        let mut emp_req = base_throw;
        emp_req.object_ids = [Id { low: 0x720, ..LOCAL_PLAYER }, Id { low: 0x721, ..LOCAL_PLAYER }];
        emp_req.origin = [0., 1., 0.];
        emp_req.end.position = [4., 0., 0.5];
        emp_req.end.elapsed_ms = 0;
        emp_req.fuse_ms = -1;
        let t0 = instance.members[0].member.server_clock();
        let score_before = instance.members[0].member.stats.score;
        {
            let m0 = &mut instance.members[0].member;
            emp_req.item = equip_test_gadget(m0, emp_item, &emp_req);
            let g0 = m0.gameplay.as_mut().unwrap();
            g0.player.abilities.on_throws(build, &mut g0.player.inventory, &[emp_req], &mut m0.ids, t0, 0, [0., 1., 0.]);
            g0.player.abilities.tick(build, &mut g0.player.inventory, &mut m0.ids, t0 + 100, t0 + 100);
        }

        instance.lockout();
        let g1 = instance.members[1].member.gameplay.as_ref().unwrap();
        assert!(!g1.player.abilities.deployment.unwrap().alive(), "EMP destroys unfolding Highwaymen turret");
        assert!(g1.player.abilities.placed_mines().is_empty(), "EMP disarms hostile Proximity Mine");
        let sent = opcodes(&mut queues[0]);
        assert_eq!(sent.iter().filter(|&&opcode| Some(opcode) == build.events.graph_outputs).count(), 1,
            "the thrower's impact graph hears whom it caught, which shows the EMP hit marker");
        assert!(!sent.contains(&build.events.damage_feedback), "not the guns' hit marker");
        assert!(instance.members[0].member.stats.score >= score_before + 100, "EMP credits both destroyed devices");
    }

    #[tokio::test]
    async fn purifier_and_firebomb_kills_carry_their_skill_icon_while_incendiary_rounds_stay_null() {
        use super::super::{damage_feedback::DAMAGE_TYPE_BURN, team::Team::{Alpha, Bravo}};
        use crate::wire::{Message, Reader};
        let build = crate::build::season3();
        let purifier = Id::from_guid("EBE060C25ED6282300033CB8C360A908").unwrap();
        let purifier_equip = Id::from_guid("EBE060C25ED60D1500032D9E79FEBBE2").unwrap();
        let firebomb = Id::from_guid("2736EF8C61FC79A20002BA8DDD6A19EA").unwrap();
        let firebomb_equip = Id::from_guid("2736EF8C61FC6BC8000303437ABA0941").unwrap();
        let incendiary = Id::from_guid("271647AA61FB81410009788458411A87").unwrap();
        let firearm = Id::from_guid("6ACD23B05EDFC6A500033109DC46488C").unwrap();

        let extract_death = |queue: &mut Receiver<Outgoing>| -> (u32, u32, i32) {
            let mut reader = crate::wire::FrameReader::default();
            while let Ok((_, bytes)) = queue.try_recv() { reader.push(&bytes); }
            let mut found = None;
            while let Some(frame) = reader.next_frame().unwrap() {
                let msg = Message::parse(&frame).unwrap();
                if msg.opcode != build.events.death_info { continue; }
                let mut r = Reader::new(&msg.body);
                let _record = r.uint().unwrap();
                for _ in 0..2 { let _ = r.byte().unwrap(); let _ = r.string(256).unwrap(); }
                for _ in 0..3 { let _ = r.f32().unwrap(); }
                let _ = (r.int().unwrap(), r.int().unwrap());
                let _ = (r.uint().unwrap(), r.uint().unwrap());
                let skill = r.uint().unwrap();
                let weapon = r.uint().unwrap();
                let _source_obj = r.uint().unwrap();
                let _attachments = r.uint().unwrap();
                let _combat_source = r.int().unwrap();
                let damage_type = r.int().unwrap();
                found = Some((skill, weapon, damage_type));
            }
            found.expect("death_info message")
        };

        for (label, weapon, kind, expected_skill, expected_weapon, expected_damage_type) in [
            ("purifier-direct", purifier, DamageKind::Standard, purifier_equip, purifier, super::super::damage_feedback::DAMAGE_TYPE_INVALID),
            ("purifier-burn", purifier, DamageKind::Burn { death_weapon: purifier }, purifier_equip, purifier, DAMAGE_TYPE_BURN),
            ("firebomb-burn", firebomb, DamageKind::Burn { death_weapon: firebomb }, firebomb_equip, firebomb, DAMAGE_TYPE_BURN),
            ("incendiary-burn", incendiary, DamageKind::Burn { death_weapon: firearm }, Id::NULL, firearm, DAMAGE_TYPE_BURN),
        ] {
            let (mut instance, mut queues) = lockout_world(&[(1, Alpha, 0.), (2, Bravo, 4.)], 0);
            instance.share();
            for q in &mut queues { opcodes(q); }
            instance.damage_player_kind(0, 1, weapon, PlayerHit {
                origin: [0.; 3], impact: [4., 1.2, 0.], part: TargetPart::Body, amount: 150., rewind: 0, melee: false, hard_headed: false,
            }, kind);
            let (skill_idx, weapon_idx, damage_type) = extract_death(&mut queues[0]);
            let ids = &instance.members[0].member.ids;
            assert_eq!(skill_idx, ids.index(expected_skill).unwrap(), "{label} skill");
            assert_eq!(weapon_idx, ids.index(expected_weapon).unwrap(), "{label} weapon");
            assert_eq!(damage_type, expected_damage_type, "{label} damage_type");
        }
    }

    #[tokio::test]
    async fn killing_a_player_with_an_active_ultimate_credits_ultimate_cancelled() {
        use super::super::{skills::{EquippedSkill, FlashShield}, team::Team::{Alpha, Bravo}};
        let build = crate::build::season3();
        let firearm = Id::from_guid("6ACD23B05EDFC6A500033109DC46488C").unwrap();

        // 1. Equipped ultimate (Purifier) active on victim -> credits UltimateCancelled (+100).
        let (mut instance, mut queues) = lockout_world(&[(1, Alpha, 0.), (2, Bravo, 4.)], 0);
        instance.share();
        for q in &mut queues { opcodes(q); }
        {
            let m1 = &mut instance.members[1].member;
            let now = m1.server_clock();
            let g1 = m1.gameplay.as_mut().unwrap();
            let faction = crate::content::get().faction(0).unwrap();
            g1.player.inventory.grant_skills(m1.build, LOCAL_PLAYER, faction.abilities[0], faction.ultimate, &mut m1.ids);
            let (ult_item, ult_type) = g1.player.inventory.skill_items().unwrap()[0];
            let Some(crate::content::Mechanic::EquippedTimed(timed)) = crate::content::get().ability(ult_type).unwrap().mechanic else { panic!("Purifier"); };
            g1.player.abilities.equipped = Some(EquippedSkill::accepted(ult_item, Id { low: 0x351, ..LOCAL_PLAYER }, timed, now, Id::NULL));
        }
        let score_before = instance.members[0].member.stats.score;
        instance.damage_player(0, 1, firearm, PlayerHit {
            origin: [0.; 3], impact: [4., 1.2, 0.], part: TargetPart::Body, amount: 150., rewind: 0, melee: false, hard_headed: false,
        });
        assert_eq!(instance.members[0].member.stats.score - score_before,
            score_feedback::Kind::Kill.score(build) + score_feedback::Kind::UltimateCancelled.score(build));
        let popup = &instance.members[0].member.gameplay.as_ref().unwrap().destroyed_popup;
        assert_eq!(popup.kind(), score_feedback::Kind::UltimateCancelled);
        assert_eq!(popup.shown()[0].source, 40);

        // 2. Flash Shield active on victim -> credits UltimateCancelled (+100).
        let (mut instance, mut queues) = lockout_world(&[(1, Alpha, 0.), (2, Bravo, 4.)], 0);
        instance.share();
        for q in &mut queues { opcodes(q); }
        {
            let m1 = &mut instance.members[1].member;
            let now = m1.server_clock();
            let ult_type = Id::from_guid("93D30865621F8C6A0002FA3C7E0033A4").unwrap();
            let inst = Id { low: 0x352, ..LOCAL_PLAYER };
            m1.ids.add(&[inst]);
            let Some(crate::content::Mechanic::FlashShield(cfg)) = crate::content::get().ability(ult_type).unwrap().mechanic else { panic!("FlashShield"); };
            m1.gameplay.as_mut().unwrap().player.abilities.flash_shield = Some(FlashShield::start(cfg, ult_type, inst, now));
        }
        let score_before = instance.members[0].member.stats.score;
        instance.damage_player(0, 1, firearm, PlayerHit {
            origin: [0.; 3], impact: [4., 1.2, 0.], part: TargetPart::Body, amount: 150., rewind: 0, melee: false, hard_headed: false,
        });
        assert_eq!(instance.members[0].member.stats.score - score_before,
            score_feedback::Kind::Kill.score(build) + score_feedback::Kind::UltimateCancelled.score(build));
        let popup = &instance.members[0].member.gameplay.as_ref().unwrap().destroyed_popup;
        assert_eq!(popup.kind(), score_feedback::Kind::UltimateCancelled);
        assert_eq!(popup.shown()[0].source, 49);

        // 3. No active ultimate -> only Kill (+100).
        let (mut instance, mut queues) = lockout_world(&[(1, Alpha, 0.), (2, Bravo, 4.)], 0);
        instance.share();
        for q in &mut queues { opcodes(q); }
        let score_before = instance.members[0].member.stats.score;
        instance.damage_player(0, 1, firearm, PlayerHit {
            origin: [0.; 3], impact: [4., 1.2, 0.], part: TargetPart::Body, amount: 150., rewind: 0, melee: false, hard_headed: false,
        });
        assert_eq!(instance.members[0].member.stats.score - score_before, score_feedback::Kind::Kill.score(build));
    }

    #[tokio::test]
    async fn the_starting_roster_keeps_full_teams_whatever_the_order_of_joining() {
        use super::super::match_world;

        let build = crate::build::season3();
        let log = log("starting-roster-keeps-bots");
        for teams in [[0, 1, 0], [0, 0, 0]] {
            let mut sizes = [0; 2];
            for team in teams { sizes[team] += 1; }
            let mut slots = [0; 2];
            let plans: Vec<_> = teams.iter().map(|&team| {
                let slot = slots[team];
                slots[team] += 1;
                match_world::Plan { roster_size: teams.len(), roster_team_sizes: Some(sizes), ..match_world::test_plan(build, 1, team, slot, 12) }
            }).collect();
            let mut host = match_member(1, plans[0], &log);
            host.bootstrap().unwrap();
            let (outgoing, _queue) = channel(256);
            let instances = Arc::new(Instances::new(4, 30, HitChecks::Block).with_bots(Some(super::super::bots::Preset::Random)));
            let mut instance = instance(WorldKind::Match, Some(match_world::Flow::new(plans[0], crate::game::time::now())), vec![Seat { member: host, outgoing, slot: 0 }], &log);
            instance.instances = instances;
            instance.fill_bots(build, plans[0]);
            for (index, &plan) in plans.iter().enumerate().skip(1) {
                let member = match_member(index + 1, plan, &log);
                let (outgoing, _queue) = channel(256);
                let (answer, rx) = oneshot::channel();
                instance.handle(Input::Join { member: Box::new(member), outgoing, answer });
                assert!(rx.await.unwrap().is_ok());
            }
            for team in [team::Team::Alpha, team::Team::Bravo] {
                assert_eq!(instance.members.iter().filter(|seat| seat.member.team == Some(team)).count(), 6, "{teams:?} {team:?}");
            }
            // The bots offset one more newcomer entirely, three more as far as the limit between the teams' bots allows.
            let [alpha, bravo] = super::super::bots::strengths(instance.members.iter().map(|seat| &seat.member));
            assert!((alpha - bravo).abs() <= if sizes[1] == 0 { 90. } else { 5. }, "{teams:?}: {alpha} against {bravo}");
        }
    }

    #[tokio::test]
    async fn teams_stay_full_however_often_a_player_leaves_and_rejoins() {
        use super::super::{bots, match_info::GameModeState, match_world};

        let build = crate::build::season3();
        let log = log("rejoins-keep-bots");
        let host_plan = match_world::Plan { roster_size: 1, roster_team_sizes: Some([1, 0]), ..match_world::test_plan(build, 1, 0, 0, 12) };
        let mut host = match_member(1, host_plan, &log);
        host.bootstrap().unwrap();
        let (outgoing, _queue) = channel(256);
        let now = crate::game::time::now();
        let mut flow = match_world::Flow::new(host_plan, now - Duration::from_secs(56));
        flow.tick(now - Duration::from_secs(56), 1);
        assert_eq!(flow.tick(now, 1).last().unwrap().state, GameModeState::InGame);
        let instances = Arc::new(Instances::new(4, 30, HitChecks::Block).with_bots(Some(bots::Preset::Random)));
        let mut instance = instance(WorldKind::Match, Some(flow), vec![Seat { member: host, outgoing, slot: 0 }], &log);
        instance.instances = instances;
        instance.fill_bots(build, host_plan);
        instance.balance_bots();
        let check = |instance: &Instance, at: &str| for team in [team::Team::Alpha, team::Team::Bravo] {
            let seats: Vec<_> = instance.members.iter().filter(|seat| seat.member.team == Some(team)).collect();
            assert_eq!(seats.len(), 6, "{at}: {team:?}");
            let [alpha, bravo] = bots::strengths(instance.members.iter().map(|seat| &seat.member));
            assert!((alpha - bravo).abs() <= 5., "{at}: {alpha} against {bravo}");
        };
        check(&instance, "start");
        for conn in 2..7 {
            let plan = match_world::test_plan(build, 1, 1, 0, 12);
            let (outgoing, _queue) = channel(256);
            let (answer, rx) = oneshot::channel();
            instance.handle(Input::Join { member: Box::new(match_member(conn, plan, &log)), outgoing, answer });
            assert!(rx.await.unwrap().is_ok());
            check(&instance, "joined");
            instance.members.retain(|seat| seat.member.conn() != conn);
            instance.forget(conn, None);
            instance.refill_bots(now);
            check(&instance, "left");
        }
        let names: std::collections::HashSet<_> = instance.members.iter().map(|seat| seat.member.admission.player.name.clone()).collect();
        assert_eq!(names.len(), instance.members.len(), "every bot has its own name");
    }

    #[tokio::test]
    async fn late_join_replaces_bot_on_same_team_without_changing_team_size() {
        use super::super::{match_info::GameModeState, match_world};

        let build = crate::build::season3();
        let log = log("late-join-replaces-bot");
        let mut plan_alpha = match_world::test_plan(build, 1, 0, 0, 2); plan_alpha.roster_size = 1;
        let plan_bravo = match_world::test_plan(build, 1, 1, 0, 2);
        let mut host = match_member(1, plan_alpha, &log);
        host.bootstrap().unwrap();
        let (out1, _q1) = channel(256);
        let now = crate::game::time::now();
        let mut flow = match_world::Flow::new(plan_alpha, now - Duration::from_secs(56));
        flow.tick(now - Duration::from_secs(56), 2);
        assert_eq!(flow.tick(now, 2).last().unwrap().state, GameModeState::InGame);
        let instances = Arc::new(Instances::new(4, 30, HitChecks::Block).with_bots(Some(super::super::bots::Preset::Random)));
        let mut instance = instance(WorldKind::Match, Some(flow), vec![Seat { member: host, outgoing: out1, slot: 0 }], &log);
        instance.instances = instances;
        instance.fill_bots(build, plan_alpha);
        assert_eq!(instance.members.iter().filter(|s| s.member.brain.is_some()).count(), 1, "one bot fills Bravo");
        assert_eq!(instance.members.iter().find(|s| s.member.brain.is_some()).and_then(|s| s.member.team), Some(team::Team::Bravo));

        let mut late = match_member(2, plan_bravo, &log);
        late.bootstrap().unwrap();
        let (out2, _q2) = channel(256);
        let (answer, rx) = oneshot::channel();
        instance.handle(Input::Join { member: Box::new(late), outgoing: out2, answer });
        assert!(rx.await.unwrap().is_ok(), "late joiner admitted");
        assert_eq!(instance.members.iter().filter(|s| s.member.brain.is_some()).count(), 0, "Bravo bot replaced by human");
        assert_eq!(instance.members.iter().filter(|s| s.member.brain.is_none()).count(), 2, "two humans playing");

        // The host has overrun the joiner's starting spawn: the joiner is placed away from it.
        let member = &mut instance.members[0].member;
        let gameplay = member.gameplay.as_mut().unwrap();
        gameplay.complete_initial_spawn();
        gameplay.player.phase = super::super::player::Phase::Playing;
        gameplay.player.health = 100.;
        gameplay.player.position = plan_bravo.spawn;
        instance.place_late_joiners();
        let late = instance.members.iter().find(|s| s.member.conn() == 2).unwrap().member.gameplay.as_ref().unwrap();
        let spawn = late.respawn_at.expect("a placement is chosen");
        assert!(super::distance(spawn.position, plan_bravo.spawn.position) >= 40., "{spawn:?}");
    }
}
