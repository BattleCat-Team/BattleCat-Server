//! A bot's decisions, after the original player bot behaviour (`bhv_bot`): roam the map's
//! waypoints, fight the enemy it sees with the difficulty profile's spring-damped aim, aim
//! error and shoot thresholds, reload and respawn.

mod tactics;

use std::f32::consts::{PI, TAU};

use crate::build::{CameraShake, CombatBonus, HipFire, MeleeCombat, WeaponCombat};
use crate::content::{self, BotDifficulty, Detonation, FieldEffect, GrenadeEffect, Mechanic, Spawn, TargetPart, WeaponGroup};
use crate::wire::Id;

use super::super::collision::{Collision, Query};
use super::super::skills::Deployment;
use super::super::team::Team;
use super::super::navigation::{Ledge, Ledges, Leg, Navigation};
pub use tactics::TacticCounts;
use tactics::PUSH_RADIUS;

use super::record::{self, Action, Ammo, BotThrow, Contact, Mantle, Record, SoldierHit, WeaponUse};

/// Clients send an input record about every 16 ms.
const RECORD_MS: u64 = 16;
/// A tick that fell behind writes at most this many records; the rest of the gap is skipped.
const MAX_RECORDS: u64 = 8;
/// The locomotion action a dying client sends.
const DYING: i32 = super::super::actions::DYING;
/// Logged client locomotion actions for jumping and sliding.
const JUMP_START: i32 = 7;
const JUMP_AIR: i32 = 8;
const LAND_START: i32 = 9;
const LAND_END: i32 = 10;
const SLIDE_START: i32 = 18;
const SLIDE_END: i32 = 20;

/// Live-measured speeds in metres per second (`pegasus/.../playermovement.juice`).
const RUN_SPEED: f32 = 4.9;
const CROUCH_SPEED: f32 = 2.8;
/// A client runs slower sideways and backwards, and slower again while it aims (measured with a submachine gun).
const STRAFE_SPEED: f32 = 3.9;
const BACK_SPEED: f32 = 3.8;
const AIM_SPEED: f32 = 0.81;
/// Sniper ADS movement speed (`myAimingMoveSpeedModifier = 0.75`) and scope-in settle time before firing.
const SNIPER_ADS_SPEED: f32 = 2.0;
const SNIPER_ADS_MS: u64 = 550;
const SNIPER_DAMAGE_RECOVERY_MS: u64 = 325;
const SNIPER_MAX_TURN_DEG_PER_SEC: f32 = 125.;
/// Shotgun ADS movement speed and settle time before tightening hip-fire spread.
const SHOTGUN_ADS_SPEED: f32 = 2.5;
const SHOTGUN_ADS_MS: u64 = 340;
/// A shotgun bot's pellet cone, in hip-fire spreads: aimed (Weak, Medium, Strong) and from the hip.
const SHOTGUN_ADS_SPREAD: [f32; 3] = [2.1, 1.9, 1.7];
const SHOTGUN_HIP_SPREAD: f32 = 2.4;
/// How far off a shotgun blast's centre can land, in degrees (Weak, Medium, Strong). A bot's view tracks its
/// target far more closely than a player's, so without this every blast is centred on the body.
const SHOTGUN_SLIP: [f32; 3] = [6.0, 5.0, 3.5];
/// Marksman rifles fire from the hip within this range, and beyond it only once the sight has settled.
const MARKSMAN_HIP_RANGE: f32 = 6.;
const MARKSMAN_ADS_MS: u64 = 300;
/// The share of a weapon's fire rate a bot reaches by pulling the trigger (Weak, Medium, Strong).
const SHOTGUN_CADENCE: [f32; 3] = [0.57, 0.65, 0.75];
const MARKSMAN_CADENCE: [f32; 3] = [0.65, 0.72, 0.8];
const SPRINT_SPEED: f32 = 7.2;
const SLIDE_SPEED: f32 = 8.2;
const SLIDE_MIN_SPEED: f32 = 5.0; // `myCrouchSlideMinVelocity`
const SLIDE_DECEL: f32 = 4.5; // `myCrouchSlideSlopeAccelerationCurve` at 0° slope
/// Max slide distance from `playermovement.juice` (`mySlideSprintForwardDistance = 3.0`), and live slide-cancel length.
const MAX_SLIDE_DISTANCE: f32 = 3.0;
const SLIDE_CANCEL_DISTANCE: f32 = 1.9;
/// Horizontal acceleration and deceleration (m/s², `myRunSpeed` in `playermovement.juice`).
const ACCEL: f32 = 30.;
const DECEL: f32 = 30.;
/// Bots run rather than sprint for moves shorter than this, and until they face within this angle of their way.
const SPRINT_MIN_DISTANCE: f32 = 4.;
const SPRINT_TURN: f32 = 0.5;
/// Slide-cancel and jump profiles (`myJumpHeight = 0.525` in `playermovement.juice`, 16 ms records).
const SLIDE_RECORDS: u8 = 26;
const JUMP_RECORDS: u8 = 28;
const JUMP_HEIGHT: f32 = 0.525;
const CORNER_ANGLE: f32 = 35. * PI / 180.;
/// Movement-state byte: standing, running, sprinting, crouched, sliding (running | crouched).
const STANDING: u8 = 0;
const RUNNING: u8 = 2;
const SPRINTING: u8 = 3;
const CROUCHED: u8 = 4;
const SLIDING: u8 = 6;
/// Stick magnitudes clients report running forward and strafing.
const STICK_FORWARD: f32 = 3157.;
const STICK_SIDE: f32 = 2556.;

/// Logged mantles take 33 input records (0.53 s), those up to 1.35 m about 22.
const MANTLE_RECORDS: usize = 33;
const LOW_MANTLE_RECORDS: usize = 22;
const LOW_MANTLE: f32 = 1.35;
/// The first part of a mantle closes in on the wall; the rest rises along it until the feet clear the top, and the
/// last records (at least this many) step onto it. Rising and moving over at once would cut through
/// the wall's lip.
const MANTLE_APPROACH: f32 = 0.25;
const MANTLE_STEP_OVER: usize = 4;
/// The share of the rise gained closing in, the most gained per record after, and how far from the foot to the
/// top the soldier is when it reaches the wall and when its feet clear the top (as logged clients move).
const MANTLE_APPROACH_LIFT: f32 = 0.15;
const MANTLE_RISE_STEP: f32 = 0.09;
const MANTLE_WALL: f32 = 0.45;
const MANTLE_RISEN: f32 = 0.6;
/// How long a bot waits before asking Ultra008 for a target again.
const TELEPORT_RETRY_MS: u64 = 1500;
const GRAVITY: f32 = 9.81;

const EYE_HEIGHT: f32 = 1.55;
const SOLDIER_HEIGHT: f32 = 1.8;
const SOLDIER_RADIUS: f32 = 0.35;
/// Phantom Aegis dome radius (metres) around the bearer's torso.
const AEGIS_RADIUS: f32 = 3.0;
/// Killstar's 0.5 s wind-up after the native duration multiplier, measured from its weapon actions.
const KILLSTAR_WINDUP_MS: u64 = 675;
/// The most a melee target's feet lie above or below the bot's.
const MELEE_HEIGHT: f32 = 1.2;
/// How close a bot comes before it swings, short of a player's full melee range.
const MELEE_REACH: f32 = 1.6;
/// How far the target may step back during the swing and still be hit.
const MELEE_FOLLOW: f32 = 0.4;
/// How long a bot has its target in view before it may melee it: Weak, Medium, Strong.
const MELEE_SIGHT_MS: [u64; 3] = [2000, 1600, 1200];
/// A player's melee reaches its target 210-246 ms after the swing starts, and the swing lasts 1.1-1.5 s (live logs).
const MELEE_STRIKE_MS: u64 = 230;
const MELEE_SWING_MS: u64 = 1250;
/// A player's Firebomb goes off about 600 ms after its gesture starts and is put away about 390 ms later (live logs).
const FIREBOMB_WINDUP_MS: u64 = 600;
const FIREBOMB_RECOVERY_MS: u64 = 390;
/// A fought target out of sight this long is reacted to anew when it shows again.
const REACQUIRE_GAP_MS: u64 = 300;
const HEAD_HEIGHT: f32 = 1.62;
const CHEST_HEIGHT: f32 = 1.15;
/// A crouched or sliding soldier's body heights as a share of a standing one's: logged shot origins lie
/// 1.1 m above the floor crouching, 1.55 m standing.
pub const CROUCHED_SCALE: f32 = 1.1 / 1.55;
/// How far a shot that hits nothing reports its end.
const SHOT_RANGE: f32 = 150.;
/// Bots notice enemies in front of them up to this range, and any enemy this close.
const SIGHT_RANGE: f32 = 80.;
const HALF_VISION_CONE: f32 = 70. * PI / 180.;
const HEARING_RANGE: f32 = 6.;
/// The original `CombatTargetDuration`: a lost target is chased this long.
const TARGET_MEMORY_MS: u64 = 5000;
/// Reload length; the server only checks that a reload conserves rounds.
const RELOAD_MS: u64 = 2500;
/// `waypointnavigationconfig`: each use makes a waypoint costlier, and the cost decays.
const WAYPOINT_USE_COST: f32 = 5.;
const WAYPOINT_COST_DECAY: f32 = 0.5;
/// Grid spacing of the roam goals spread over a map's walkable area.
pub const ROAM_SPACING: f32 = 8.;
/// Goals this far above the map's lowest goal count as high ground, which bots prefer by this much cost.
const HIGH_GROUND: f32 = 1.;
const HIGH_GROUND_BONUS: f32 = 6.;
/// How often a bot without a target heads for an enemy's area instead of the cheapest waypoint.
const INVESTIGATE_CHANCE: f32 = 0.35;
/// How often a bot that chose kill-chasing in an objective mode heads directly toward a living enemy.
const KILL_CHASE_CHANCE: f32 = 0.70;
/// A goal another bot heads for costs this much more, falling off to nothing this far from it, so bots spread out.
const CROWD_COST: f32 = 15.;
const CROWD_RADIUS: f32 = 25.;
/// Each bot closes in on a target from up to this far either side of the direct line, and strafes away from
/// a teammate this close.
const FLANK_ANGLE: f32 = 12. * PI / 180.;
const ELBOW_ROOM: f32 = 6.;
/// Bots shoot hostile devices they see within this range, and notice one this close whichever way they face.
const DEVICE_SIGHT_RANGE: f32 = 40.;
const DEVICE_NOTICE_RANGE: f32 = 10.;
/// Medium/Strong bots shoot a device before a soldier when it is this much nearer than the soldier and within this
/// range, or while the bot takes damage (server policy).
const DEVICE_PREFERENCE: f32 = 0.7;
const DEVICE_CLOSE_THREAT: f32 = 15.;
/// Bots spread inside an objective's capture zone and hold within this radius until captured.
const OBJECTIVE_SPREAD: f32 = 2.2;
const OBJECTIVE_HOLD_RADIUS: f32 = 2.5;
/// An anchor holds an angle on the objective from this far away, a few seconds at a time, and gives the spot up
/// once the objective moved `ANCHOR_LEASH` away. It chases only targets within `ANCHOR_CHASE` of its spot.
const ANCHOR_RANGE: std::ops::RangeInclusive<f32> = 12. ..=30.;
const ANCHOR_HOLD_MS: u64 = 3000;
const ANCHOR_HOLD_SPAN_MS: usize = 3000;
const ANCHOR_LEASH: f32 = 32.;
/// A smoke cloud never lands this near an objective (a flag, a payload): its cloud and the sightline over the point
/// stay clear for everyone who fights for it.
const SMOKE_OBJECTIVE_CLEARANCE: f32 = 24.;
/// Nor this near a living teammate, whose view the cloud would take.
const SMOKE_ALLY_CLEARANCE: f32 = 10.;
/// A bot throws a smoke at most this rarely: a minimum and a random span, in milliseconds.
const SMOKE_GAP_MS: (u64, usize) = (70_000, 70_000);
const ANCHOR_CHASE: f32 = 15.;
/// A flanker stages this far from the objective, off the line it would walk straight in on.
const FLANK_RANGE: std::ops::RangeInclusive<f32> = 18. ..=38.;
/// Flankers and hunters this close to an objective the enemy captures join its defence.
const THREAT_RESPONSE: f32 = 40.;
/// The chance that a hunter's next goal is near a living enemy.
const HUNT_CHANCE: f32 = 0.8;
/// Teammates heading for the same objective take different lanes: ground within a cell of another's route there
/// costs this much more per metre (server policy). Routes merge freely near the bot and near the objective.
const LANE_CELL: f32 = 4.;
const LANE_PENALTY: f32 = 1.5;
const LANE_FREE_NEAR_BOT: f32 = 8.;
const LANE_FREE_NEAR_OBJECTIVE: f32 = 12.;
const ROUTE_REFRESH_MS: u64 = 1500;
/// A bot on a post keeps it until another is this much nearer.
const POST_LEAD: f32 = 20.;
/// Distances from a post's middle that its bots stand at: around the payload, inside its 6 m scoring radius, and in a hill.
const PAYLOAD_STANDS: [f32; 3] = [2.7, 3.7, 4.7];
const HILL_STANDS: [f32; 5] = [0.9, 2.2, 3.5, 4.8, 6.1];
/// Bots on a post keep at least this far from where the others stand or head for.
const STAND_ROOM: f32 = 1.8;
/// This near its post a bot moves from stand to stand, and follows the payload this often.
const POST_REACH: f32 = 9.;
const POST_FOLLOW_MS: u64 = 400;
/// How far bots keep their centre from the payload's body, and how far out they walk around its corners.
const COVER_MARGIN: f32 = 0.4;
const COVER_CORNER: f32 = 0.6;
const STUCK_MS: u64 = 2500;
/// Routes keep this far from the zones a bot may not enter; its steps only stop at the zone itself.
const ZONE_MARGIN: f32 = 0.5;
/// How near its objectives a mode with a single front keeps its bots' goals, and how far one may fall behind.
pub const OBJECTIVE_LEASH: f32 = 45.;
const LEASH_SLACK: f32 = 10.;
/// A bot held up this long is reported in the log.
const STUCK_REPORT_MS: u64 = 4000;

/// The bot's currently ready abilities, ultimate, gadget and active utility state.
#[derive(Debug, Clone, Copy)]
pub struct BotKit {
    /// Ready active ability `(item_instance, item_type)`.
    pub ability: Option<(Id, Id)>,
    /// Ready ultimate `(item_instance, item_type)`.
    pub ultimate: Option<(Id, Id)>,
    /// Ready gadget `(item_instance, item_type)` with clip > 0.
    pub gadget: Option<(Id, Id)>,
    /// Active Purifier flamethrower weapon type, if currently equipped.
    pub purifier: Option<Id>,
    /// Active Aegis blaster `(weapon_type, area_config)`, if currently equipped.
    pub area_weapon: Option<(Id, content::AreaWeapon)>,
    /// Whether the bot is currently cloaked (Digital Ghillie Suit).
    pub cloaked: bool,
    /// Whether Sonar Goggles is active (5.7 pistol + wallhack tracking).
    pub sonar_active: bool,
    pub blocks_fire: bool,
    pub speed_scale: f32,
    pub holsters_primary: bool,
    pub skill_weapon: Option<SkillWeapon>,
    pub stow_idle_skill: bool,
    pub held_shield: bool,
    pub blitz_shield: bool,
    pub melee: Option<(MeleeCombat, bool)>,
    /// The raised Flash Shield, while it lasts.
    pub flash_shield: Option<FlashKit>,
    /// The running ultimate's lock-on teleport (Ultra008), while it lasts.
    pub teleport: Option<content::Teleport>,
}

/// A raised Flash Shield: its graph instance, flash cone and whether its flash is off cooldown.
#[derive(Debug, Clone, Copy)]
pub struct FlashKit {
    pub instance: Id,
    pub flash: super::super::skills::flash_shield::FlashPulse,
    pub can_flash: bool,
}

impl Default for BotKit {
    fn default() -> Self {
        Self { ability: None, ultimate: None, gadget: None, purifier: None, area_weapon: None, cloaked: false, sonar_active: false,
            blocks_fire: false, speed_scale: 1., holsters_primary: false, skill_weapon: None,
            stow_idle_skill: false, held_shield: false, blitz_shield: false, melee: None, flash_shield: None, teleport: None }
    }
}

#[derive(Debug)]
enum ThrowState {
    Windup { throw: BotThrow, release_at: u64, position: [f32; 3], cook_ms: u64, recovery_ms: u64 },
    /// `put_away` is a thrown ability, which the player's client puts away (idle) once its throw animation ends.
    Recovery { until: u64, impact: Option<(u64, record::BotImpact)>, put_away: Option<Id> },
}

/// A melee swing under way.
#[derive(Debug, Clone, Copy)]
struct Swing {
    conn: usize,
    /// When it reaches its target; None once it has.
    strike_at: Option<u64>,
    ends_at: u64,
}

/// A hostile deployed device (Mag Barrier, El Remedio, Spiderbot, ADS) visible to bots for EMP / Lockout / Hijack.
#[derive(Debug, Clone, Copy)]
pub struct HostileDevice {
    /// The device's entity in this bot's remote view (for Hijack).
    pub entity: Option<Id>,
    pub position: [f32; 3],
    /// Where rounds hit it, while it can be shot (not a barrier, deployed and alive).
    pub aim: Option<[f32; 3]>,
    /// True when this device is actively pursuing or its controller recently hurt this bot.
    pub threatening: bool,
}

/// Out-of-band skill/fire events a bot sends on `AGENT_STREAM` alongside its input batch.
#[derive(Debug, Clone, PartialEq)]
pub enum BotCommand {
    SkillStart { scripts: [Id; 3], instance: Id, flags: u8 },
    SkillStartPlaced { scripts: [Id; 3], instance: Id, flags: u8, weapon: Id, position: [f32; 3], facing: [f32; 3] },
    SkillRound { script: Id, instance: Id, weapon: Id, origin: [f32; 3], direction: [f32; 3] },
    Melee { target: Id, direction: [f32; 3], special: bool },
    /// Starts or ends a melee swing, which observers animate.
    MeleeSwing(bool),
    ContinuousFire { weapon: Id, firing: bool, direction: [f32; 3] },
    ValidateTargets { instance: Id, node: i32, entity: Id, position: [f32; 3], camera: [f32; 3] },
    /// Starts or stops aiming down sights (the agent report's state bit).
    Aim(bool),
    Windup { previous: (bool, bool), current: (bool, bool) },
    /// A network-synced graph listener firing, such as Flash Shield's `ShootPressed`.
    NodeFinished { instance: Id, node: i32 },
}

#[derive(Debug, Clone, Copy)]
pub struct SkillWeapon {
    pub item: Id,
    pub item_type: Id,
    pub clip: i32,
    pub reserve: i32,
    pub capacity: i32,
    pub reload_ms: u64,
    pub projectile: Option<content::ProjectileWeapon>,
    pub flame: Option<content::Flame>,
    pub health_ammo: bool,
    pub hitscan: bool,
    pub interval_ms: u64,
}

/// What a bot does between fights in an objective mode. A team spreads its bots over these, so the objective,
/// angles on it, its flanks and the rest of the map are played at once instead of by one group.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    /// Plays the objective itself.
    Objective,
    /// Holds an angle on the objective from a distance.
    Anchor,
    /// Comes at the objective from the side.
    Flank,
    /// Looks for enemies anywhere.
    Hunt,
}

/// Each role's share of a team's bots.
const ROLE_SHARES: [(Role, f32); 4] = [(Role::Objective, 0.4), (Role::Anchor, 0.25), (Role::Flank, 0.2), (Role::Hunt, 0.15)];

/// Seeded per-bot playstyle traits so every bot on a team has a distinct tactical footprint.
#[derive(Debug, Clone, Copy)]
struct Personality {
    /// 0.0 (anchor/cautious) .. 1.0 (aggressive/flanker).
    aggression: f32,
    /// 0.0 (conservative utility) .. 1.0 (proactive utility).
    tactical: f32,
    /// 0.0 (slayer-leaning) .. 1.0 (objective-driven).
    objective_drive: f32,
}

/// What the bot knows of its own soldier from the server.
pub struct Me<'a> {
    /// The bot's connection number.
    pub conn: usize,
    pub team: Option<Team>,
    pub now: u64,
    pub alive: bool,
    /// The first spawn completed and the match runs.
    pub active: bool,
    pub incarnation: u64,
    /// True on the tick a server-side position correction (e.g. Ultra008 teleport) moved the bot mid-life.
    pub teleported: bool,
    pub spawn: Spawn,
    /// Records measure positions from here.
    pub origin: [f32; 3],
    pub weapon: Option<Held<'a>>,
    /// Enemies that hit this bot, newest first.
    pub attackers: Vec<usize>,
    /// Current health divided by maximum health (0.0..=1.0+).
    pub health_ratio: f32,
    /// Ready abilities, ultimate and gadget.
    pub kit: BotKit,
    /// Living allies with health below 75% (`position`, `health_ratio`).
    pub hurt_allies: Vec<([f32; 3], f32)>,
    /// Hostile deployed devices in the match.
    pub hostile_devices: Vec<HostileDevice>,
}

#[derive(Clone)]
pub struct Held<'a> {
    pub item: Id,
    pub item_type: Id,
    pub clip: i32,
    pub reserve: i32,
    pub capacity: i32,
    pub combat: &'a WeaponCombat,
    pub bonus: CombatBonus,
}

/// Another soldier as the bot perceives it.
#[derive(Debug, Clone, Copy)]
pub struct Soldier {
    pub conn: usize,
    /// Its entity in the bot's world, once shown there.
    pub entity: Option<Id>,
    pub position: [f32; 3],
    pub heading: f32,
    pub alive: bool,
    /// Crouched or sliding, so its body is lower.
    pub crouched: bool,
    /// Held ballistic shield body part (Blitz Shield / Flash Shield), if raised.
    pub shield_part: Option<Id>,
    /// Active Phantom Aegis dome around this soldier.
    pub aegis: bool,
    /// Map collision and smoke leave a line of sight from the bot's eyes.
    pub in_sight: bool,
    /// Digital Ghillie Suit active camo is concealing this soldier from this bot (not revealed by sonar/intel).
    pub cloaked: bool,
}

/// How much of a standing soldier's height a soldier's body has.
pub fn body_scale(crouched: bool) -> f32 {
    if crouched { CROUCHED_SCALE } else { 1. }
}

pub struct World<'a> {
    pub enemies: &'a [Soldier],
    /// Where the living teammates stand.
    pub allies: &'a [[f32; 3]],
    /// Active hostile blocking deployments (e.g. Mag Barrier).
    pub barriers: &'a [Deployment],
    /// Enemy spawn room volumes that this bot must not enter or cross into.
    pub forbidden_zones: &'a [crate::build::SpawnZone],
    /// Active spawn areas of both teams, whose barriers stop rounds into and out of them.
    pub spawn_barriers: &'a [crate::build::SpawnZone],
        /// Solid bodies the map's collision lacks: Escort's payload, Bomb!'s terminals. Bots walk around them.
    pub cover: &'a [crate::build::SpawnZone],
    pub collision: Option<&'a Collision>,
    pub navigation: Option<&'a Navigation>,
}

/// The match's roam goals and their use costs, which all its bots share so that they spread out.
pub struct Roam {
    points: Vec<[f32; 3]>,
    costs: Vec<f32>,
    /// A fixed cost per goal: negative on high ground.
    bias: Vec<f32>,
    at: u64,
    /// The walls bots mantle up and drop down.
    ledges: Ledges,
    /// The goal each bot heads for, by connection.
    claims: std::collections::HashMap<usize, [f32; 3]>,
    approaches: std::collections::HashMap<usize, Approach>,
    /// The ground cells each bot's route to its approached objective crosses, by connection.
    lanes: std::collections::HashMap<usize, Vec<(i32, i32)>>,
    /// Objective areas (a mode's capture zones) that bots without a target head for.
    objectives: Vec<Objective>,
    /// The first objective is a point soldiers must stand at (Occupy's hill, Escort's payload); who holds it, by connection.
    post: Option<Post>,
    posted: std::collections::HashMap<usize, Team>,
    /// Bots with a job of their own (Bomb!: fetch the detonator, plant, defuse), by connection.
    tasks: std::collections::HashMap<usize, Task>,
    /// Per team, the zones no route of its bots enters: enemy spawn rooms and Escort's closed checkpoint doors.
    avoided: [Vec<crate::build::SpawnZone>; 2],
    /// The team of the bot that plans now.
    side: Option<Team>,
    /// Per team, whether a bot can get to each of `points` around the avoided zones; empty while unknown.
    reachable: [Vec<bool>; 2],
    /// With one place to fight over (a payload, the open zones of a phase), goals lie this near an objective: a map
    /// several hundred metres long leaves bots walking for a whole life otherwise.
    leash: Option<f32>,
    /// Each bot's team and role, by connection.
    roles: std::collections::HashMap<usize, (Team, Role)>,
    /// What the teams learned of the fight.
    known: tactics::Knowledge,
}

/// A place one bot must get to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Task {
    pub spot: [f32; 3],
    /// The bot is at work there and stays.
    pub busy: bool,
}

/// A point soldiers must stand at. Its bots spread over it instead of meeting in its middle.
#[derive(Debug, Clone)]
pub struct Post {
    /// How many bots of each team hold it.
    pub bots: [usize; 2],
    /// The area they stand in; without one they stand around the objective, clear of the payload.
    pub area: Option<crate::build::SpawnZone>,
}

#[derive(Clone, Copy)]
struct Approach {
    team: Team,
    objective: [f32; 3],
    staging: Option<[f32; 3]>,
}

/// A mode's capture area as a spot inside it, the team holding it unchallenged, and any active capture/contest.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Objective {
    pub spot: [f32; 3],
    pub held_by: Option<Team>,
    pub captor: Option<Team>,
    pub contested: bool,
}

impl Roam {
    pub fn new(points: Vec<[f32; 3]>, ledges: Ledges) -> Self {
        let floor = points.iter().map(|point| point[1]).fold(f32::INFINITY, f32::min);
        let bias = points.iter().map(|point| if point[1] >= floor + HIGH_GROUND { -HIGH_GROUND_BONUS } else { 0. }).collect();
        Self { costs: vec![0.; points.len()], bias, points, at: 0, ledges, claims: Default::default(),
            approaches: Default::default(), lanes: Default::default(), objectives: Vec::new(), post: None, posted: Default::default(), tasks: Default::default(), avoided: Default::default(), side: None,
            reachable: Default::default(), leash: None,
            roles: Default::default(), known: Default::default() }
    }

    /// Sets the zones each team's routes go around; the navigation mesh, baked from static tiles, leaves them open.
    /// They must be the zones the team's bots may not step into, or a bot plans ways it cannot walk.
    pub fn set_avoided(&mut self, zones: &[Vec<crate::build::SpawnZone>; 2], navigation: Option<&Navigation>) {
        let changed = self.avoided != *zones;
        if changed { self.avoided.clone_from(zones); }
        // The objective is where both teams must be able to go, so what it cannot reach is behind a closed door.
        let Some((navigation, seed)) = navigation.zip(self.objectives.first().map(|objective| objective.spot)) else {
            if changed { self.reachable = Default::default(); }
            return;
        };
        for (zones, reachable) in self.avoided.iter().zip(&mut self.reachable) {
            if zones.is_empty() {
                reachable.clear();
            } else if changed || reachable.len() != self.points.len() {
                *reachable = navigation.reachable(navigation.snap(seed).unwrap_or(seed), &self.points, &self.ledges,
                    &|a, b| segment_enters_forbidden(zones, a, b, ZONE_MARGIN));
                // An objective off the mesh, or in a zone itself, tells nothing.
                if reachable.iter().filter(|&&open| open).count() < 10 { reachable.fill(true); }
            }
        }
    }

    pub fn set_leash(&mut self, leash: Option<f32>) {
        self.leash = leash;
    }

    /// The roam goals the planning bot can get to, by index.
    fn open_points(&self) -> impl Iterator<Item = usize> + '_ {
        let reachable = self.side.map_or(&[][..], |team| &self.reachable[team as usize]);
        (0..self.points.len()).filter(|&index| reachable.get(index).copied().unwrap_or(true))
    }

    /// Whether `point` lies near enough to the fight, `slack` metres over the leash allowed.
    fn on_mission(&self, point: [f32; 3], slack: f32) -> bool {
        self.leash.is_none_or(|leash| self.objectives.is_empty()
            || self.objectives.iter().any(|objective| flat_length(sub(objective.spot, point)) <= leash + slack))
    }

    /// `Navigation::route_over` around the avoided zones.
    fn route(&self, can_mantle: bool, navigation: &Navigation, from: [f32; 3], to: [f32; 3]) -> Vec<Leg> {
        self.route_weighted(can_mantle, navigation, from, to, &|_| 0.)
    }

    /// `route` where ground counts as longer by `extra`, and by what the team knows of its danger.
    fn route_weighted(&self, can_mantle: bool, navigation: &Navigation, from: [f32; 3], to: [f32; 3], extra: &dyn Fn([f32; 3]) -> f32) -> Vec<Leg> {
        let avoided = self.side.map_or(&[][..], |team| &self.avoided[team as usize]);
        navigation.route_over_avoiding(&self.ledges, can_mantle, from, to, &|p| extra(p) + self.danger_cost(p), &|a, b| segment_enters_forbidden(avoided, a, b, ZONE_MARGIN))
    }

    /// A route from `from` to `goal` that keeps off the ground cells the routes of `conn`'s teammates cross where
    /// another way exists, recorded as `conn`'s own lane.
    fn spread_route(&mut self, can_mantle: bool, navigation: &Navigation, conn: usize, from: [f32; 3], goal: [f32; 3]) -> Vec<Leg> {
        let team = self.roles.get(&conn).map(|&(team, _)| team);
        let used: std::collections::HashSet<(i32, i32)> = self.lanes.iter()
            .filter(|&(&other, _)| other != conn && team.is_some_and(|team| self.roles.get(&other).is_some_and(|&(t, _)| t == team)))
            .flat_map(|(_, cells)| cells.iter().copied()).collect();
        let path = self.route_weighted(can_mantle, navigation, from, goal, &|p| {
            let free = flat_length(sub(p, from)) < LANE_FREE_NEAR_BOT || flat_length(sub(p, goal)) < LANE_FREE_NEAR_OBJECTIVE;
            if !free && used.contains(&lane_cell(p)) { LANE_PENALTY } else { 0. }
        });
        self.lanes.insert(conn, lane_cells(from, &path));
        path
    }

    /// Makes the first objective a post and picks the bots that hold it from the living ones (`bots`): those already
    /// there, then the nearest, so that the rest of each team keeps its roles.
    pub fn set_post(&mut self, post: Option<Post>, bots: &[(usize, Team, [f32; 3])]) {
        self.post = post;
        let Some((post, spot)) = self.post.as_ref().zip(self.objectives.first().map(|objective| objective.spot)) else {
            self.posted.clear();
            return;
        };
        self.posted.retain(|conn, team| bots.iter().any(|(bot, side, _)| bot == conn && side == team));
        for team in [Team::Alpha, Team::Bravo] {
            let mut near: Vec<_> = bots.iter().filter(|&&(_, side, _)| side == team).map(|&(conn, _, at)| {
                let lead = if self.posted.contains_key(&conn) { POST_LEAD } else { 0. };
                (distance(at, spot) - lead, conn)
            }).collect();
            near.sort_by(|a, b| a.0.total_cmp(&b.0));
            for (index, (_, conn)) in near.into_iter().enumerate() {
                if index < post.bots[team as usize] { self.posted.insert(conn, team); } else { self.posted.remove(&conn); }
            }
        }
    }

    /// Sets the areas that bots contest or defend; none sends them roaming.
    pub fn set_objectives(&mut self, objectives: Vec<Objective>) {
        self.objectives = objectives;
    }

    /// Gives each named bot its job; the others have none.
    pub fn set_tasks(&mut self, tasks: Vec<(usize, Task)>) {
        self.tasks = tasks.into_iter().collect();
    }

    /// The objectives `conn` plays: a post is left to the bots that hold it.
    fn objectives_of(&self, conn: usize) -> &[Objective] {
        let skip = usize::from(self.post.is_some() && !self.posted.contains_key(&conn)).min(self.objectives.len());
        &self.objectives[skip..]
    }

    /// Claims the goal nearest to `point` that no other bot heads for nearby and that lies outside `forbidden`.
    fn claim_near(&mut self, conn: usize, point: [f32; 3], forbidden: &[crate::build::SpawnZone]) -> [f32; 3] {
        let cost = |goal: [f32; 3]| distance(goal, point) + self.crowd(goal, conn);
        let goal = self.open_points().map(|index| self.points[index])
            .filter(|&p| !in_forbidden(forbidden, p, 0.8))
            .min_by(|&a, &b| cost(a).total_cmp(&cost(b)))
            .or_else(|| self.points.iter().copied().min_by(|&a, &b| cost(a).total_cmp(&cost(b))))
            .unwrap_or(point);
        self.claims.insert(conn, goal);
        goal
    }

    /// What the other bots' goals add to `point`.
    fn crowd(&self, point: [f32; 3], conn: usize) -> f32 {
        self.claims.iter().filter(|&(&claimant, _)| claimant != conn)
            .map(|(_, &goal)| CROWD_COST * (1. - distance(point, goal) / CROWD_RADIUS).max(0.)).sum()
    }

    /// Hands a (re)spawned bot the role its team lacks most; `leaning` adds the bot's own preference per role.
    fn assign_role(&mut self, conn: usize, team: Team, leaning: [f32; 4]) -> Role {
        self.roles.remove(&conn);
        let members = self.roles.values().filter(|&&(other, _)| other == team).count() + 1;
        let held = |role| self.roles.values().filter(|&&(other, held)| other == team && held == role).count();
        let (role, _) = ROLE_SHARES.iter().zip(leaning)
            .map(|(&(role, share), lean)| (role, share * members as f32 - held(role) as f32 + lean))
            .max_by(|a, b| a.1.total_cmp(&b.1)).expect("roles exist");
        self.roles.insert(conn, (team, role));
        role
    }

    fn decay(&mut self) {
        let now = self.known.clock;
        let elapsed = now.saturating_sub(self.at) as f32 / 1000.;
        self.at = now;
        for cost in &mut self.costs { *cost = (*cost - WAYPOINT_COST_DECAY * elapsed).max(0.); }
    }
}

#[derive(Debug, Clone, Copy)]
struct Target {
    conn: usize,
    since: u64,
    seen_at: u64,
    /// Since when it has been in view without a break.
    in_view_since: u64,
    position: [f32; 3],
    crouched: bool,
    velocity: [f32; 3],
    /// The aim error in radians as heading and pitch, and when the bot picks another.
    error: [f32; 2],
    error_until: u64,
    aim_height: f32,
    shooting: bool,
    /// The reaction and hesitation before the first round.
    ready_at: u64,
    /// A hostile device (Highwaymen turret, drones, ...) at `position`, its hitbox centre, rather than soldier `conn`.
    device: bool,
}

#[derive(Debug, Clone, Copy)]
struct Spotted {
    since: u64,
    last: u64,
    reacquire: bool,
}

/// Delayed shimmer-ping tracking for cloaked (Digital Ghillie Suit) enemies on Medium/Strong bots.
#[derive(Debug, Clone, Copy)]
struct CloakPing {
    since: u64,
    last_seen: u64,
    ping_at: u64,
    position: [f32; 3],
}

/// Why a bot's last step failed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hindrance {
    /// `zone` (a closed door or enemy spawn room across the path), `no-route`, or `no-progress` along a route.
    pub kind: &'static str,
    /// Where the bot was heading.
    pub towards: [f32; 3],
    /// How many times it was stopped since it last got on.
    pub count: u32,
}

/// A bot that wanted to move but got nowhere for `STUCK_REPORT_MS`.
#[derive(Debug, Clone)]
pub struct Stuck {
    pub position: [f32; 3],
    pub role: String,
    pub hindrance: Hindrance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ControlMode {
    #[default]
    Auto,
    Hold,
    Passive,
    Combat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForceUse {
    Ability,
    Ultimate,
    Gadget,
}

pub struct Brain {
    /// This bot's place in its match's roster.
    pub(super) place: Option<super::Place>,
    /// Last emitted input record for delta-compressing subsequent batches.
    pub(super) last_record: Option<super::record::DeltaBase>,
    tier: super::Difficulty,
    difficulty: BotDifficulty,
    control_mode: ControlMode,
    move_goal: Option<[f32; 3]>,
    force_use: Option<ForceUse>,
    random: Random,
    sequence: i32,
    clock: Option<u64>,
    locomotion: u32,
    weapon_sequence: u32,
    ammo_counter: u8,
    pellet_counter: u8,
    contact_tail: i32,
    incarnation: Option<u64>,
    /// The placement the bot last stood at: the origin its records count from.
    origin: Option<[f32; 3]>,
    dying_sent: bool,
    position: [f32; 3],
    /// Facing (`atan2(dx, dz)`) and vertical look, radians, and their angular velocities.
    heading: f32,
    pitch: f32,
    turn: [f32; 2],
    /// Smoothed horizontal movement speed (m/s) and unit direction `[dx, dz]` for natural deceleration.
    speed: f32,
    move_dir: [f32; 2],
    /// Active slide (remaining 16 ms records), distance slid so far, clamp limit, and jump-cancel flag.
    slide_left: u8,
    slide_distance: f32,
    slide_limit: f32,
    slide_cancel: bool,
    /// Set when a slide ended without a jump-cancel (e.g. under a low ceiling or into a ledge/teleport)
    /// so the bot emits `JUMP_START` as soon as it is clear and grounded, preventing remote clients from
    /// staying stuck in the sliding animation.
    slide_exit_pending: bool,
    /// Active jump (`1..=JUMP_RECORDS` while airborne) and vertical height currently added above the floor.
    jump_step: u8,
    jump_offset: f32,
    land_pending: bool,
    blitz_shield: bool,
    /// Server clock before which the bot cannot ADS or fire (e.g. while stowing Blitz Shield and drawing primary).
    weapon_ready_at: u64,
    next_slide_at: u64,
    next_jump_at: u64,
    path: Vec<Leg>,
    /// The positions of a mantle or drop in progress, one per record, with the action each record carries.
    traverse: std::collections::VecDeque<([f32; 3], Option<Action>)>,
    navigation_sequence: u32,
    /// The heading held while a mantle lasts.
    facing: Option<f32>,
    routed_at: u64,
    decided_at: u64,
    /// Where the bot last got on by a metre, and when, or when it last tried another way.
    progress: ([f32; 3], u64),
    /// When the bot last got on by a metre.
    moved_at: u64,
    /// What last kept the bot from moving on since then, and whether that stop was reported.
    hindrance: Option<Hindrance>,
    stuck_reported: bool,
    sprinting: bool,
    /// Running after the target rather than strafing in front of it.
    chasing: bool,
    /// The bot's own angle off the line to its target when it closes in.
    flank: f32,
    target: Option<Target>,
    /// Enemies currently or recently inside vision, for realistic perception / re-acquire delays.
    spotted: std::collections::HashMap<usize, Spotted>,
    /// Delayed shimmer pings for cloaked (Digital Ghillie Suit) enemies on higher-skill bots.
    cloak_pings: std::collections::HashMap<usize, CloakPing>,
    /// Attackers who recently damaged this bot from outside awareness, for surprise turn delay.
    surprised: std::collections::HashMap<usize, u64>,
    next_round: u64,
    /// Rounds remaining in the current burst (for burst-fire weapons like M16A4, FAMAS, 93R) and which weapon started it.
    burst_remaining: u32,
    burst_weapon: Option<Id>,
    /// Clock when the bot slowed into ADS stance with a sniper rifle (cleared when moving fast, jumping, sliding or target lost).
    sniper_aim_since: Option<u64>,
    /// Clock when the bot slowed into ADS stance with a shotgun (cleared when moving fast, jumping, sliding or target lost).
    shotgun_aim_since: Option<u64>,
    /// Clock when the bot raised a marksman rifle's sight at its target.
    marksman_aim_since: Option<u64>,
    /// How far firing has widened the weapon's spread from its least (0) to its most (1), and the last round's clock.
    spread_blend: f32,
    last_round: u64,
    /// The last record the bot sprinted in.
    sprinted_at: u64,
    /// A reload that started: the clip and reserve before it, for the report that animates it for observers.
    reload_started: Option<(i32, i32)>,
    reload_until: Option<u64>,
    skill_reload_until: Option<u64>,
    strafe: f32,
    strafe_until: u64,
    paused_until: u64,
    actions: Vec<Action>,
    /// Per-bot playstyle personality.
    personality: Personality,
    role: Role,
    /// An anchor's spot, when it moves on and where it looks while it holds.
    hold: Option<([f32; 3], u64, [f32; 3])>,
    /// Where a bot on a post stands, from the post's middle, and until when.
    stand: Option<([f32; 3], u64)>,
    /// Out-of-band skill/fire commands emitted this tick.
    commands: Vec<BotCommand>,
    /// Monotonic client-side sequence/counters for throws and predicted skill instances.
    throw_sequence: u32,
    throw_counter: u8,
    equip_sequence: u32,
    throw_state: Option<ThrowState>,
    skill_drawn_at: Option<u64>,
    next_melee_at: u64,
    swing: Option<Swing>,
    client_id_counter: u64,
    /// Rate-limiting and tactical spacing between utility deployments.
    next_utility_check: u64,
    next_utility_at: u64,
    next_grenade_at: u64,
    /// Smokes are rare: the earliest this bot may throw another one.
    next_smoke_at: u64,
    /// Active Purifier flamethrower switch state and last direction refresh.
    purifier_firing: bool,
    purifier_sent_at: u64,
    /// Killstar wind-up progress (0..=KILLSTAR_WINDUP_MS), last tick clock and cooldown pause.
    killstar_windup_ms: u64,
    killstar_updated_at: u64,
    killstar_cooling: bool,
    /// Last reported trigger and wind-up flags.
    killstar_fire_state: (bool, bool),
    /// Whether the bot last reported aiming down sights.
    aiming: bool,
    /// The running ultimate's graph instance and when the bot last asked it for a teleport target.
    ultimate_instance: Id,
    teleport_asked_at: u64,
    /// The hit camera shake playing on the view: its start, amplitude and shake.
    flinch: Option<(u64, f32, CameraShake)>,
    last_damage_at: Option<u64>,
    /// A way put off until a teammate comes along, and until when at most.
    regroup: Option<(Vec<Leg>, u64)>,
    next_regroup_at: u64,
    retreat: Option<tactics::Retreat>,
    next_retreat_at: u64,
    next_push_at: u64,
    /// Where a bot without an enemy in view looks, when it chose that, and whether it advances with its weapon up.
    watch: Option<[f32; 3]>,
    watched_at: u64,
    wary: bool,
    /// Heading swept while holding a point or standing idle without a target, and when to pick the next angle.
    scan_heading: Option<f32>,
    scan_until: u64,
    tactics: TacticCounts,
    /// Cached line-of-sight results per enemy connection: `(visible, checked_at_ms)`.
    sight_cache: std::collections::HashMap<usize, (bool, u64)>,
}

impl Brain {
    pub fn new(tier: super::Difficulty, seed: u64) -> Self {
        let mixed = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(27) ^ 0x517C_C1B7_2722_0A95;
        let mut random = Random(mixed | 1);
        let personality = Personality {
            aggression: random.unit(),
            tactical: random.unit(),
            objective_drive: random.unit(),
        };
        Self { place: None, last_record: None, tier, difficulty: tier.values(), control_mode: ControlMode::Auto, move_goal: None, force_use: None, random, sequence: 1, clock: None, locomotion: 0, weapon_sequence: 0, ammo_counter: 0,
            pellet_counter: 0, contact_tail: 0, incarnation: None, origin: None, dying_sent: false, position: [0.; 3], heading: 0., pitch: 0.,
            turn: [0.; 2], speed: 0., move_dir: [0.; 2], slide_left: 0, slide_distance: 0., slide_limit: 0., slide_cancel: false, slide_exit_pending: false, jump_step: 0, jump_offset: 0., land_pending: false,
            blitz_shield: false, weapon_ready_at: 0, next_slide_at: 0, next_jump_at: 0, path: Vec::new(), traverse: Default::default(), navigation_sequence: 0, facing: None, routed_at: 0, decided_at: 0,
            progress: ([0.; 3], 0), sprinting: false, chasing: false, flank: 0., target: None,
            moved_at: 0, hindrance: None, stuck_reported: false,
            spotted: Default::default(), cloak_pings: Default::default(), surprised: Default::default(), next_round: 0, burst_remaining: 0, burst_weapon: None,
            sniper_aim_since: None, shotgun_aim_since: None, marksman_aim_since: None, spread_blend: 0., last_round: 0,
            sprinted_at: 0, reload_started: None, reload_until: None, skill_reload_until: None, strafe: 1., strafe_until: 0, paused_until: 0, actions: Vec::new(),
            personality, role: Role::Objective, hold: None, stand: None, commands: Vec::new(), throw_sequence: 0, throw_counter: 0, equip_sequence: 0,
            throw_state: None, skill_drawn_at: None, next_melee_at: 0, swing: None, client_id_counter: 1,
            next_utility_check: 0, next_utility_at: 0, next_grenade_at: 0, next_smoke_at: 0, purifier_firing: false, purifier_sent_at: 0,
            killstar_windup_ms: 0, killstar_updated_at: 0, killstar_cooling: false, killstar_fire_state: (false, false), aiming: false,
            ultimate_instance: Id::NULL, teleport_asked_at: 0, flinch: None, last_damage_at: None,
            regroup: None, next_regroup_at: 0, retreat: None, next_retreat_at: 0, next_push_at: 0, watch: None, watched_at: 0, wary: false,
            scan_heading: None, scan_until: 0,
            tactics: TacticCounts::default(), sight_cache: std::collections::HashMap::new() }
    }

    pub fn tier(&self) -> super::Difficulty { self.tier }

    /// The bot has an enemy in view.
    pub fn threatened(&self) -> bool {
        self.target.is_some_and(|target| !target.device && target.seen_at == self.decided_at)
    }

    pub fn set_tier(&mut self, tier: super::Difficulty) {
        self.tier = tier;
        self.difficulty = tier.values();
    }

    /// A hit shakes the view as a player's camera: `shake` at `amplitude` from `now`, restarting any shake playing.
    /// The shake rides on top of the aim, so it moves what the bot shows and where its rounds go but its aim
    /// controller does not chase it.
    pub fn flinch(&mut self, now: u64, amplitude: f32, shake: CameraShake) {
        self.flinch = (amplitude > 0.).then_some((now, amplitude, shake));
    }

    pub fn damaged(&mut self, now: u64) {
        self.last_damage_at = Some(now);
        self.sniper_aim_since = None;
    }

    /// Returns a cached line-of-sight result for `enemy` while younger than `ttl_ms`, otherwise
    /// evaluates `check` and caches the result.
    pub fn cached_sight(&mut self, enemy: usize, now: u64, ttl_ms: u64, check: impl FnOnce() -> bool) -> bool {
        if let Some(&(visible, checked_at)) = self.sight_cache.get(&enemy)
            && now >= checked_at && now - checked_at < ttl_ms
        {
            return visible;
        }
        let visible = check();
        self.sight_cache.insert(enemy, (visible, now));
        visible
    }

    pub fn clear_sight_cache(&mut self) {
        self.sight_cache.clear();
    }

    #[cfg(test)]
    pub fn flinch_state(&self) -> Option<(u64, f32, CameraShake)> { self.flinch }

    /// The heading and pitch the bot looks along at `clock`: its aim plus any hit shake.
    fn view(&self, clock: u64) -> [f32; 2] {
        let [pitch, yaw] = self.flinch.filter(|&(at, _, _)| clock >= at)
            .map_or([0.; 2], |(at, amplitude, shake)| shake.offset(clock - at).map(|angle| angle * amplitude));
        [(self.heading + yaw + PI).rem_euclid(TAU) - PI, (self.pitch + pitch).clamp(-1.4, 1.4)]
    }

    fn push_locomotion(&mut self, kind: i32) {
        self.locomotion += 1;
        self.actions.push(Action::Locomotion { sequence: self.locomotion, kind });
    }

    /// A random index below `count`, for the bot's choices of kit.
    pub fn pick(&mut self, count: usize) -> usize { self.random.below(count) }

    /// The clip and reserve of a reload started since the last call.
    pub fn take_reload_started(&mut self) -> Option<(i32, i32)> { self.reload_started.take() }

    /// Out-of-band `AGENT_STREAM` commands (skill starts, Purifier fire switches, Hijack) generated since the last call.
    pub fn take_commands(&mut self) -> Vec<BotCommand> { std::mem::take(&mut self.commands) }

    pub fn peek_commands(&self) -> &[BotCommand] { &self.commands }

    pub fn mantles(&self) -> u32 { self.navigation_sequence / 2 }

    pub fn heading(&self) -> f32 { self.heading }

    pub fn target_conn(&self) -> Option<usize> { self.target.map(|t| t.conn) }

    pub fn set_control_mode(&mut self, mode: ControlMode) {
        self.control_mode = mode;
        match mode {
            ControlMode::Auto => {
                self.move_goal = None;
                self.force_use = None;
            }
            ControlMode::Hold => {
                self.move_goal = None;
                self.path.clear();
                self.sprinting = false;
            }
            ControlMode::Passive => {
                self.move_goal = None;
                self.path.clear();
                self.target = None;
                self.sprinting = false;
            }
            ControlMode::Combat => {}
        }
    }

    fn hinder(&mut self, kind: &'static str, towards: [f32; 3]) {
        let count = self.hindrance.map_or(0, |hindrance| hindrance.count) + 1;
        self.hindrance = Some(Hindrance { kind, towards, count });
    }

    /// The bot's current stop, once per stop, when it has been held up for `STUCK_REPORT_MS`.
    pub fn take_stuck(&mut self, now: u64) -> Option<Stuck> {
        let hindrance = self.hindrance.filter(|_| !self.stuck_reported && now >= self.moved_at + STUCK_REPORT_MS)?;
        self.stuck_reported = true;
        Some(Stuck { position: self.position, role: format!("{:?}", self.role).to_lowercase(), hindrance })
    }

    pub fn set_move_goal(&mut self, goal: [f32; 3]) {
        self.move_goal = Some(goal);
        self.path.clear();
        self.routed_at = 0;
    }

    pub fn force_use(&mut self, kind: ForceUse) {
        self.force_use = Some(kind);
        self.next_utility_check = 0;
        self.next_utility_at = 0;
        self.next_grenade_at = 0;
    }

    pub fn debug_state(&self) -> serde_json::Value {
        serde_json::json!({
            "difficulty": format!("{:?}", self.tier).to_lowercase(),
            "mode": format!("{:?}", self.control_mode).to_lowercase(),
            "position": self.position,
            "heading": self.heading,
            "speed": self.speed,
            "aiming": self.aiming,
            "sliding": self.slide_left > 0,
            "jumping": self.jump_step > 0,
            "mantling": !self.traverse.is_empty(),
            "mantles": self.mantles(),
            "target": self.target.map(|t| t.conn),
            "moveGoal": self.move_goal,
            "forceUse": self.force_use.map(|u| format!("{u:?}").to_lowercase()),
            "role": format!("{:?}", self.role).to_lowercase(),
            "waiting": self.regroup.is_some(),
            "retreating": self.retreat.is_some(),
            "wary": self.wary,
            "holding": self.hold.is_some(),
            "way": self.path.last().map(Leg::end),
            "hindrance": self.hindrance.as_ref().map(|hindrance| hindrance.kind),
        })
    }

    /// Allocates a fresh client-namespace ID that never collides with the server's `LOCAL_PLAYER.high` namespace.
    fn fresh_client_id(&mut self, conn: usize) -> Id {
        let low = self.client_id_counter;
        self.client_id_counter = self.client_id_counter.wrapping_add(1).max(1);
        Id { low, high: 0xB070_0000_0000_0000 | (conn as u64 & 0xFFFF_FFFF) }
    }

    /// Whether the server placed the soldier at `origin` without the bot seeing it: the match's first placement is
    /// asked for and acknowledged within one input. Reports from anywhere else would be stale to the server for ever.
    pub fn missed_placement(&self, origin: [f32; 3]) -> bool {
        self.origin.is_some_and(|known| known != origin)
    }

    /// The records since the previous call. A dead bot sends its dying action once and then nothing.
    pub fn think(&mut self, me: &Me, world: &World, roam: &mut Roam) -> Vec<Record> {
        roam.side = me.team;
        roam.known.caution = self.habits().caution;
        self.origin = Some(me.origin);
        if self.incarnation != Some(me.incarnation) {
            (self.moved_at, self.hindrance, self.stuck_reported) = (me.now, None, false);
            roam.claims.remove(&me.conn);
            roam.approaches.remove(&me.conn);
            self.incarnation = Some(me.incarnation);
            self.position = me.spawn.position;
            self.heading = me.spawn.angle;
            self.pitch = 0.;
            self.turn = [0.; 2];
            self.speed = 0.;
            self.move_dir = [0.; 2];
            self.slide_left = 0;
            self.slide_distance = 0.;
            self.slide_limit = 0.;
            self.slide_cancel = false;
            self.slide_exit_pending = false;
            self.jump_step = 0;
            self.jump_offset = 0.;
            self.land_pending = false;
            self.next_slide_at = me.now + 1500;
            self.next_jump_at = me.now + 1000;
            self.path.clear();
            self.traverse.clear();
            self.facing = None;
            self.target = None;
            self.spotted.clear();
            self.cloak_pings.clear();
            self.surprised.clear();
            self.dying_sent = false;
            self.reload_until = None;
            self.burst_remaining = 0;
            self.burst_weapon = None;
            self.sniper_aim_since = None;
            self.shotgun_aim_since = None;
            self.marksman_aim_since = None;
            self.throw_state = None;
            if self.swing.take().is_some() { self.commands.push(BotCommand::MeleeSwing(false)); }
            self.skill_drawn_at = None;
            self.blitz_shield = false;
            self.weapon_ready_at = 0;
            self.purifier_firing = false;
            self.purifier_sent_at = 0;
            self.killstar_windup_ms = 0;
            self.killstar_updated_at = 0;
            self.killstar_cooling = false;
            self.killstar_fire_state = (false, false);
            // A respawn clears the server's aiming flag too.
            self.aiming = false;
            self.flinch = None;
            self.last_damage_at = None;
            self.next_utility_at = me.now + 2000 + self.random.below(2000) as u64;
            self.progress = (self.position, me.now);
            self.hold = None;
            self.stand = None;
            self.reset_tactics();
            self.role = match me.team {
                Some(team) => {
                    let leaning = self.role_leaning();
                    roam.assign_role(me.conn, team, leaning)
                }
                None => Role::Objective,
            };
        } else if me.teleported {
            // Sync brain position immediately when an ability (such as Ultra008) teleports the bot mid-life.
            if self.slide_left > 0 {
                self.push_locomotion(SLIDE_END);
                self.slide_exit_pending = true;
            }
            self.position = me.spawn.position;
            self.heading = me.spawn.angle;
            self.speed = 0.;
            self.move_dir = [0.; 2];
            self.slide_left = 0;
            self.slide_distance = 0.;
            self.slide_limit = 0.;
            self.slide_cancel = false;
            self.jump_step = 0;
            self.jump_offset = 0.;
            self.path.clear();
            self.traverse.clear();
            self.facing = None;
            self.progress = (self.position, me.now);
        }
        if !me.alive {
            roam.claims.remove(&me.conn);
            roam.approaches.remove(&me.conn);
            roam.lanes.remove(&me.conn);
            self.purifier_firing = false;
            self.killstar_windup_ms = 0;
            self.set_killstar_firing(false);
            self.killstar_cooling = false;
            if self.dying_sent || !me.active { return Vec::new(); }
            self.dying_sent = true;
            self.report_killer(me, world, roam);
            self.reset_tactics();
            self.target = None;
            self.locomotion += 1;
            self.actions.push(Action::Locomotion { sequence: self.locomotion, kind: DYING });
            if let Some(weapon) = &me.weapon { self.drop_weapon(me, weapon.item, weapon.item_type); }
            let clock = self.clock.map_or(me.now, |clock| me.now.max(clock + 1));
            return vec![self.record(clock, me.origin, [0.; 2], STANDING)];
        }
        let start = self.clock.unwrap_or(me.now.saturating_sub(RECORD_MS));
        if !me.active {
            // Until the match starts the soldier stands at its spawn; its records carry the spawn transitions.
            let clock = me.now.max(start + 1);
            return vec![self.record(clock, me.origin, [0.; 2], STANDING)];
        }
        let restoring_weapon = if me.kit.holsters_primary {
            let drawn_at = *self.skill_drawn_at.get_or_insert(me.now);
            me.kit.stow_idle_skill && me.now >= drawn_at + 12_000
        } else {
            self.skill_drawn_at.take().is_some()
        };
        if restoring_weapon && let Some(weapon) = &me.weapon {
            self.skill_drawn_at = None;
            self.equip(weapon.item);
        }
        let was_throwing = self.throw_state.is_some();
        if self.blitz_shield != me.kit.blitz_shield {
            if self.blitz_shield {
                // Blitz Shield's authored holster time is 600 ms (`player_weapon_skill008_weapon.mweapon`),
                // plus the primary weapon's draw time (~500 ms): wait before aiming or firing.
                const BLITZ_SHIELD_STOW_MS: u64 = 1_100;
                self.weapon_ready_at = self.weapon_ready_at.max(me.now + BLITZ_SHIELD_STOW_MS);
            }
            self.blitz_shield = me.kit.blitz_shield;
            self.path.clear();
        }
        self.advance_throw(me, world);
        self.decide(me, world, roam);
        let throwing = was_throwing || self.throw_state.is_some();
        // Rounds and reloads of this call change the clip before the server applies them.
        let mut weapon = me.weapon.clone();
        let mut records = Vec::new();
        let watch = roam.objectives.first().map(|o| o.spot).or(self.hold.map(|(_, _, watch)| watch));
        // Each record covers RECORD_MS: the time a tick leaves over waits for the next one, so a bot moves as far
        // as its clock advances and observers need not correct it.
        let start = start.max(me.now.saturating_sub(MAX_RECORDS * RECORD_MS));
        for step in 1..=me.now.saturating_sub(start) / RECORD_MS {
            let clock = start + step * RECORD_MS;
            let dt = RECORD_MS as f32 / 1000.;
            self.aim(dt, clock, watch);
            let before = self.position;
            let shoot_sprint_delay = weapon.as_ref().map_or(0, |weapon| hip_fire(weapon).shoot_sprint_delay_ms);
            let holding_sniper = weapon.as_ref().is_some_and(|weapon| is_sniper(weapon.combat));
            let holding_shotgun = weapon.as_ref().is_some_and(|weapon| weapon.combat.bullets_per_round > 1);
            let was_traversing = !self.traverse.is_empty();
            let (stick, state) = self.walk(dt, clock, shoot_sprint_delay, world, me.kit.speed_scale,
                !throwing && !me.kit.blocks_fire && me.kit.speed_scale == 1., holding_sniper, holding_shotgun);
            if state == SPRINTING { self.sprinted_at = clock; }
            let speed = flat_length(sub(self.position, before)) / dt;
            // A soldier mantling or dropping holds its weapon down, as clients do.
            let traversing = was_traversing || !self.traverse.is_empty();
            let can_use_weapon = !throwing && !traversing && !restoring_weapon && clock >= self.weapon_ready_at
                && (!me.kit.blocks_fire || self.reload_until.is_some())
                && (me.kit.flash_shield.is_none() || self.aiming);
            let target_visible = self.target.is_some_and(|t| t.seen_at == self.decided_at);
            let target_range = self.target.map_or(0., |t| distance(above(self.position, EYE_HEIGHT), t.position));
            // Track sniper & shotgun ADS stance so they slow down, scope/ADS in before firing, and show ADS to observers.
            let sniper_ads_ready = holding_sniper && can_use_weapon && self.reload_until.is_none()
                && self.last_damage_at.is_none_or(|hit_at| clock >= hit_at + SNIPER_DAMAGE_RECOVERY_MS)
                && target_visible && state != SPRINTING && self.jump_step == 0 && self.slide_left == 0
                && speed <= SNIPER_ADS_SPEED + 0.4;
            if sniper_ads_ready {
                self.sniper_aim_since.get_or_insert(clock);
            } else {
                self.sniper_aim_since = None;
            }
            let shotgun_ads_ready = holding_shotgun && can_use_weapon && self.reload_until.is_none()
                && target_visible && target_range > 4.5 && state != SPRINTING && self.jump_step == 0 && self.slide_left == 0
                && speed <= SHOTGUN_ADS_SPEED + 0.4;
            let holding_marksman = weapon.as_ref().is_some_and(|weapon| is_marksman(weapon.item_type));
            let marksman_ads_ready = holding_marksman && can_use_weapon && self.reload_until.is_none()
                && target_visible && target_range > MARKSMAN_HIP_RANGE && state != SPRINTING && self.jump_step == 0
                && self.slide_left == 0 && speed <= STRAFE_SPEED + 0.5;
            if marksman_ads_ready {
                self.marksman_aim_since.get_or_insert(clock);
            } else {
                self.marksman_aim_since = None;
            }
            if shotgun_ads_ready {
                self.shotgun_aim_since.get_or_insert(clock);
            } else {
                self.shotgun_aim_since = None;
            }
            if me.kit.flash_shield.is_none() {
                let sonar_ads = me.kit.sonar_active && target_visible && !traversing && !throwing && self.slide_left == 0;
                // A bot that closes in runs and fires from the hip; one that holds its distance aims and slows down.
                let normal_ads = !holding_sniper && !holding_shotgun && !holding_marksman && can_use_weapon && self.reload_until.is_none()
                    && target_visible && target_range > 3.5 && !self.chasing && state != SPRINTING && self.slide_left == 0 && self.jump_step == 0;
                let want_aim = sniper_ads_ready || shotgun_ads_ready || marksman_ads_ready || sonar_ads || normal_ads;
                if want_aim != self.aiming {
                    self.set_aim(want_aim);
                }
            }
            if can_use_weapon && let Some(weapon) = &mut weapon {
                self.handle_weapon(weapon, clock, dt, speed, world);
            }
            records.push(self.record(clock, me.origin, stick, state));
        }
        records
    }

    /// How much this bot leans to each role of `ROLE_SHARES`: its personality and a little chance, so roles rotate.
    fn role_leaning(&mut self) -> [f32; 4] {
        let p = self.personality;
        let fit = [p.objective_drive, 1. - p.aggression, p.aggression, p.aggression * (1. - p.objective_drive)];
        fit.map(|fit| 0.3 * fit + 0.4 * self.random.unit())
    }

    fn record(&mut self, clock: u64, origin: [f32; 3], stick: [f32; 2], state: u8) -> Record {
        self.clock = Some(clock);
        let sequence = self.sequence;
        self.sequence += 1;
        let [side, forward] = stick;
        let scale = |direction: f32, magnitude: f32| (direction * magnitude).round() as i16;
        let length = side.hypot(forward);
        let magnitude = if length < 1e-3 { 0. } else {
            // Clients report a smaller magnitude strafing than running forward.
            STICK_SIDE + (STICK_FORWARD - STICK_SIDE) * (forward / length).abs()
        };
        let (side, forward) = if length < 1e-3 { (0., 0.) } else { (side / length, forward / length) };
        let offset = std::array::from_fn(|axis| self.position[axis] - origin[axis]);
        let [heading, pitch] = self.view(clock);
        Record { sequence, clock, stick: [scale(side, magnitude), scale(forward, magnitude), scale(side, 32767.), scale(forward, 32767.)],
            heading, pitch: (pitch / PI * 32767.).round().clamp(-32767., 32767.) as i16, offset, state,
            actions: std::mem::take(&mut self.actions) }
    }

    /// Picks or keeps a target, reloads when idle and plans where to go.
    fn decide(&mut self, me: &Me, world: &World, roam: &mut Roam) {
        let now = me.now;
        self.decided_at = now;
        if self.control_mode == ControlMode::Passive {
            self.target = None;
            self.reset_tactics();
            roam.decay();
            if self.force_use.is_some() {
                self.use_utility(me, world, roam);
            }
            self.plan_route(me, world, roam);
            return;
        }
        let (position, heading) = (self.position, self.heading);
        let eye = above(position, EYE_HEIGHT);
        // Cloak shimmer perception by skill tier:
        // Weak bots cannot see cloaked enemies at all; Medium and Strong bots only receive delayed
        // periodic position pings when looking directly at the shimmer within close/mid range.
        let cloak_spec: Option<(f32, f32, u64, u64, u64)> = match self.tier {
            super::Difficulty::Weak => None,
            super::Difficulty::Medium => Some((14., 0., 1100, 1200, 1600)),
            super::Difficulty::Strong => Some((22., 4.0, 650, 850, 1800)),
        };
        let in_cloak_vision = |soldier: &Soldier| -> bool {
            let Some((max_range, bump_range, _, _, _)) = cloak_spec else { return false };
            if !soldier.alive || !soldier.in_sight || soldier.entity.is_none() { return false; }
            let to = sub(soldier.position, position);
            let dist = flat_length(to);
            dist <= max_range && (dist <= bump_range || angle_between(heading, to[0].atan2(to[2])).abs() <= HALF_VISION_CONE)
        };
        if let Some((_, _, initial_ms, interval_ms, memory_ms)) = cloak_spec {
            for soldier in world.enemies {
                if !soldier.cloaked {
                    self.cloak_pings.remove(&soldier.conn);
                    continue;
                }
                if in_cloak_vision(soldier) {
                    let entry = match self.cloak_pings.get_mut(&soldier.conn) {
                        Some(entry) if now.saturating_sub(entry.last_seen) <= 300 => {
                            entry.last_seen = now;
                            entry
                        }
                        _ => self.cloak_pings.entry(soldier.conn).insert_entry(CloakPing {
                            since: now, last_seen: now, ping_at: 0, position: soldier.position,
                        }).into_mut(),
                    };
                    if now >= entry.since + initial_ms && (entry.ping_at == 0 || now >= entry.ping_at + interval_ms) {
                        entry.ping_at = now;
                        entry.position = soldier.position;
                    }
                }
            }
            self.cloak_pings.retain(|_, entry| now.saturating_sub(entry.last_seen) <= memory_ms);
        } else {
            self.cloak_pings.clear();
        }
        let in_vision = |soldier: &Soldier| {
            if soldier.cloaked { return false; }
            let to = sub(soldier.position, position);
            let dist = flat_length(to);
            soldier.alive && soldier.in_sight && soldier.entity.is_some() && dist <= SIGHT_RANGE
                && (dist <= HEARING_RANGE || angle_between(heading, to[0].atan2(to[2])).abs() <= HALF_VISION_CONE)
        };
        // Update per-enemy perception timers: continuous sight accumulates toward perception_delay;
        // losing sight briefly uses the shorter reacquire_delay.
        for soldier in world.enemies {
            if soldier.cloaked {
                self.spotted.remove(&soldier.conn);
                continue;
            }
            if in_vision(soldier) {
                match self.spotted.get_mut(&soldier.conn) {
                    Some(entry) if now.saturating_sub(entry.last) <= 250 => {
                        entry.last = now;
                    }
                    Some(entry) if now.saturating_sub(entry.last) <= TARGET_MEMORY_MS => {
                        *entry = Spotted { since: now, last: now, reacquire: true };
                    }
                    _ => {
                        self.spotted.insert(soldier.conn, Spotted { since: now, last: now, reacquire: false });
                    }
                }
            }
        }
        self.spotted.retain(|_, entry| now.saturating_sub(entry.last) <= TARGET_MEMORY_MS);
        let diff = self.difficulty;
        const CLOAK_PING_WINDOW_MS: u64 = 450;
        let noticed = |soldier: &Soldier| {
            if soldier.cloaked {
                return self.cloak_pings.get(&soldier.conn)
                    .is_some_and(|p| p.ping_at > 0 && now < p.ping_at + CLOAK_PING_WINDOW_MS);
            }
            if !in_vision(soldier) { return false; }
            let Some(&entry) = self.spotted.get(&soldier.conn) else { return false };
            let delay_s = if entry.reacquire {
                diff.reacquire_delay
            } else {
                let to = sub(soldier.position, position);
                let dist = flat_length(to);
                let angle_frac = (angle_between(heading, to[0].atan2(to[2])).abs() / HALF_VISION_CONE).clamp(0., 1.);
                let range_frac = ((dist - 8.) / (SIGHT_RANGE - 8.)).clamp(0., 1.);
                let edge = 1. + (diff.periphery_multiplier.max(1.) - 1.) * angle_frac.max(range_frac * 0.7);
                diff.perception_delay * edge
            };
            now >= entry.since + (delay_s.max(0.) * 1000.) as u64
        };
        // Track surprise reaction when shot by an enemy not yet noticed.
        for &conn in &me.attackers {
            self.surprised.entry(conn).or_insert(now);
        }
        self.surprised.retain(|conn, _| me.attackers.contains(conn));
        let surprise_ms = (diff.surprise_reaction.max(0.) * 1000.) as u64;
        let attacker = me.attackers.iter().find_map(|&conn| {
            let soldier = world.enemies.iter()
                .find(|soldier| soldier.conn == conn && soldier.alive && soldier.in_sight && soldier.entity.is_some() && !soldier.cloaked)?;
            let ready = noticed(soldier)
                || self.target.is_some_and(|t| t.conn == conn)
                || self.surprised.get(&conn).is_some_and(|&at| now >= at + surprise_ms);
            ready.then_some(soldier)
        });
        if let Some(target) = self.target.filter(|target| target.device) {
            // A device target holds while it can still be shot and seen; any noticed soldier takes over below.
            let device = me.hostile_devices.iter().filter_map(|device| device.aim)
                .find(|&aim| distance(aim, target.position) < 1.5 && self.device_in_sight(eye, aim, world));
            self.target = device.map(|aim| {
                let elapsed = now.saturating_sub(target.seen_at).max(1) as f32 / 1000.;
                let velocity = std::array::from_fn(|axis| (aim[axis] - target.position[axis]) / elapsed);
                Target { position: aim, velocity, seen_at: now, ..target }
            });
        } else if let Some(target) = &mut self.target {
            let reacquire_ms = ((diff.reacquire_delay + diff.shoot_reaction) * 1000.) as u64;
            match world.enemies.iter().find(|soldier| soldier.conn == target.conn) {
                Some(soldier) if soldier.alive && soldier.cloaked => {
                    if let (Some((_, _, _, _, memory_ms)), Some(&ping)) = (cloak_spec, self.cloak_pings.get(&soldier.conn))
                        && ping.ping_at > 0 && now < ping.ping_at + memory_ms
                    {
                        if ping.ping_at == now {
                            target.position = ping.position;
                            target.velocity = [0.; 3];
                            target.crouched = soldier.crouched;
                            target.seen_at = now;
                        } else if now >= ping.ping_at + CLOAK_PING_WINDOW_MS {
                            target.shooting = false;
                        }
                    } else {
                        self.target = None;
                    }
                }
                Some(soldier) if soldier.alive && soldier.in_sight && soldier.entity.is_some() => {
                    if now > target.seen_at + REACQUIRE_GAP_MS {
                        target.in_view_since = now;
                        target.ready_at = target.ready_at.max(now + reacquire_ms);
                    }
                    let elapsed = now.saturating_sub(target.seen_at).max(1) as f32 / 1000.;
                    let velocity = std::array::from_fn(|axis| (soldier.position[axis] - target.position[axis]) / elapsed);
                    target.velocity = velocity;
                    target.position = soldier.position;
                    target.crouched = soldier.crouched;
                    target.seen_at = now;
                }
                Some(soldier) if soldier.alive && now < target.seen_at + TARGET_MEMORY_MS => { target.shooting = false; }
                _ => self.target = None,
            }
        }
        let current_visible = self.target.is_some_and(|target| target.seen_at == now && !target.device);
        if current_visible { self.sprinting = false; }
        // Bots shoot hostile equipment primarily when it is actively hurting or pursuing them;
        // Weak bots only react to close threats, Medium bots ignore passive equipment, and Strong bots
        // only shoot unthreatening equipment when it is close and directly in front of them.
        let device = me.hostile_devices.iter().filter_map(|device| {
            let aim = device.aim?;
            let to = sub(aim, position);
            let dist = distance(eye, aim);
            let angle = angle_between(heading, to[0].atan2(to[2])).abs();
            let eligible = if device.threatening {
                match self.tier {
                    super::Difficulty::Weak => dist <= 10. && (dist <= 5. || angle <= HALF_VISION_CONE),
                    super::Difficulty::Medium | super::Difficulty::Strong =>
                        dist <= DEVICE_SIGHT_RANGE && (dist <= DEVICE_NOTICE_RANGE || angle <= HALF_VISION_CONE),
                }
            } else {
                self.tier == super::Difficulty::Strong && dist <= 8. && angle <= 35_f32.to_radians()
            };
            (eligible && self.device_in_sight(eye, aim, world)).then_some((aim, device.threatening))
        }).min_by(|a, b| distance(eye, a.0).total_cmp(&distance(eye, b.0)));
        // Medium/Strong bots shoot a threatening device that is clearly the nearer threat than the soldier they would fight.
        let device_first = |soldier: &Soldier| device.is_some_and(|(aim, threatening)| {
            let dist = distance(eye, aim);
            threatening && self.tier != super::Difficulty::Weak && dist < distance(eye, soldier.position) * DEVICE_PREFERENCE
                && (dist <= DEVICE_CLOSE_THREAT || !me.attackers.is_empty())
        });
        let engage_soldier = |soldier: Soldier, pings: &std::collections::HashMap<usize, CloakPing>| -> Soldier {
            if soldier.cloaked && let Some(ping) = pings.get(&soldier.conn) {
                Soldier { position: ping.position, ..soldier }
            } else {
                soldier
            }
        };
        if !current_visible {
            let nearest = world.enemies.iter().filter(|soldier| noticed(soldier)).copied()
                .min_by(|a, b| distance(eye, a.position).total_cmp(&distance(eye, b.position)));
            match (attacker.copied().or(nearest), device) {
                (Some(soldier), _) if !device_first(&soldier) => {
                    let s = engage_soldier(soldier, &self.cloak_pings);
                    self.engage(s, me);
                }
                (_, Some((aim, _))) if self.target.is_none() => self.engage_device(aim, now),
                _ => {}
            }
        } else if self.tier != super::Difficulty::Weak && let Some(current) = self.target {
            // Medium/Strong bots switch to a much closer immediate threat or visible attacker.
            let current_dist = distance(eye, current.position);
            let urgent_attacker = attacker.copied().filter(|s| s.conn != current.conn && distance(eye, s.position) < current_dist * 0.75);
            let close_threat = world.enemies.iter().filter(|s| s.conn != current.conn && noticed(s)).copied()
                .min_by(|a, b| distance(eye, a.position).total_cmp(&distance(eye, b.position)))
                .filter(|s| {
                    let d = distance(eye, s.position);
                    d < 12. && d < current_dist * 0.55
                });
            let fought = world.enemies.iter().find(|soldier| soldier.conn == current.conn).copied();
            if let Some(soldier) = urgent_attacker.or(close_threat) {
                let s = engage_soldier(soldier, &self.cloak_pings);
                self.engage(s, me);
            } else if let Some((aim, _)) = device.filter(|_| fought.is_some_and(|soldier| device_first(&soldier))) {
                self.engage_device(aim, now);
            }
        }
        roam.decay();
        self.report_target(me, world, roam);
        let recovering = self.retreat.is_some() && self.target.is_some_and(|target| target.seen_at != now);
        if (self.target.is_none() || recovering) && !me.kit.blocks_fire && self.throw_state.is_none()
            && self.reload_until.is_none() && let Some(weapon) = &me.weapon
            && weapon.clip < weapon.capacity / 2 && weapon.reserve > 0 {
            self.reload_until = Some(now + reload_duration_ms(weapon));
            self.reload_started = Some((weapon.clip, weapon.reserve));
            self.burst_remaining = 0;
        }
        self.use_utility(me, world, roam);
        self.plan_route(me, world, roam);
        self.look_out(me, world, roam);
        self.update_idle_scan(me.now, world, roam);
    }

    /// When standing on an objective or holding a spot without a visible enemy or corner to watch,
    /// periodically sweeps open sightlines around the bot instead of staring statically at one direction.
    fn update_idle_scan(&mut self, now: u64, world: &World, roam: &Roam) {
        let on_point_or_hold = !roam.objectives.is_empty() || self.hold.is_some() || self.stand.is_some();
        let idle = self.control_mode == ControlMode::Auto
            && on_point_or_hold
            && self.target.is_none()
            && self.watch.is_none()
            && self.facing.is_none()
            && self.traverse.is_empty()
            && self.path.is_empty();
        if !idle {
            self.scan_heading = None;
            return;
        }
        if self.scan_heading.is_some() && now < self.scan_until {
            return;
        }
        let eye = above(self.position, EYE_HEIGHT);
        let current = self.scan_heading.unwrap_or(self.heading);
        // Probe 8 compass directions so the bot looks down open lanes/approaches instead of staring at walls.
        let mut best: Option<(f32, f32)> = None;
        for step in 0..8 {
            let base = step as f32 * (TAU / 8.);
            let angle = (base + (self.random.unit() * 2. - 1.) * 0.22 + PI).rem_euclid(TAU) - PI;
            let open = if let Some(collision) = world.collision {
                let far = [eye[0] + angle.sin() * 18., eye[1], eye[2] + angle.cos() * 18.];
                collision.obstacle(eye, far).map_or(18., |hit| distance(eye, hit))
            } else {
                18.
            };
            // Prefer open sightlines and turning away from the exact angle we were just holding.
            let turn = angle_between(current, angle).abs();
            let variety = if (0.55..=2.6).contains(&turn) { 4.5 } else { 0. };
            let score = open + variety + self.random.unit() * 4.0;
            if best.is_none_or(|(best_score, _)| score > best_score) {
                best = Some((score, angle));
            }
        }
        self.scan_heading = best.map(|(_, angle)| angle);
        self.scan_until = now + 1200 + self.random.below(1300) as u64;
    }

    fn engage(&mut self, soldier: Soldier, me: &Me) {
        self.sprinting = false;
        self.sniper_aim_since = None;
        let now = me.now;
        let difficulty = self.difficulty;
        let range = distance(self.position, soldier.position);
        let head_chance = match self.tier {
            super::Difficulty::Weak => difficulty.head_aim.min(0.02),
            super::Difficulty::Medium => difficulty.head_aim.min(0.05),
            super::Difficulty::Strong => difficulty.head_aim.min(0.09),
        };
        let marksman = me.weapon.as_ref().is_some_and(|weapon| is_marksman(weapon.item_type));
        let shotgun = me.weapon.as_ref().is_some_and(|weapon| weapon.combat.bullets_per_round > 1);
        let head_chance = if marksman { head_chance * 0.25 } else if shotgun { 0.0 } else { head_chance };
        let aim_height = if range >= difficulty.min_range_for_headshot && self.random.chance(head_chance) {
            HEAD_HEIGHT
        } else if marksman || shotgun {
            0.95
        } else {
            CHEST_HEIGHT
        };
        let delay = self.reaction();
        self.flank = (self.random.unit() * 2. - 1.) * FLANK_ANGLE;
        self.target = Some(Target { conn: soldier.conn, since: now, seen_at: now, in_view_since: now, position: soldier.position,
            crouched: soldier.crouched, velocity: [0.; 3],
            error: [0.; 2], error_until: now, aim_height, shooting: false, ready_at: now + (delay * 1000.) as u64, device: false });
        self.path.clear();
        self.routed_at = 0;
    }

    /// Seconds from engaging to the first round: the profile's reaction and a hesitation that cautious bots draw out.
    fn reaction(&mut self) -> f32 {
        let hesitation = self.difficulty.shoot_hesitation * (1.5 - self.personality.aggression);
        self.difficulty.shoot_reaction + hesitation * self.random.unit()
    }

    /// Starts shooting a hostile device whose hitbox centre is `aim`, after the profile's reaction.
    fn engage_device(&mut self, aim: [f32; 3], now: u64) {
        let delay = self.reaction();
        self.sprinting = false;
        self.target = Some(Target { conn: usize::MAX, since: now, seen_at: now, in_view_since: now, position: aim, crouched: false, velocity: [0.; 3],
            error: [0.; 2], error_until: now, aim_height: 0., shooting: false, ready_at: now + (delay * 1000.) as u64, device: true });
        self.path.clear();
        self.routed_at = 0;
    }

    /// Map collision and smoke leave a clear line from the eye to a device's hitbox centre.
    fn device_in_sight(&self, eye: [f32; 3], aim: [f32; 3], world: &World) -> bool {
        world.collision.is_none_or(|c| !c.blocked(eye, aim, Query::Sight) && !c.blocked(eye, aim, Query::Shot))
    }

    /// Where the bot's aim should rest, with a short lead for the target's movement.
    fn aim_point(&self, target: &Target) -> [f32; 3] {
        if target.device { return target.position; }
        let range = distance(self.position, target.position);
        // Scale lead down to zero at close range so bots do not instantaneously pre-track strafe reversals.
        let lead = self.difficulty.anticipation.clamp(0., 0.14) * ((range - 4.) / 12.).clamp(0., 1.0);
        let height = target.aim_height * body_scale(target.crouched);
        std::array::from_fn(|axis| target.position[axis] + target.velocity[axis] * lead + if axis == 1 { height } else { 0. })
    }

    /// Turns the view with the profile's spring and damper towards the target plus its aim error,
    /// towards where the bot walks, or towards the primary objective when holding a nearby angle.
    fn aim(&mut self, dt: f32, now: u64, watch: Option<[f32; 3]>) {
        let difficulty = self.difficulty;
        let sprinting = self.sprinting && !self.wary;
        let desired = match self.target {
            // A mantling soldier faces the wall it climbs.
            _ if self.facing.is_some() => [self.facing.unwrap(), 0.],
            // A sprinting bot looks where it runs.
            Some(mut target) if !sprinting && (self.watch.is_none() || target.device || target.seen_at == self.decided_at) => {
                if now >= target.error_until {
                    let progress = (now.saturating_sub(target.since) as f32 / 1000. / difficulty.max_aim_time.max(0.01)).min(1.);
                    let moving_device = target.device && dot(target.velocity, target.velocity) > 1.0;
                    let extra_deg = if moving_device {
                        match self.tier {
                            super::Difficulty::Weak => 4.5,
                            super::Difficulty::Medium => 3.0,
                            super::Difficulty::Strong => 1.8,
                        }
                    } else { 0. };
                    let range = distance(self.position, target.position);
                    // Scale angular aim error gently down past 15 m so bots can contest mid/long-range fights,
                    // while adding realistic tracking slip at close range and against fast lateral movement. A bot's own
                    // sideways movement drags its aim behind by a moment, too.
                    let range_scale = if range > 15. { (15. / range).powf(0.45).max(0.55) } else { 1.0 };
                    let close_slip_deg = if !target.device {
                        let close_factor = 1. - (range / 12.).clamp(0., 1.);
                        let to = sub(target.position, self.position);
                        let flat = flat_length(to).max(1.5);
                        let angular_deg_s = |x: f32, z: f32| ((x * (-to[2] / flat) + z * (to[0] / flat)).abs() / flat).to_degrees();
                        let (base_close, motion_mult, max_slip, own_lag) = match self.tier {
                            super::Difficulty::Weak => (2.4, 0.13, 7.0, 0.20),
                            super::Difficulty::Medium => (1.7, 0.095, 5.2, 0.18),
                            super::Difficulty::Strong => (1.1, 0.065, 3.8, 0.16),
                        };
                        let own = angular_deg_s(self.move_dir[0] * self.speed, self.move_dir[1] * self.speed) * own_lag * (1. - ((range - 9.) / 9.).clamp(0., 1.));
                        (close_factor * base_close + angular_deg_s(target.velocity[0], target.velocity[2]) * motion_mult).min(max_slip) + own
                    } else { 0. };
                    for axis in 0..2 {
                        let base = (difficulty.worst_aim[axis] + (difficulty.best_aim[axis] - difficulty.worst_aim[axis]) * progress) * range_scale;
                        let axis_slip = if axis == 0 { close_slip_deg } else { close_slip_deg * 0.55 };
                        let bound = (base + extra_deg + axis_slip).to_radians();
                        target.error[axis] = (self.random.unit() * 2. - 1.) * bound;
                    }
                    target.error_until = now + (difficulty.imperfect_target_duration * 1000.) as u64;
                    self.target = Some(target);
                }
                let [heading, pitch] = angles(above(self.position, EYE_HEIGHT), self.aim_point(&target));
                [heading + target.error[0], pitch + target.error[1]]
            }
            _ if self.traverse.is_empty() && self.watch.is_some() => angles(above(self.position, EYE_HEIGHT), self.watch.unwrap()),
            _ => {
                let next = self.traverse.back().map(|&(at, _)| at)
                    .or_else(|| self.path.first().map(Leg::end))
                    .or_else(|| watch.filter(|&spot| flat_length(sub(spot, self.position)) > OBJECTIVE_HOLD_RADIUS));
                let heading = next.map(|next| sub(next, self.position))
                    .filter(|to| flat_length(*to) > 0.2)
                    .map_or_else(|| self.scan_heading.unwrap_or(self.heading), |to| to[0].atan2(to[2]));
                [heading, 0.]
            }
        };
        let turn_speed = difficulty.max_aim_angular_velocity;
        let limit = if self.sniper_aim_since.is_some() {
            turn_speed.min(SNIPER_MAX_TURN_DEG_PER_SEC)
        } else {
            turn_speed
        }.to_radians();
        let errors = [angle_between(self.heading, desired[0]), desired[1] - self.pitch];
        for (axis, error) in errors.into_iter().enumerate() {
            let acceleration = difficulty.aim_spring[axis] * error - difficulty.aim_damper[axis] * self.turn[axis];
            self.turn[axis] = (self.turn[axis] + acceleration * dt).clamp(-limit, limit);
        }
        self.heading = (self.heading + self.turn[0] * dt + PI).rem_euclid(TAU) - PI;
        self.pitch = (self.pitch + self.turn[1] * dt).clamp(-1.4, 1.4);
    }

    /// Starts a jump if grounded and not mid-traversal.
    fn start_jump(&mut self, clock: u64) {
        if self.blitz_shield || self.jump_step != 0 || !self.traverse.is_empty() { return; }
        if self.slide_left > 0 {
            self.slide_left = 0;
            self.slide_distance = 0.;
            self.slide_limit = 0.;
            self.slide_cancel = false;
            self.slide_exit_pending = false;
            self.push_locomotion(SLIDE_END);
        }
        self.jump_step = 1;
        self.land_pending = false;
        self.slide_exit_pending = false;
        self.next_jump_at = clock + 1200 + self.random.below(1000) as u64;
        self.push_locomotion(JUMP_START);
    }

    /// Starts a slide (with optional jump-cancel at its end) if grounded and not mid-traversal.
    fn start_slide(&mut self, clock: u64, cancel: bool) {
        if self.blitz_shield || self.slide_left > 0 || self.jump_step != 0 || !self.traverse.is_empty() { return; }
        self.slide_left = SLIDE_RECORDS;
        self.slide_distance = 0.;
        self.slide_limit = if cancel { SLIDE_CANCEL_DISTANCE } else { MAX_SLIDE_DISTANCE };
        self.slide_cancel = cancel;
        self.speed = self.speed.max(SLIDE_SPEED);
        self.next_slide_at = clock + if self.tier == super::Difficulty::Strong { 2200 + self.random.below(1800) as u64 } else { 5000 + self.random.below(4000) as u64 };
        self.push_locomotion(SLIDE_START);
    }

    /// Whether the next few metres of `self.path` have no mantle or drop.
    fn clear_of_ledges(&self, floor_pos: [f32; 3], distance_m: f32) -> bool {
        let mut at = floor_pos;
        let mut seen = 0.;
        for leg in &self.path {
            match *leg {
                Leg::Walk(next) => {
                    seen += distance(at, next);
                    at = next;
                    if seen >= distance_m { return true; }
                }
                Leg::Climb(_) | Leg::Drop(_) => return false,
            }
        }
        true
    }

    /// Whether the bot is about to round a sharp corner (`> CORNER_ANGLE`) on foot.
    fn approaching_corner(&self, floor_pos: [f32; 3]) -> bool {
        if let [Leg::Walk(p0), Leg::Walk(p1), ..] = self.path.as_slice() {
            let d0 = sub(*p0, floor_pos);
            let len0 = flat_length(d0);
            let d1 = sub(*p1, *p0);
            if (0.4..=1.6).contains(&len0) && flat_length(d1) > 0.8 {
                return angle_between(d0[0].atan2(d0[2]), d1[0].atan2(d1[2])).abs() >= CORNER_ANGLE;
            }
        }
        false
    }

    /// Follows the planned path with smooth acceleration/deceleration, low-ceiling slides, slide-cancelling and corner jumps on
    /// harder difficulties; returns the stick (strafe, forward) and the movement state.
    #[allow(clippy::too_many_arguments)]
    fn walk(&mut self, dt: f32, clock: u64, shoot_sprint_delay: u64, world: &World, speed_scale: f32,
        can_sprint: bool, holding_sniper: bool, holding_shotgun: bool) -> ([f32; 2], u8) {
        if self.land_pending {
            self.land_pending = false;
            self.push_locomotion(LAND_END);
        }
        if let Some((at, action)) = self.traverse.pop_front() {
            if self.traverse.is_empty() { self.facing = None; }
            let start = self.position;
            self.position = at;
            self.jump_step = 0;
            self.jump_offset = 0.;
            if self.slide_left > 0 {
                self.slide_left = 0;
                self.slide_distance = 0.;
                self.slide_limit = 0.;
                self.slide_cancel = false;
                self.slide_exit_pending = true;
                self.push_locomotion(SLIDE_END);
            }
            self.speed = RUN_SPEED;
            self.actions.extend(action);
            let moved = sub(at, start);
            let direction = if flat_length(moved) < 1e-4 { 0. } else { moved[0].atan2(moved[2]) - self.heading };
            return ([direction.sin(), direction.cos()], RUNNING);
        }
        // Strip active jump offset so path following operates on the navmesh floor.
        self.position[1] -= self.jump_offset;
        let floor_start = self.position;

        let under_low_ceiling = low_ceiling(floor_start, world);
        let approaching_low_ceiling = !under_low_ceiling && self.path.first().is_some_and(|leg| {
            let to = sub(leg.end(), floor_start);
            let len = flat_length(to);
            if len < 0.1 { return false; }
            let dir = [to[0] / len, 0., to[2] / len];
            [0.8f32, 1.6].into_iter().any(|dist| {
                let step = dist.min(len);
                let probe = [floor_start[0] + dir[0] * step, floor_start[1] + to[1] * (step / len), floor_start[2] + dir[2] * step];
                low_ceiling(probe, world)
            })
        });

        let ahead: f32 = self.path.iter().scan(floor_start, |at, leg| {
            let end = leg.end();
            let length = distance(*at, end);
            *at = end;
            Some(length)
        }).sum();
        // How far the bot looks away from the way it goes.
        let aside = self.path.first().map(|leg| sub(leg.end(), floor_start))
            .map(|to| if flat_length(to) < 1e-3 { 0. } else { angle_between(self.heading, to[0].atan2(to[2])).abs() });
        let facing_way = aside.is_some_and(|aside| aside < SPRINT_TURN);
        // Soldiers cannot fire while they sprint: a bot that sees its target, or fired just now, does not sprint.
        let fighting = self.target.is_some_and(|target| target.seen_at + 100 >= clock) || clock < self.last_round + shoot_sprint_delay;
        let sprint = can_sprint && !under_low_ceiling && self.sprinting && !self.wary && !fighting && ahead >= SPRINT_MIN_DISTANCE && facing_way;

        // If a previous slide ended without a jump-cancel (e.g. under a low ceiling or into a traversal),
        // jump-cancel as soon as the bot is clear and grounded so remote observers cannot stay stuck sliding.
        if self.slide_exit_pending && !under_low_ceiling && self.slide_left == 0 && self.jump_step == 0 && self.traverse.is_empty() {
            self.start_jump(clock);
        }

        // Trigger slide-cancels and corner jumps on Medium (occasionally) and Strong (frequently, including in combat) when clear of ledges.
        // Snipers do not slide-cancel or jump-shot while engaging a visible target.
        // Under or approaching a low ceiling, bots crouch rather than sliding so they never get stuck in a slide without a jump-cancel.
        if can_sprint && !under_low_ceiling && !approaching_low_ceiling && !(holding_sniper && fighting)
            && self.tier != super::Difficulty::Weak && self.slide_left == 0 && self.jump_step == 0
            && !self.path.is_empty() && self.clear_of_ledges(floor_start, 4.5) {
            let corner_chance = if self.tier == super::Difficulty::Strong { 1.0 } else { 0.35 };
            let slide_chance = if self.tier == super::Difficulty::Strong { 0.09 } else { 0.025 };
            if clock >= self.next_jump_at && self.speed >= RUN_SPEED * 0.8 && self.approaching_corner(floor_start) && self.random.chance(corner_chance) {
                if sprint && self.speed >= 6.0 && clock >= self.next_slide_at && self.random.chance(0.5) {
                    self.start_slide(clock, true);
                } else {
                    self.start_jump(clock);
                }
            } else if (sprint && self.speed >= 6.0 && ahead >= 5.5 && clock >= self.next_slide_at && self.random.chance(slide_chance))
                || (self.tier == super::Difficulty::Strong && fighting && ahead >= 3.5 && self.speed >= STRAFE_SPEED * 0.8
                    && clock >= self.next_slide_at && self.random.chance(0.05)) {
                self.start_slide(clock, true);
            }
        }

        // Advance active slide timer and clamp to `playermovement.juice` max slide distance and min velocity.
        // Exit open-space slides via slide-cancel jump (`SLIDE_END` + `JUMP_START`) so remote observers never stay stuck sliding;
        // under a low ceiling, defer the jump-cancel until clear of overhead geometry.
        let sliding = if self.slide_left > 0 {
            self.slide_left -= 1;
            let done = (!can_sprint && !under_low_ceiling && !approaching_low_ceiling) || self.slide_left == 0
                || self.slide_distance >= self.slide_limit || self.speed <= SLIDE_MIN_SPEED || self.path.is_empty();
            if done {
                self.slide_left = 0;
                self.slide_cancel = false;
                self.push_locomotion(SLIDE_END);
                if !under_low_ceiling && self.jump_step == 0 && self.traverse.is_empty() {
                    self.start_jump(clock);
                } else {
                    self.slide_exit_pending = true;
                }
                false
            } else {
                true
            }
        } else {
            false
        };

        let aim_speed = if self.aiming && speed_scale == 1. { AIM_SPEED } else { 1. };
        let run_speed = run_speed(aside.unwrap_or(0.)) * aim_speed;
        let strafe_speed = aim_speed * match self.tier {
            super::Difficulty::Weak => STRAFE_SPEED * 0.80,
            super::Difficulty::Medium => STRAFE_SPEED * 0.92,
            super::Difficulty::Strong => STRAFE_SPEED,
        };
        if sliding {
            self.speed = (self.speed - SLIDE_DECEL * dt).max(SLIDE_MIN_SPEED);
        } else {
            let target_range = self.target.map_or(0., |t| distance(floor_start, t.position));
            let target_speed = if self.path.is_empty() {
                0.
            } else if under_low_ceiling {
                CROUCH_SPEED
            } else if holding_sniper && fighting {
                // Snipers slow down to ADS strafe speed while aiming at a visible target (cannot shoot accurately while running).
                SNIPER_ADS_SPEED
            } else if holding_shotgun && fighting && target_range > 4.5 {
                // Shotguns slow to ADS speed beyond point-blank so bots ADS instead of full-speed hip-fire sniping.
                SHOTGUN_ADS_SPEED
            } else if self.target.is_some() && !self.chasing {
                strafe_speed
            } else if sprint {
                SPRINT_SPEED
            } else if ahead < 1.2 {
                run_speed * (ahead / 1.2).max(0.2)
            } else {
                run_speed
            } * speed_scale;
            if target_speed > self.speed {
                self.speed = (self.speed + ACCEL * dt).min(target_speed);
            } else {
                self.speed = (self.speed - DECEL * dt).max(target_speed);
            }
        }

        // The payload rolls over nobody: whoever stands where it comes steps aside.
        if self.path.is_empty() && in_cover(world.cover, self.position, COVER_MARGIN - 0.05)
            && let Some(aside) = around_covers(world.cover, self.position, self.position, world.navigation) {
            self.path.push(Leg::Walk(aside));
        }
        if self.path.is_empty() {
            // Decelerate smoothly along the previous movement direction when stopping from speed (e.g. combat pause).
            if self.speed > 0.8 && self.move_dir[0].hypot(self.move_dir[1]) > 0.5 {
                let step = self.speed * dt;
                let candidate = [self.position[0] + self.move_dir[0] * step, self.position[1], self.position[2] + self.move_dir[1] * step];
                let blocked = world.collision.is_some_and(|c| c.obstacle(above(self.position, 0.9), above(candidate, 0.9)).is_some())
                    || segment_enters_forbidden(world.forbidden_zones, self.position, candidate, 0.);
                let landed = if blocked {
                    None
                } else {
                    world.navigation.map_or(Some(candidate), |nav| {
                        nav.snap(candidate).filter(|next| {
                            (next[1] - self.position[1]).abs() < 0.4
                                && flat_length(sub(*next, self.position)) <= step + 0.25
                        })
                    })
                };
                if let Some(next) = landed && flat_length(sub(next, self.position)) > 1e-4 {
                    self.position = next;
                } else {
                    self.speed = 0.;
                }
            } else {
                self.speed = 0.;
            }
        } else {
            let mut budget = self.speed * dt;
            if sliding {
                budget = budget.min((self.slide_limit - self.slide_distance).max(0.));
            }
            let mut detours = 0;
            while budget > 0. && let Some(&leg) = self.path.first() {
                let mut detour = false;
                let next = match leg {
                    Leg::Walk(next) => match (detours < 4).then(|| around_covers(world.cover, self.position, next, world.navigation)) {
                        Some(Some(way)) => {
                            detour = way != next && !in_cover(world.cover, next, COVER_MARGIN);
                            way
                        }
                        // The way on leads through the payload's body, and this is the side it is reached at.
                        Some(None) => {
                            self.path.remove(0);
                            continue;
                        }
                        None => next,
                    },
                    // A ledge reached during this record starts its mantle or drop with the next.
                    Leg::Climb(_) if self.blitz_shield => {
                        self.path.clear();
                        break;
                    }
                    Leg::Climb(_) | Leg::Drop(_) if self.position != floor_start => break,
                    Leg::Climb(ledge) | Leg::Drop(ledge) => {
                        if self.slide_left > 0 {
                            self.slide_left = 0;
                            self.slide_cancel = false;
                            self.slide_exit_pending = true;
                            self.push_locomotion(SLIDE_END);
                        }
                        if self.jump_step > 0 {
                            self.jump_step = 0;
                            self.jump_offset = 0.;
                            self.push_locomotion(LAND_START);
                            self.land_pending = true;
                        }
                        self.path.remove(0);
                        if matches!(leg, Leg::Climb(_)) { self.mantle(ledge) } else { self.drop_down(ledge) }
                        return self.walk(dt, clock, shoot_sprint_delay, world, speed_scale, can_sprint, holding_sniper, holding_shotgun);
                    }
                };
                let to = sub(next, self.position);
                let flat = flat_length(to);
                let length = if to[1].abs() > 0.5 { flat.hypot(to[1]) } else { flat };
                let step_end = if length <= budget {
                    next
                } else {
                    let t = budget / length;
                    std::array::from_fn(|axis| self.position[axis] + to[axis] * t)
                };
                // The navigation mesh alone says where a soldier can walk. The baked collision must not veto a step: it
                // keeps every interactive door shut (spawn rooms, garages) and its stairs stand above the mesh, so a bot
                // would plan the same way into them for ever.
                if segment_enters_forbidden(world.forbidden_zones, self.position, step_end, 0.) {
                    self.hinder("zone", next);
                    self.path.clear();
                    self.speed = 0.;
                    break;
                }
                if length <= budget {
                    self.position = next;
                    budget -= length;
                    if detour { detours += 1; } else { self.path.remove(0); }
                } else {
                    self.position = step_end;
                    budget = 0.;
                }
            }
        }

        // Advance active jump arc and re-apply vertical offset above floor.
        if self.jump_step > 0 {
            if self.jump_step == 2 {
                self.push_locomotion(JUMP_AIR);
            }
            let t = self.jump_step as f32 / JUMP_RECORDS as f32;
            if self.jump_step >= JUMP_RECORDS {
                self.jump_step = 0;
                self.jump_offset = 0.;
                self.push_locomotion(LAND_START);
                self.land_pending = true;
            } else {
                self.jump_offset = 4. * JUMP_HEIGHT * t * (1. - t);
                self.jump_step += 1;
            }
        } else {
            self.jump_offset = 0.;
        }
        self.position[1] += self.jump_offset;

        let moved = sub([self.position[0], floor_start[1], self.position[2]], floor_start);
        let moved_len = flat_length(moved);
        if sliding {
            self.slide_distance += moved_len;
        }
        if moved_len < 1e-4 {
            return ([0.; 2], if under_low_ceiling { CROUCHED } else { STANDING });
        }
        self.move_dir = [moved[0] / moved_len, moved[2] / moved_len];
        let direction = moved[0].atan2(moved[2]) - self.heading;
        let state = if sliding { SLIDING } else if under_low_ceiling { CROUCHED } else if sprint && self.speed > RUN_SPEED + 0.5 { SPRINTING } else { RUNNING };
        ([direction.sin(), direction.cos()], state)
    }

    /// Plans a mantle over `ledge`'s link from its foot: closing in on the wall, rising along it while edging
    /// forward, then stepping onto the top, with the navigation actions a client sends at its start and end.
    fn mantle(&mut self, ledge: Ledge) {
        let link = ledge.link.expect("routes climb only over links");
        let inward = ledge.inward();
        let records = if ledge.rise() <= LOW_MANTLE { LOW_MANTLE_RECORDS } else { MANTLE_RECORDS };
        let (start, top) = (self.position, ledge.top_centre());
        let approach = ((records as f32 * MANTLE_APPROACH) as usize).max(1);
        let lift = ledge.rise() * (1. - MANTLE_APPROACH_LIFT);
        let rising = (lift / MANTLE_RISE_STEP).ceil() as usize;
        let step_over = records - approach - rising;
        debug_assert!(step_over >= MANTLE_STEP_OVER, "links up to MAX_CLIMB leave time to step over");
        // The link's edges lie 0.8 to 1.8 m apart with the wall between them; no record moves faster than a sprint.
        let span = flat_length(sub(top, start)).max(1e-3);
        let along = |metres: f32| { let p = lerp(start, top, (metres / span).min(1.)); [p[0], start[1], p[2]] };
        let stride = SPRINT_SPEED * RECORD_MS as f32 / 1000.;
        let (closing, over) = ((span * MANTLE_WALL).min(approach as f32 * stride), (span * (1. - MANTLE_RISEN)).min(step_over as f32 * stride));
        let (wall, risen) = (along(closing), along(span - over));
        // Clients start a mantle facing the wall; the bot turns to it at once and holds it.
        self.heading = inward[0].atan2(inward[2]);
        self.turn = [0.; 2];
        self.facing = Some(self.heading);
        self.navigation_sequence += 1;
        // Clients report the link's own edges.
        let mantle = Mantle { foot: link.foot, top: link.top, inward, position: start, facing: inward };
        self.traverse.push_back((start, Some(Action::Navigation { sequence: self.navigation_sequence, mantle: Some(mantle) })));
        let over_wall = [risen[0], top[1], risen[2]];
        for step in 1..=records {
            let at = if step <= approach {
                let t = step as f32 / approach as f32;
                let mut at = lerp(start, wall, t);
                at[1] = start[1] + ledge.rise() * MANTLE_APPROACH_LIFT * t;
                at
            } else if step <= approach + rising {
                let t = (step - approach) as f32 / rising as f32;
                let mut at = lerp(wall, risen, t);
                at[1] = start[1] + ledge.rise() * MANTLE_APPROACH_LIFT + lift * t;
                at
            } else {
                lerp(over_wall, top, (step - approach - rising) as f32 / step_over as f32)
            };
            self.traverse.push_back((at, None));
        }
        self.navigation_sequence += 1;
        self.traverse.back_mut().expect("a mantle has records").1 = Some(Action::Navigation { sequence: self.navigation_sequence, mantle: None });
    }

    /// Plans a drop from the top of `ledge` to its foot: running off the edge at running pace, then falling beside
    /// the wall. The top edge lies inside the lip, so a soldier falling from where it stands would sink through it.
    fn drop_down(&mut self, ledge: Ledge) {
        let (start, foot) = (self.position, ledge.foot_centre());
        let edge = [foot[0], start[1], foot[2]];
        let run = ((flat_length(sub(edge, start)) / (RUN_SPEED * RECORD_MS as f32 / 1000.)).ceil() as usize).max(1);
        for step in 1..=run {
            self.traverse.push_back((lerp(start, edge, step as f32 / run as f32), None));
        }
        let seconds = (2. * (start[1] - foot[1]).max(0.) / GRAVITY).sqrt();
        let records = ((seconds * 1000. / RECORD_MS as f32).ceil() as usize).max(1);
        for step in 1..=records {
            let fall = 0.5 * GRAVITY * (seconds * step as f32 / records as f32).powi(2);
            self.traverse.push_back(([foot[0], (start[1] - fall).max(foot[1]), foot[2]], None));
        }
    }

    fn plan_route(&mut self, me: &Me, world: &World, roam: &mut Roam) {
        let now = me.now;
        let Some(navigation) = world.navigation else { return };
        // Mid-mantle or mid-drop the soldier is not where the route would start.
        if !self.traverse.is_empty() { return; }
        let floor_pos = [self.position[0], self.position[1] - self.jump_offset, self.position[2]];
        if let Some(goal) = self.move_goal {
            if distance(floor_pos, goal) <= 0.6 {
                self.move_goal = None;
                self.path.clear();
                self.sprinting = false;
            } else if self.path.is_empty() || now >= self.routed_at + ROUTE_REFRESH_MS {
                let snapped = navigation.snap(goal).unwrap_or(goal);
                self.path = roam.route(!self.blitz_shield, navigation, floor_pos, snapped);
                self.sprinting = true;
                self.routed_at = now;
            }
            return;
        }
        if matches!(self.control_mode, ControlMode::Hold | ControlMode::Passive) {
            self.path.clear();
            self.sprinting = false;
            return;
        }
        // A bot that stands because it means to (an angle held, an objective taken, a pause in a fight) is not stuck,
        // and the time it stood must not count against its next way.
        if distance(self.progress.0, floor_pos) > 1. || self.path.is_empty() && self.hindrance.is_none() {
            self.progress = (floor_pos, now);
            self.moved_at = now;
            (self.hindrance, self.stuck_reported) = (None, false);
        } else if (!self.path.is_empty() || self.hindrance.is_some()) && now >= self.progress.1 + STUCK_MS {
            // Stuck against something the navigation does not know, or without a way: go elsewhere. A step that failed
            // cleared the path, so an empty one is no sign that the bot means to stand here.
            if let Some(end) = self.path.last().map(Leg::end) { self.hinder("no-progress", end); }
            self.progress = (floor_pos, now);
            (self.target, self.hold) = (None, None);
            roam.approaches.remove(&me.conn);
            let goal = self.choose_waypoint(me.conn, world, roam, 0.);
            self.path = roam.route(!self.blitz_shield, navigation, floor_pos, goal);
            self.sprinting = true;
            self.routed_at = now;
            return;
        }
        if self.control_mode == ControlMode::Auto && let Some(task) = roam.tasks.get(&me.conn).copied()
            && (task.busy || !self.threatened()) {
            self.do_task(me, roam, navigation, floor_pos, task);
            return;
        }
        if self.control_mode == ControlMode::Auto
            && (self.wait_for_company(me, world, roam, floor_pos) || self.fall_back(me, world, roam, navigation, floor_pos)) { return; }
        if self.control_mode == ControlMode::Auto && roam.posted.contains_key(&me.conn)
            && let Some(objective) = roam.objectives.first().copied()
        {
            self.hold_post(me, world, roam, navigation, floor_pos, objective.spot);
            return;
        }
        self.stand = None;
        if let Some(approach) = roam.approaches.get(&me.conn).copied().filter(|a| a.staging.is_some()) {
            let objective = roam.objectives.iter().find(|obj| distance(obj.spot, approach.objective) < 12.);
            let immediate_threat = !me.attackers.is_empty() || self.target.is_some_and(|target|
                target.seen_at == now && distance(floor_pos, target.position) < 8.);
            if let Some(objective) = objective.filter(|_| !immediate_threat) {
                if self.path.is_empty() && roam.post.is_some() {
                    // The flanker has its angle on the post; others hold the post itself.
                    roam.approaches.remove(&me.conn);
                } else if self.path.is_empty() {
                    let goal = navigation.snap(objective.spot).unwrap_or(objective.spot);
                    self.path = roam.route(!self.blitz_shield, navigation, floor_pos, goal);
                    roam.approaches.insert(me.conn, Approach { objective: objective.spot, staging: None, ..approach });
                    roam.claims.insert(me.conn, goal);
                    self.routed_at = now;
                }
                return;
            }
            roam.approaches.remove(&me.conn);
            self.path.clear();
        } else if roam.approaches.get(&me.conn).is_some_and(|approach|
            roam.objectives.iter().all(|obj| distance(obj.spot, approach.objective) >= 12.)) {
            roam.approaches.remove(&me.conn);
        }
        if let Some(target) = self.target && self.role == Role::Anchor && target.seen_at != now
            && let Some((spot, _, _)) = self.hold.filter(|&(spot, _, _)| distance(spot, target.position) > ANCHOR_CHASE) {
            self.target = None;
            self.path = roam.route(!self.blitz_shield, navigation, floor_pos, spot);
            self.routed_at = now;
            return;
        }
        match self.target {
            Some(target) => {
                if roam.approaches.get(&me.conn).is_some_and(|approach| distance(target.position, approach.objective) > 12.) {
                    roam.approaches.remove(&me.conn);
                }
                let mut preferred = if me.kit.held_shield && let Some((melee, _)) = me.kit.melee {
                    melee.range.min(MELEE_REACH) * 0.85
                } else if me.kit.area_weapon.is_some() {
                    2.5
                } else if me.kit.purifier.is_some() {
                    5.5
                } else {
                    preferred_range(me.weapon.as_ref().map(|weapon| weapon.combat))
                };
                // Aggressive bots close in tighter; cautious anchors hold slightly farther back.
                preferred *= 1.15 - 0.30 * self.personality.aggression;
                let range = distance(floor_pos, target.position);
                if now < self.routed_at + ROUTE_REFRESH_MS && !(self.path.is_empty() && now >= self.strafe_until) { return; }
                self.routed_at = now;
                let visible = target.seen_at == now;
                self.chasing = !visible || range > preferred;
                // Sprint when closing a lost target, or when closing a far visible target between bursts.
                self.sprinting = !visible || (range > preferred + 6. && now >= self.last_round + 400);
                let side = if self.chasing && !target.device {
                    let radius = if visible { (preferred * 0.75).min(range) } else { PUSH_RADIUS };
                    self.push_side(me, world, roam, navigation, floor_pos, (target.conn, target.position), radius, visible)
                } else {
                    None
                };
                if self.chasing && !target.device { roam.push_from(me.conn, me.team, target.conn, side.unwrap_or(floor_pos)); }
                if let Some(side) = side {
                    // A teammate is on this enemy already: come at it from another side.
                    self.tactics.pushes += 1;
                    roam.claims.insert(me.conn, side);
                    self.path = roam.spread_route(!self.blitz_shield, navigation, me.conn, floor_pos, side);
                } else if self.chasing {
                    // Close the distance directly toward a spotted target without ducking behind cover
                    // or entering an enemy spawn room.
                    let goal = if visible && !in_forbidden(world.forbidden_zones, target.position, 0.8) {
                        let back = sub(floor_pos, target.position);
                        let keep = (preferred * 0.75).min(flat_length(back));
                        let bearing = back[0].atan2(back[2]) + self.flank;
                        let flanked = [target.position[0] + bearing.sin() * keep, target.position[1], target.position[2] + bearing.cos() * keep];
                        let keeps_sight = world.collision.is_none_or(|c| c.obstacle(above(flanked, EYE_HEIGHT), above(target.position, EYE_HEIGHT)).is_none());
                        if keeps_sight && !in_forbidden(world.forbidden_zones, flanked, 0.8) { flanked } else { target.position }
                    } else {
                        roam.claim_near(me.conn, target.position, world.forbidden_zones)
                    };
                    self.path = roam.route(!self.blitz_shield, navigation, floor_pos, goal);
                } else if now >= self.strafe_until {
                    let difficulty = self.difficulty;
                    let low_hp = me.health_ratio < 0.45;
                    let (strafe_dist, strafe_min_ms, strafe_span_ms, pause_scale) = match self.tier {
                        super::Difficulty::Weak => (1.6, 1400u64, 1000usize, 1.0),
                        super::Difficulty::Medium => (2.4, 800, 650, if low_hp { 0. } else { 1.0 }),
                        super::Difficulty::Strong => (2.1, 850, 750, if low_hp { 0. } else { 0.70 }),
                    };
                    if self.random.chance(difficulty.combat_pause_likelihood * pause_scale) && now >= self.paused_until + 3000 {
                        self.paused_until = now + (difficulty.combat_pause * 1000.) as u64;
                    }
                    let to = sub(target.position, floor_pos);
                    let length = flat_length(to).max(1e-3);
                    let right = [to[2] / length, 0., -to[0] / length];
                    let crowding = world.allies.iter().copied().filter(|&ally| flat_length(sub(ally, floor_pos)) < ELBOW_ROOM)
                        .min_by(|&a, &b| distance(a, floor_pos).total_cmp(&distance(b, floor_pos)));
                    self.strafe = match crowding {
                        Some(ally) => if dot(sub(ally, floor_pos), right) > 0. { -1. } else { 1. },
                        None if self.random.chance(0.5) => 1.,
                        None => -1.,
                    };
                    self.strafe_until = now + strafe_min_ms + self.random.below(strafe_span_ms) as u64;
                    if now < self.paused_until { self.path.clear(); return; }
                    // Avoid strafing behind cover and oscillating in and out of sight.
                    let strafe_goal = |dir: f32, dist: f32| -> [f32; 3] {
                        std::array::from_fn(|axis| floor_pos[axis] + right[axis] * dir * dist)
                    };
                    let keeps_sight = |goal: [f32; 3]| {
                        !in_forbidden(world.forbidden_zones, goal, 0.8)
                            && world.collision.is_none_or(|c| !c.blocked(above(goal, EYE_HEIGHT), above(target.position, EYE_HEIGHT), crate::game::collision::Query::Sight))
                    };
                    let mut goal = if keeps_sight(strafe_goal(self.strafe, strafe_dist)) {
                        strafe_goal(self.strafe, strafe_dist)
                    } else if keeps_sight(strafe_goal(-self.strafe, strafe_dist)) {
                        self.strafe = -self.strafe;
                        strafe_goal(self.strafe, strafe_dist)
                    } else {
                        strafe_goal(self.strafe, strafe_dist * 0.4)
                    };
                    // If standing on an unheld objective, keep gunfight strafing inside the capture zone.
                    if let Some(spot) = self.active_objective(me, roam, floor_pos) {
                        let offset = sub(goal, spot);
                        let dist = flat_length(offset);
                        let limit = OBJECTIVE_HOLD_RADIUS * 0.8;
                        if dist > limit {
                            goal = [spot[0] + offset[0] / dist * limit, spot[1], spot[2] + offset[2] / dist * limit];
                        }
                    }
                    self.path = navigation.route(floor_pos, goal).into_iter().map(Leg::Walk).collect();
                    let holding_sniper = me.weapon.as_ref().is_some_and(|w| is_sniper(w.combat));
                    if !holding_sniper && self.tier == super::Difficulty::Strong && !self.path.is_empty() && self.clear_of_ledges(floor_pos, 3.0) {
                        let path_len: f32 = self.path.iter().scan(floor_pos, |at, leg| {
                            let end = leg.end();
                            let len = distance(*at, end);
                            *at = end;
                            Some(len)
                        }).sum();
                        if now >= self.next_slide_at && path_len >= 1.8 && self.random.chance(0.22) {
                            self.start_slide(now, true);
                        } else if now >= self.next_jump_at && self.random.chance(0.22) {
                            self.start_jump(now);
                        }
                    }
                }
            }
            None => {
                // Help a teammate with the enemy it fights.
                if self.join_push(me, world, roam, navigation, floor_pos) { return; }
                // Stay on an unheld objective until it is fully captured, patrolling within the ring instead of standing still.
                if let Some(spot) = self.active_objective(me, roam, floor_pos) {
                    if self.path.is_empty() {
                        self.sprinting = false;
                        if now >= self.routed_at + 1800 {
                            let goal = (0..5).filter_map(|_| {
                                let angle = self.random.unit() * TAU;
                                let radius = 0.8 + self.random.unit() * (OBJECTIVE_HOLD_RADIUS - 0.9);
                                let candidate = [spot[0] + angle.sin() * radius, spot[1], spot[2] + angle.cos() * radius];
                                navigation.snap(candidate).filter(|&at| !in_cover(world.cover, at, COVER_MARGIN)
                                    && !in_forbidden(world.forbidden_zones, at, 0.8))
                            }).max_by(|&a, &b| flat_length(sub(a, floor_pos)).total_cmp(&flat_length(sub(b, floor_pos))));
                            if let Some(goal) = goal.filter(|&g| flat_length(sub(g, floor_pos)) > 0.7) {
                                self.path = navigation.route(floor_pos, goal).into_iter().map(Leg::Walk).collect();
                                self.routed_at = now;
                            }
                        }
                    }
                    return;
                }
                // Higher-tier bots respond when an enemy is actively capturing, clearing or contesting an objective,
                // unless teammates are already covering that spot (so defenders don't collapse into a single clump).
                if !self.path.is_empty() && now >= self.routed_at + 1500 {
                    let respond_chance = match self.tier {
                        super::Difficulty::Weak => 0.,
                        super::Difficulty::Medium => 0.50,
                        super::Difficulty::Strong => 0.85,
                    };
                    let threatened = roam.objectives_of(me.conn).iter()
                        .filter(|obj| (obj.contested || obj.captor.is_some_and(|captor| Some(captor) != me.team))
                            && roam.crowd(obj.spot, me.conn) < CROWD_COST * 1.5)
                        .min_by(|a, b| distance(floor_pos, a.spot).total_cmp(&distance(floor_pos, b.spot)));
                    if let Some(obj) = threatened
                        && (matches!(self.role, Role::Objective | Role::Anchor) || distance(floor_pos, obj.spot) <= THREAT_RESPONSE)
                        && self.path.last().is_none_or(|end| distance(end.end(), obj.spot) > OBJECTIVE_HOLD_RADIUS + 2.)
                        && respond_chance > 0. && self.random.chance(respond_chance) {
                        let goal = self.spread_objective(obj.spot, world);
                        self.route_to_objective(me, roam, navigation, floor_pos, obj.spot, goal);
                        self.sprinting = true;
                        self.routed_at = now;
                        return;
                    }
                }
                // On Domination (3 flags), if our team still holds fewer than 2 flags and our current destination
                // just finished being captured by our team, immediately pivot to the next unheld flag instead of
                // finishing the walk to an already-secured flag.
                let is_domination = roam.objectives.len() == 3;
                let owned_count = roam.objectives.iter().filter(|o| o.held_by.is_some() && o.held_by == me.team).count();
                if is_domination && owned_count < 2 && self.role == Role::Objective
                    && !self.path.is_empty() && now >= self.routed_at + 1000
                    && let Some(end) = self.path.last().map(Leg::end)
                    && roam.objectives.iter().any(|o| o.held_by == me.team && !o.contested && distance(end, o.spot) <= OBJECTIVE_HOLD_RADIUS + 3.5)
                    && let Some((objective, goal)) = self.choose_objective(me, world, roam)
                {
                    self.route_to_objective(me, roam, navigation, floor_pos, objective, goal);
                    self.sprinting = true;
                    self.routed_at = now;
                    return;
                }
                // Follow a moving objective (e.g. the payload) instead of walking to where it used to be.
                // When a team has multiple spread-out defensive hold spots around it, only re-spread once the
                // destination falls far behind the payload rather than collapsing everyone onto the payload center.
                let team_objectives = roam.objectives_of(me.conn).iter()
                    .filter(|o| o.held_by.is_none() || o.held_by != me.team).count();
                if self.role == Role::Objective && !self.path.is_empty() && now >= self.routed_at + 1500
                    && let Some(primary) = roam.objectives_of(me.conn).iter().find(|o| o.held_by.is_none() || o.held_by != me.team)
                {
                    if team_objectives <= 2
                        && self.path.last().is_some_and(|end| distance(end.end(), primary.spot) > 4.5)
                        && self.random.chance(0.85)
                    {
                        let goal = self.spread_objective(primary.spot, world);
                        self.route_to_objective(me, roam, navigation, floor_pos, primary.spot, goal);
                        self.sprinting = true;
                        self.routed_at = now;
                        return;
                    } else if team_objectives > 2
                        && self.path.last().is_some_and(|end| distance(end.end(), primary.spot) > 22.)
                        && let Some((objective, goal)) = self.choose_objective(me, world, roam)
                    {
                        self.route_to_objective(me, roam, navigation, floor_pos, objective, goal);
                        self.sprinting = true;
                        self.routed_at = now;
                        return;
                    }
                }
                // A goal chosen before the objectives were known, or left behind by the payload, is not worth the walk.
                if !self.path.is_empty() && now >= self.routed_at + ROUTE_REFRESH_MS
                    && self.path.last().is_some_and(|end| !roam.on_mission(end.end(), LEASH_SLACK)) {
                    self.path.clear();
                    self.hold = None;
                    roam.approaches.remove(&me.conn);
                }
                if let Some((spot, until, _)) = self.hold {
                    // Without objectives an anchor's angle is on the enemy, wherever that is.
                    let leashed = roam.objectives.is_empty()
                        || roam.objectives.iter().any(|objective| distance(objective.spot, spot) <= ANCHOR_LEASH);
                    if leashed && (!self.path.is_empty() || now < until) { return; }
                    self.hold = None;
                    self.path.clear();
                }
                if !self.path.is_empty() || roam.points.is_empty() { return; }
                if self.role_route(me, world, roam, navigation, floor_pos) {
                    self.sprinting = true;
                    self.routed_at = now;
                    return;
                }
                let single_focus = roam.objectives.len() <= 2;
                let dom_push = is_domination && owned_count < 2;
                let base_objective_chance = 0.05 + match (self.tier, single_focus || dom_push) {
                    (super::Difficulty::Weak, true) => 0.60,
                    (super::Difficulty::Medium, true) => 0.86,
                    (super::Difficulty::Strong, true) => 0.96,
                    (super::Difficulty::Weak, false) => 0.50,
                    (super::Difficulty::Medium, false) => 0.76,
                    (super::Difficulty::Strong, false) => 0.90,
                };
                let objective_chance = (base_objective_chance + (self.personality.objective_drive - 0.5) * 0.24).clamp(0.20, 0.95);
                let goal = if !roam.objectives.is_empty() && self.random.chance(objective_chance) {
                    self.choose_objective(me, world, roam)
                } else {
                    None
                };
                if let Some((objective, goal)) = goal {
                    self.route_to_objective(me, roam, navigation, floor_pos, objective, goal);
                } else {
                    roam.approaches.remove(&me.conn);
                    let goal = self.choose_waypoint(me.conn, world, roam, KILL_CHASE_CHANCE);
                    self.path = roam.route(!self.blitz_shield, navigation, floor_pos, goal);
                }
                if self.path.is_empty() { self.hinder("no-route", roam.claims.get(&me.conn).copied().unwrap_or(floor_pos)); }
                self.sprinting = true;
                self.routed_at = now;
            }
        }
    }

    /// Takes the bot to its job's place by a way of its own and keeps it there.
    fn do_task(&mut self, me: &Me, roam: &mut Roam, navigation: &Navigation, floor_pos: [f32; 3], task: Task) {
        (self.hold, self.stand) = (None, None);
        roam.approaches.remove(&me.conn);
        let goal = navigation.snap(task.spot).unwrap_or(task.spot);
        if task.busy || distance(floor_pos, goal) < 0.5 {
            self.path.clear();
            self.sprinting = false;
            return;
        }
        roam.claims.insert(me.conn, goal);
        let strayed = self.path.last().is_none_or(|leg| distance(leg.end(), goal) > 0.5);
        if strayed && (self.path.is_empty() || me.now >= self.routed_at + 500) {
            self.path = roam.spread_route(!self.blitz_shield, navigation, me.conn, floor_pos, goal);
            self.routed_at = me.now;
            if self.path.is_empty() { self.hinder("no-route", goal); }
        }
        self.sprinting = true;
    }

    /// Brings the bot to a place of its own at the post and keeps it there, changing places now and then and more often
    /// while it fights. It shoots at what it sees all the while.
    fn hold_post(&mut self, me: &Me, world: &World, roam: &mut Roam, navigation: &Navigation, floor_pos: [f32; 3], spot: [f32; 3]) {
        let now = me.now;
        let fighting = self.target.is_some_and(|target| target.seen_at == now);
        // When an enemy contests the payload from its far side, payload cover blocks sight so `self.target` is None;
        // actively reposition around the payload to get a sightline instead of idling at a blocked stand.
        let hidden_contester = (!fighting && !world.cover.is_empty()).then(|| {
            world.enemies.iter()
                .filter(|e| e.alive && !e.cloaked && flat_length(sub(e.position, spot)) <= 10.
                    && cover_crossing(world.cover, above(floor_pos, EYE_HEIGHT), above(e.position, CHEST_HEIGHT)).is_some())
                .min_by(|a, b| distance(floor_pos, a.position).total_cmp(&distance(floor_pos, b.position)))
                .map(|e| e.position)
        }).flatten();
        let active_fight = fighting || hidden_contester.is_some();
        self.chasing = false;
        self.sprinting = !active_fight;
        let near = flat_length(sub(spot, floor_pos)) <= POST_REACH;
        let taken = |at: [f32; 3]| roam.posted.keys().filter(|&&conn| conn != me.conn).filter_map(|conn| roam.claims.get(conn))
            .any(|&claim| flat_length(sub(claim, at)) < STAND_ROOM * 0.6)
            || world.allies.iter().any(|&ally| flat_length(sub(ally, at)) < STAND_ROOM * 0.5 && flat_length(sub(floor_pos, at)) > 0.6);
        let stand_blocked = |at: [f32; 3]| hidden_contester.is_some_and(|enemy| {
            cover_crossing(world.cover, above(at, EYE_HEIGHT), above(enemy, CHEST_HEIGHT)).is_some()
        });
        let stand = self.stand.filter(|&(offset, until)| now < until && !taken(add(spot, offset)) && !stand_blocked(add(spot, offset)));
        let offset = match stand {
            Some((offset, _)) => offset,
            None => {
                let stay = if active_fight { 900 + self.random.below(900) } else { 1800 + self.random.below(1800) };
                let offset = self.choose_stand(me.conn, world, roam, navigation, floor_pos, spot, near && fighting)
                    .map_or([0.; 3], |at| sub(at, spot));
                self.stand = Some((offset, now + stay as u64));
                offset
            }
        };
        let goal = navigation.snap(add(spot, offset)).unwrap_or(spot);
        if distance(floor_pos, goal) < 0.6 {
            self.path.clear();
            self.sprinting = false;
            roam.approaches.remove(&me.conn);
            roam.claims.insert(me.conn, goal);
            return;
        }
        let strayed = self.path.last().is_none_or(|leg| distance(leg.end(), goal) > 0.8);
        if near {
            if self.path.is_empty() || strayed && now >= self.routed_at + POST_FOLLOW_MS {
                self.path = roam.route(!self.blitz_shield, navigation, floor_pos, goal);
                self.routed_at = now;
                roam.approaches.remove(&me.conn);
            }
            roam.claims.insert(me.conn, goal);
            return;
        }
        let staging = roam.approaches.get(&me.conn).is_some_and(|approach| approach.staging.is_some());
        if self.path.is_empty() && staging {
            // At the flank: now onto the post.
            self.path = roam.route(!self.blitz_shield, navigation, floor_pos, goal);
            if let Some(approach) = roam.approaches.get_mut(&me.conn) { approach.staging = None; }
            roam.claims.insert(me.conn, goal);
            self.routed_at = now;
        } else if self.path.is_empty() || !staging && strayed && now >= self.routed_at + ROUTE_REFRESH_MS {
            self.route_to_objective(me, roam, navigation, floor_pos, spot, goal);
            self.routed_at = now;
        }
        if self.path.is_empty() { self.hinder("no-route", goal); }
    }

    /// A free place at the post: near the bot, away from the other soldiers there and, with a target, in view of it.
    /// `sidestep` looks for one a few steps away, as a soldier strafes.
    #[allow(clippy::too_many_arguments)]
    fn choose_stand(&mut self, conn: usize, world: &World, roam: &Roam, navigation: &Navigation, from: [f32; 3], spot: [f32; 3],
        sidestep: bool) -> Option<[f32; 3]> {
        let area = roam.post.as_ref().and_then(|post| post.area.as_ref());
        let rings: &[f32] = if area.is_some() { &HILL_STANDS } else { &PAYLOAD_STANDS };
        let taken: Vec<[f32; 3]> = roam.posted.keys().filter(|&&other| other != conn).filter_map(|other| roam.claims.get(other)).copied()
            .chain(world.allies.iter().copied()).chain(world.enemies.iter().filter(|enemy| enemy.alive).map(|enemy| enemy.position))
            .filter(|&at| flat_length(sub(at, spot)) < 12.).collect();
        let target = self.target.map(|target| target.position).or_else(|| {
            if world.cover.is_empty() { return None; }
            world.enemies.iter()
                .filter(|e| e.alive && !e.cloaked && flat_length(sub(e.position, spot)) <= 12.)
                .min_by(|a, b| distance(from, a.position).total_cmp(&distance(from, b.position)))
                .map(|e| e.position)
        });
        let mut stands = Vec::new();
        for &ring in rings {
            let turn = self.random.unit() * PI;
            for step in 0..8 {
                let bearing = turn + step as f32 * PI / 4.;
                let at = [spot[0] + bearing.sin() * ring, spot[1], spot[2] + bearing.cos() * ring];
                let Some(at) = navigation.snap(at).filter(|&snapped| flat_length(sub(snapped, at)) < 0.7) else { continue };
                if area.is_some_and(|area| !zone_contains(area, at, 0.)) || in_cover(world.cover, at, COVER_MARGIN)
                    || in_forbidden(world.forbidden_zones, at, 0.8) { continue; }
                let crowd: f32 = taken.iter().map(|&other| 12. * (1. - flat_length(sub(other, at)) / STAND_ROOM).max(0.)).sum();
                let walk = flat_length(sub(at, from));
                let walk = if sidestep {
                    (walk - 2.2).abs()
                } else if area.is_some() && flat_length(sub(from, spot)) <= POST_REACH {
                    // On a hill, pick a different spot to patrol rather than standing glued to the same tile.
                    (walk - 3.2).abs()
                } else {
                    0.6 * walk
                };
                let hidden = target.is_some_and(|target| cover_crossing(world.cover, above(at, EYE_HEIGHT), above(target, CHEST_HEIGHT)).is_some());
                stands.push((walk + crowd + if hidden { 20. } else { 0. } + 2. * self.random.unit(), at));
            }
        }
        stands.sort_by(|a, b| a.0.total_cmp(&b.0));
        // A wall between a stand and the post's middle means a way around it, or another room.
        let open = |at: [f32; 3]| world.collision.is_none_or(|collision| collision.obstacle(above(spot, 1.), above(at, 1.)).is_none());
        stands.iter().take(8).find(|&&(_, at)| open(at)).or(stands.first()).map(|&(_, at)| at)
    }

    /// Routes an anchor, flanker or hunter to its next goal; false leaves the bot to play the objective.
    fn role_route(&mut self, me: &Me, world: &World, roam: &mut Roam, navigation: &Navigation, floor_pos: [f32; 3]) -> bool {
        if roam.objectives.is_empty() {
            self.skirmish_route(me, world, roam, navigation, floor_pos);
            return true;
        }
        let is_domination = roam.objectives.len() == 3;
        let owned_count = roam.objectives.iter().filter(|o| o.held_by.is_some() && o.held_by == me.team).count();
        let pick_objective = |prefer_owned: bool| -> Option<[f32; 3]> {
            let conn = me.conn;
            let cost = |(idx, obj): (usize, &Objective)| {
                let threat = if obj.contested || obj.captor.is_some_and(|c| Some(c) != me.team) { -22. } else { 0. };
                let mid_bonus = if is_domination && idx == 1 { -10. } else { 0. };
                distance(obj.spot, self.position) + roam.crowd(obj.spot, conn) + threat + mid_bonus
            };
            if prefer_owned {
                roam.objectives.iter().enumerate()
                    .filter(|(_, o)| o.held_by.is_some() && o.held_by == me.team)
                    .min_by(|a, b| cost(*a).total_cmp(&cost(*b)))
                    .map(|(_, o)| o.spot)
            } else {
                roam.objectives.iter().enumerate()
                    .filter(|(_, o)| o.held_by.is_none() || o.held_by != me.team)
                    .min_by(|a, b| cost(*a).total_cmp(&cost(*b)))
                    .map(|(_, o)| o.spot)
            }.or_else(|| roam.objectives.first().map(|o| o.spot))
        };
        let Some(objective) = pick_objective(is_domination && self.role == Role::Anchor && owned_count >= 2) else { return false };
        let reaches = |path: &[Leg], goal: [f32; 3]| distance(floor_pos, goal) <= 2.
            || path.last().is_some_and(|leg| distance(leg.end(), goal) <= 2.);
        match self.role {
            Role::Objective => false,
            Role::Hunt => {
                roam.approaches.remove(&me.conn);
                let goal = self.choose_waypoint(me.conn, world, roam, HUNT_CHANCE);
                self.path = roam.route(!self.blitz_shield, navigation, floor_pos, goal);
                true
            }
            Role::Anchor => {
                let Some(spot) = self.anchor_spot(me.conn, objective, world, roam) else { return false };
                let path = roam.route(!self.blitz_shield, navigation, floor_pos, spot);
                if !reaches(&path, spot) { return false; }
                let travel = (route_length(floor_pos, &path) / RUN_SPEED * 1000.) as u64;
                self.hold = Some((spot, me.now + travel + ANCHOR_HOLD_MS + self.random.below(ANCHOR_HOLD_SPAN_MS) as u64, objective));
                roam.approaches.remove(&me.conn);
                roam.claims.insert(me.conn, spot);
                self.path = path;
                true
            }
            Role::Flank => {
                let Some(team) = me.team else { return false };
                let Some(staging) = self.flank_spot(me.conn, objective, floor_pos, world, roam) else { return false };
                let path = roam.route(!self.blitz_shield, navigation, floor_pos, staging);
                if !reaches(&path, staging) { return false; }
                roam.lanes.insert(me.conn, lane_cells(floor_pos, &path));
                roam.approaches.insert(me.conn, Approach { team, objective, staging: Some(staging) });
                roam.claims.insert(me.conn, staging);
                self.path = path;
                true
            }
        }
    }

    /// Routes a bot in a mode without objectives (Team Deathmatch) by its role: an anchor holds an angle on the enemy
    /// nearest its team, a flanker stages off the line to an enemy and comes at it from there, a hunter looks for
    /// enemies and the rest patrol. Every route keeps off the lanes the bot's teammates already walk.
    fn skirmish_route(&mut self, me: &Me, world: &World, roam: &mut Roam, navigation: &Navigation, floor_pos: [f32; 3]) {
        let can_mantle = !self.blitz_shield;
        let enemies: Vec<[f32; 3]> = world.enemies.iter()
            .filter(|soldier| soldier.alive && !soldier.cloaked && !in_forbidden(world.forbidden_zones, soldier.position, 0.8))
            .map(|soldier| soldier.position).collect();
        let reaches = |path: &[Leg], goal: [f32; 3]| distance(floor_pos, goal) <= 2.
            || path.last().is_some_and(|leg| distance(leg.end(), goal) <= 2.);
        match self.role {
            Role::Anchor => {
                let team = world.allies.iter().fold(floor_pos, |sum, &ally| std::array::from_fn(|axis| sum[axis] + ally[axis]))
                    .map(|sum| sum / (world.allies.len() + 1) as f32);
                if let Some(front) = enemies.iter().copied().min_by(|&a, &b| distance(a, team).total_cmp(&distance(b, team)))
                    && let Some(spot) = self.anchor_spot(me.conn, front, world, roam)
                {
                    let path = roam.spread_route(can_mantle, navigation, me.conn, floor_pos, spot);
                    if reaches(&path, spot) {
                        let travel = (route_length(floor_pos, &path) / RUN_SPEED * 1000.) as u64;
                        self.hold = Some((spot, me.now + travel + ANCHOR_HOLD_MS + self.random.below(ANCHOR_HOLD_SPAN_MS) as u64, front));
                        roam.claims.insert(me.conn, spot);
                        self.path = path;
                        return;
                    }
                }
            }
            Role::Flank if !enemies.is_empty() => {
                let enemy = enemies[self.random.below(enemies.len())];
                if let Some(staging) = self.flank_spot(me.conn, enemy, floor_pos, world, roam) {
                    let mut path = roam.spread_route(can_mantle, navigation, me.conn, floor_pos, staging);
                    if reaches(&path, staging) {
                        let goal = roam.claim_near(me.conn, enemy, world.forbidden_zones);
                        path.extend(roam.route(can_mantle, navigation, staging, goal));
                        roam.lanes.insert(me.conn, lane_cells(floor_pos, &path));
                        self.path = path;
                        return;
                    }
                }
            }
            _ => {}
        }
        let chase = if self.role == Role::Hunt { HUNT_CHANCE } else { INVESTIGATE_CHANCE };
        let goal = self.choose_waypoint(me.conn, world, roam, chase);
        self.path = roam.spread_route(can_mantle, navigation, me.conn, floor_pos, goal);
    }

    /// A roam goal in `ANCHOR_RANGE` of the objective with the objective in sight, preferring high ground, room from
    /// the other bots' goals, distance from enemies and the team's own side of the objective.
    fn anchor_spot(&mut self, conn: usize, objective: [f32; 3], world: &World, roam: &Roam) -> Option<[f32; 3]> {
        let exposed = |point: [f32; 3]| world.enemies.iter().any(|enemy| enemy.alive && !enemy.cloaked && distance(enemy.position, point) < 12.);
        let team = world.allies.iter().fold(self.position, |sum, &ally| std::array::from_fn(|axis| sum[axis] + ally[axis]))
            .map(|sum| sum / (world.allies.len() + 1) as f32);
        let mut candidates: Vec<_> = roam.open_points().map(|index| (&roam.points[index], &roam.bias[index]))
            .filter(|&(&point, _)| ANCHOR_RANGE.contains(&flat_length(sub(point, objective)))
                && !in_forbidden(world.forbidden_zones, point, 0.8))
            .map(|(&point, &bias)| (bias + roam.crowd(point, conn) + 10. * roam.danger_cost(point) + if exposed(point) { 10. } else { 0. }
                + 0.4 * flat_length(sub(point, team)) + 4. * self.random.unit(), point))
            .collect();
        candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
        candidates.into_iter().take(12).map(|(_, point)| point)
            .find(|&point| world.collision.is_none_or(|collision| collision.obstacle(above(point, EYE_HEIGHT), above(objective, 1.)).is_none()))
    }

    /// A staging goal in `FLANK_RANGE` of the objective whose bearing from it is at least 50 degrees off the bot's own.
    fn flank_spot(&mut self, conn: usize, objective: [f32; 3], from: [f32; 3], world: &World, roam: &Roam) -> Option<[f32; 3]> {
        let own = flat_unit(sub(from, objective));
        let mut candidates: Vec<_> = roam.open_points().map(|index| roam.points[index])
            .filter(|&point| {
                let away = sub(point, objective);
                FLANK_RANGE.contains(&flat_length(away)) && away[1].abs() < 6. && dot(flat_unit(away), own) < 0.64
                    && !in_forbidden(world.forbidden_zones, point, 0.8)
            })
            .map(|point| (0.5 * distance(from, point) + roam.crowd(point, conn) + 10. * roam.danger_cost(point) + 10. * self.random.unit(), point))
            .collect();
        candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
        candidates.first().map(|&(_, point)| point)
    }

    /// An unheld or contested objective the bot is already standing inside, so it holds until fully captured.
    fn active_objective(&self, me: &Me, roam: &Roam, floor_pos: [f32; 3]) -> Option<[f32; 3]> {
        roam.objectives_of(me.conn).iter()
            .filter(|objective| objective.held_by.is_none() || objective.held_by != me.team)
            .map(|objective| objective.spot)
            .find(|&spot| flat_length(sub(floor_pos, spot)) <= OBJECTIVE_HOLD_RADIUS && (floor_pos[1] - spot[1]).abs() <= 2.0)
    }

    /// A spot inside the nearest, least crowded objective area that the bot's team does not hold unchallenged: where it
    /// captures, clears or defends. Actively contested or enemy-captured points take priority for the first contesters,
    /// while crowding pushes additional teammates to flanking/overwatch hold spots. On Domination (3 flags), once a team
    /// holds 2 flags, most bots lock down their 2-cap instead of flipping spawns on the enemy's home flag.
    fn choose_objective(&mut self, me: &Me, world: &World, roam: &Roam) -> Option<([f32; 3], [f32; 3])> {
        let conn = me.conn;
        let is_domination = roam.objectives.len() == 3;
        let owned_count = roam.objectives.iter().filter(|o| o.held_by.is_some() && o.held_by == me.team).count();
        let cost = |(idx, obj): (usize, &Objective)| {
            let threat_bonus = if obj.contested || obj.captor.is_some_and(|c| Some(c) != me.team) { -22. } else { 0. };
            let neutral_bonus = if is_domination && obj.held_by.is_none() { -12. } else { 0. };
            let mid_bonus = if is_domination && idx == 1 { -8. } else { 0. };
            distance(obj.spot, self.position) + roam.crowd(obj.spot, conn) + threat_bonus + neutral_bonus + mid_bonus
        };
        let (objective, defending_owned) = if is_domination && owned_count >= 2 && self.random.chance(0.75) {
            // Defend our 2-cap: prioritize any threatened owned flag, otherwise patrol around our owned flags (preferring B).
            let chosen = roam.objectives.iter().enumerate()
                .filter(|(_, o)| o.held_by == me.team || o.contested || o.captor.is_some_and(|c| Some(c) != me.team))
                .min_by(|a, b| cost(*a).total_cmp(&cost(*b)))
                .map(|(_, o)| o)?;
            let threatened = chosen.contested || chosen.captor.is_some_and(|c| Some(c) != me.team);
            (chosen.spot, !threatened)
        } else {
            let chosen = roam.objectives_of(conn).iter().enumerate()
                .filter(|(_, objective)| objective.held_by.is_none() || objective.held_by != me.team)
                .min_by(|a, b| cost(*a).total_cmp(&cost(*b)))
                .map(|(_, o)| o)?;
            (chosen.spot, false)
        };
        let goal = if defending_owned {
            self.patrol_around_objective(objective, conn, world, roam)
        } else {
            self.spread_objective(objective, world)
        };
        Some((objective, goal))
    }

    /// Picks a defensive patrol point around an owned flag (6..=16 m away) so defenders screen approaches and
    /// look for opponents instead of bunching up directly on the flag pole.
    fn patrol_around_objective(&mut self, objective: [f32; 3], conn: usize, world: &World, roam: &Roam) -> [f32; 3] {
        let mut candidates: Vec<_> = roam.open_points().map(|index| roam.points[index])
            .filter(|&point| {
                let away = sub(point, objective);
                (6. ..=16.).contains(&flat_length(away)) && away[1].abs() < 4.5
                    && !in_forbidden(world.forbidden_zones, point, 0.8)
            })
            .map(|point| {
                let away_from_me = if flat_length(sub(point, self.position)) < 3.5 { 12. } else { 0. };
                (roam.crowd(point, conn) + away_from_me + 6. * self.random.unit(), point)
            })
            .collect();
        candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
        candidates.first().map(|&(_, point)| point).unwrap_or_else(|| self.spread_objective(objective, world))
    }

    fn spread_objective(&mut self, objective: [f32; 3], world: &World) -> [f32; 3] {
        // The roomiest of a few places, so that teammates do not stand inside each other.
        let room = |at: [f32; 3]| world.allies.iter().map(|&ally| flat_length(sub(ally, at))).fold(STAND_ROOM, f32::min);
        (0..5).filter_map(|_| {
            let angle = self.random.unit() * 2. * PI;
            let radius = self.random.unit() * OBJECTIVE_SPREAD;
            let candidate = [objective[0] + angle.sin() * radius, objective[1], objective[2] + angle.cos() * radius];
            world.navigation.and_then(|nav| nav.snap(candidate)).filter(|&at| !in_cover(world.cover, at, COVER_MARGIN))
        }).max_by(|&a, &b| room(a).total_cmp(&room(b))).unwrap_or(objective)
    }

    fn route_to_objective(&mut self, me: &Me, roam: &mut Roam, navigation: &Navigation, from: [f32; 3],
        objective: [f32; 3], goal: [f32; 3]) {
        let goal = navigation.snap(goal).unwrap_or(goal);
        let Some(team) = me.team else {
            self.path = roam.route(!self.blitz_shield, navigation, from, goal);
            roam.claims.insert(me.conn, goal);
            return;
        };
        let teammates: Vec<_> = roam.approaches.iter()
            .filter(|&(&conn, a)| conn != me.conn && a.team == team && distance(a.objective, objective) < 12.)
            .map(|(&conn, a)| (conn, *a)).collect();
        // Teammates already on their way use lanes this bot avoids where another lane exists.
        let used: std::collections::HashSet<(i32, i32)> = teammates.iter()
            .filter_map(|(conn, _)| roam.lanes.get(conn)).flatten().copied().collect();
        let direct = if used.is_empty() {
            roam.route(!self.blitz_shield, navigation, from, goal)
        } else {
            roam.route_weighted(!self.blitz_shield, navigation, from, goal, &|p| {
                let free = flat_length(sub(p, from)) < LANE_FREE_NEAR_BOT || flat_length(sub(p, objective)) < LANE_FREE_NEAR_OBJECTIVE;
                if !free && used.contains(&lane_cell(p)) { LANE_PENALTY } else { 0. }
            })
        };
        let teammates: Vec<_> = teammates.into_iter().map(|(_, a)| a).collect();
        let (slots, radius) = match self.tier {
            super::Difficulty::Weak => (0, 0.),
            super::Difficulty::Medium => (1, 19.),
            super::Difficulty::Strong => (2, 27.),
        };
        let direct_length = route_length(from, &direct);
        let remaining = teammates.iter().filter(|a| a.staging.is_some()).count();
        let flank = if teammates.iter().any(|a| a.staging.is_none()) && remaining < slots && direct_length >= 14. {
            let back = flat_unit(sub(from, objective));
            let mut candidates: Vec<_> = roam.open_points().map(|index| roam.points[index]).filter(|&point| {
                let away = sub(point, objective);
                (8. ..=radius).contains(&flat_length(away)) && away[1].abs() < 6.
                    && dot(flat_unit(away), back) < 0.55 && route_clearance(point, from, &direct) > 5.
                    && teammates.iter().all(|a| a.staging.is_none_or(|used| distance(used, point) > 9.))
            }).map(|point| (distance(from, point) + distance(point, objective)
                + roam.crowd(point, me.conn), point)).collect();
            candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
            candidates.into_iter().take(6).find_map(|(_, point)| {
                let path = roam.route(!self.blitz_shield, navigation, from, point);
                let entry = roam.route(!self.blitz_shield, navigation, point, goal);
                let reaches = |legs: &[Leg], end| legs.last().is_some_and(|leg| distance(leg.end(), end) <= 2.);
                (reaches(&path, point) && reaches(&entry, goal)
                    && route_clearance(objective, from, &path) > 4.
                    && route_length(from, &path) + route_length(point, &entry) <= direct_length * 1.65 + 12.)
                    .then_some((point, path))
            })
        } else {
            None
        };
        let (staging, path) = flank.map_or((None, direct), |(point, path)| (Some(point), path));
        roam.lanes.insert(me.conn, lane_cells(from, &path));
        self.path = path;
        roam.approaches.insert(me.conn, Approach { team, objective, staging });
        roam.claims.insert(me.conn, staging.unwrap_or(goal));
    }

    /// The cheapest goal, or one near a living enemy when the bot goes looking for one; both away from
    /// the other bots' goals and outside any enemy spawn room.
    fn choose_waypoint(&mut self, conn: usize, world: &World, roam: &mut Roam, investigate_chance: f32) -> [f32; 3] {
        let points = &roam.points;
        let crowd: Vec<f32> = points.iter().map(|&point| roam.crowd(point, conn)).collect();
        let enemies: Vec<_> = world.enemies.iter()
            .filter(|soldier| soldier.alive && !soldier.cloaked && !in_forbidden(world.forbidden_zones, soldier.position, 0.8)
                && roam.on_mission(soldier.position, LEASH_SLACK))
            .collect();
        if !enemies.is_empty() && self.random.chance(investigate_chance) {
            let enemy = enemies[self.random.below(enemies.len())].position;
            return roam.claim_near(conn, enemy, world.forbidden_zones);
        }
        let index = {
            // Ties and near-ties go to a random one of the cheapest, away from where the bot stands.
            let open: Vec<usize> = roam.open_points().filter(|&index| !in_forbidden(world.forbidden_zones, points[index], 0.8)).collect();
            let mut order: Vec<usize> = open.iter().copied()
                .filter(|&index| distance(points[index], self.position) > 10. && roam.on_mission(points[index], 0.)).collect();
            if order.is_empty() { order = open; }
            if order.is_empty() { order = (0..points.len()).collect(); }
            let cost = |index: usize| roam.costs[index] + roam.bias[index] + crowd[index] + 10. * roam.danger_cost(points[index]);
            order.sort_by(|&a, &b| cost(a).total_cmp(&cost(b)));
            order[self.random.below(order.len().min(4))]
        };
        roam.costs[index] += WAYPOINT_USE_COST;
        roam.claims.insert(conn, points[index]);
        points[index]
    }

    /// Fires when the aim rests close enough on a visible target and reloads an empty clip. Rounds leave the
    /// muzzle inside the weapon's hip-fire spread at the bot's speed (`speed` metres per second).
    fn handle_weapon(&mut self, weapon: &mut Held, clock: u64, dt: f32, speed: f32, world: &World) {
        let spread = hip_fire(weapon);
        let firing = clock < self.last_round + spread.increase_ms;
        let blend_ms = (if firing { spread.grow_ms } else { spread.recover_ms }) as f32;
        let step = dt * 1000. / blend_ms;
        self.spread_blend = (self.spread_blend + if firing { step } else { -step }).clamp(0., 1.);
        if let Some(until) = self.reload_until {
            if clock < until { return; }
            self.reload_until = None;
            self.burst_remaining = 0;
            let loaded = (weapon.capacity - weapon.clip).min(weapon.reserve);
            weapon.clip += loaded;
            weapon.reserve -= loaded;
            self.weapon_action(weapon.item, weapon.item_type,
                Ammo { kind: record::RELOAD, counter: 0, clip: weapon.clip, reserve: weapon.reserve }, Vec::new());
            return;
        }
        if self.burst_weapon != Some(weapon.item) {
            self.burst_remaining = 0;
            self.burst_weapon = Some(weapon.item);
        }
        let Some(mut target) = self.target else {
            self.burst_remaining = 0;
            return;
        };
        let eye = above(self.position, EYE_HEIGHT);
        let aim_at = self.aim_point(&target);
        // Require live visibility from this tick and clear sight from the bot's current sub-step eye position. Spawn
        // barriers are see-through but stop rounds.
        let visible = target.seen_at == self.decided_at
            && zone_crossing(world.spawn_barriers, eye, aim_at).is_none()
            && cover_crossing(world.cover, eye, aim_at).is_none()
            && world.collision.is_none_or(|c| !c.blocked(eye, aim_at, Query::Sight) && !c.blocked(eye, aim_at, Query::Shot));
        // The gate measures from where the bot means to aim, error included: an imprecise bot fires and misses
        // rather than holding fire until its error happens to be small.
        let [heading, pitch] = angles(eye, aim_at);
        let [heading, pitch] = [heading + target.error[0], pitch + target.error[1]];
        let off = [angle_between(self.heading, heading).abs().to_degrees(), (pitch - self.pitch).abs().to_degrees()];
        let range = distance(eye, target.position);
        // Widen the firing cone at close range to match the target's angular width so bots don't stall point-blank.
        let close_margin = (0.45f32 / range.max(1.5)).atan().to_degrees();
        let difficulty = self.difficulty;
        if !visible || off[0] > difficulty.angles_to_stop_shoot[0] + close_margin || off[1] > difficulty.angles_to_stop_shoot[1] + close_margin {
            target.shooting = false;
        } else if clock >= target.ready_at && off[0] <= difficulty.angles_to_shoot[0] + close_margin && off[1] <= difficulty.angles_to_shoot[1] + close_margin {
            target.shooting = true;
        }
        self.target = Some(target);
        let mid_burst = self.burst_remaining > 0 && weapon.combat.burst_rpm > 0.;
        if (!target.shooting && !mid_burst) || clock < self.next_round || clock < self.sprinted_at + spread.sprint_shoot_delay_ms {
            if !target.shooting && !mid_burst { self.burst_remaining = 0; }
            return;
        }
        let shotgun = weapon.combat.bullets_per_round > 1;
        let sniper = is_sniper(weapon.combat);
        let marksman = is_marksman(weapon.item_type);
        // Shotguns are ineffective past their close dropoff; close the gap instead of sniping at 15m+.
        if shotgun && range > weapon.combat.ranges[0].min(12.0) { return; }
        if sniper && self.last_damage_at.is_some_and(|hit_at| clock < hit_at + SNIPER_DAMAGE_RECOVERY_MS) {
            return;
        }
        // Snipers cannot shoot accurately while running, sprinting, jumping or sliding; slow down and scope in first
        // (only allowing desperate point-blank hip-fire within 5 m).
        if sniper && range > 5.0 {
            let ads_ready = self.sniper_aim_since.is_some_and(|since| clock >= since + SNIPER_ADS_MS);
            if !ads_ready || clock < target.in_view_since + SNIPER_ADS_MS
                || off[0] > 4. || off[1] > 3. || speed > SNIPER_ADS_SPEED + 0.4
                || self.jump_step > 0 || self.slide_left > 0 {
                return;
            }
        }
        // Shotguns beyond point-blank (4.5 m) must ADS before firing on Medium/Strong (or suffer the hip-fire penalty below).
        let shotgun_ads = shotgun && range > 4.5
            && self.shotgun_aim_since.is_some_and(|since| clock >= since + SHOTGUN_ADS_MS)
            && speed <= SHOTGUN_ADS_SPEED + 0.4 && self.jump_step == 0 && self.slide_left == 0;
        if shotgun && range > 7.5 && !shotgun_ads && self.jump_step == 0 && self.slide_left == 0 {
            // Wait for ADS settle instead of wasting shells from hip at mid-range.
            return;
        }
        let marksman_ads = marksman && range > MARKSMAN_HIP_RANGE
            && self.marksman_aim_since.is_some_and(|since| clock >= since + MARKSMAN_ADS_MS)
            && self.jump_step == 0 && self.slide_left == 0;
        if marksman && range > MARKSMAN_HIP_RANGE && !marksman_ads && self.jump_step == 0 && self.slide_left == 0 {
            return;
        }
        if weapon.clip <= 0 {
            self.burst_remaining = 0;
            if weapon.reserve > 0 {
                self.reload_until = Some(clock + reload_duration_ms(weapon));
                self.reload_started = Some((weapon.clip, weapon.reserve));
            }
            return;
        }
        let rpm_scale = (1. + weapon.bonus.rpm).max(0.25);
        if weapon.combat.burst_rpm > 0. {
            if self.burst_remaining == 0 {
                self.burst_remaining = if weapon.combat.rounds_per_burst > 0 { weapon.combat.rounds_per_burst } else { 3 };
                self.burst_weapon = Some(weapon.item);
            }
            self.burst_remaining -= 1;
            let cadence_rpm = if self.burst_remaining > 0 && weapon.clip > 1 {
                weapon.combat.burst_rpm * rpm_scale
            } else {
                self.burst_remaining = 0;
                weapon.combat.rpm * rpm_scale
            };
            self.next_round = clock + (60_000. / cadence_rpm.max(1.)).ceil() as u64;
        } else {
            self.burst_remaining = 0;
            let cadence = if shotgun {
                SHOTGUN_CADENCE[self.tier as usize]
            } else if marksman {
                MARKSMAN_CADENCE[self.tier as usize]
            } else {
                1.0
            };
            let rpm = (weapon.combat.rpm * rpm_scale * cadence).max(1.);
            self.next_round = clock + (60_000. / rpm).ceil() as u64;
        }
        self.last_round = clock;
        // Bots ADS beyond point-blank (3.5m) while they move no faster than a client that aims.
        let grounded_ads = self.jump_step == 0 && self.slide_left == 0
            && if sniper { speed <= SNIPER_ADS_SPEED + 0.4 && range > 5.0 } else { self.aiming && speed <= STRAFE_SPEED * AIM_SPEED + 0.4 };
        let ads = if marksman { marksman_ads } else { grounded_ads && !shotgun && range > 3.5 };
        let range_penalty = ((range - 10.) / 20.).clamp(0., 1.0) * 0.9;
        let cone = if ads {
            let (base, grow) = match self.tier {
                super::Difficulty::Weak => (1.55, 1.15),
                super::Difficulty::Medium => (1.25, 1.00),
                super::Difficulty::Strong => (0.95, 0.85),
            };
            let cone = (base + grow * self.spread_blend + range_penalty).to_radians();
            if sniper || marksman { cone * 1.65 } else { cone }
        } else if shotgun {
            // Shotguns tighten only after full ADS settle; hip-fire (and jumping/sliding) pays a wide spread penalty.
            let airborne = self.jump_step > 0 || self.slide_left > 0;
            let (min, max) = if airborne {
                (spread.air_min.unwrap_or(spread.min * 1.8), spread.air_max.unwrap_or(spread.max * 2.2))
            } else {
                let pad = if shotgun_ads { SHOTGUN_ADS_SPREAD[self.tier as usize] } else { SHOTGUN_HIP_SPREAD };
                (spread.min * pad, spread.max * pad)
            };
            let moving = ((speed - spread.movement_threshold) / spread.movement_speed_cap).clamp(0., 1.) * spread.movement;
            (min + (max - min) * self.spread_blend + moving).to_radians()
        } else {
            // From the hip a weapon is as loose as a player's, moving and jumping included.
            spread_angle(&spread, self.spread_blend, speed)
        };
        let mut view = self.view(clock);
        if shotgun {
            let along = self.random.unit().sqrt() * SHOTGUN_SLIP[self.tier as usize].to_radians();
            let around = self.random.unit() * TAU;
            view = [view[0] + along * around.cos(), view[1] + along * around.sin()];
        }
        let max_range = weapon.combat.max_range.unwrap_or(SHOT_RANGE);
        let total_pellets = weapon.combat.bullets_per_round.max(1);
        let pellets = (0..total_pellets).map(|_| {
            // Each pellet leaves at a random direction inside the cone, towards its centre unless the spread is uniform.
            // A weapon's pie pattern is left out: its inner pellets would land together on whatever the blast is centred on.
            let along = (if spread.uniform || shotgun || marksman { self.random.unit().sqrt() } else { self.random.unit() }) * cone;
            let around = self.random.unit() * TAU;
            let heading = view[0] + along * around.cos();
            let pitch = view[1] + along * around.sin();
            self.pellet_counter = self.pellet_counter.wrapping_add(1);
            self.contact_tail += 1;
            let (end, hit) = shoot_capped(eye, heading, pitch, max_range, &target, world);
            Contact { origin: eye, clock: clock * 2, end, counter: self.pellet_counter, tail: self.contact_tail, hit }
        }).collect();
        weapon.clip -= 1;
        self.weapon_action(weapon.item, weapon.item_type,
            Ammo { kind: record::FIRE, counter: 0, clip: weapon.clip, reserve: weapon.reserve }, pellets);
    }

    fn weapon_action(&mut self, item: Id, item_type: Id, mut ammo: Ammo, pellets: Vec<Contact>) {
        self.weapon_sequence += 1;
        self.ammo_counter = self.ammo_counter.wrapping_add(1);
        ammo.counter = self.ammo_counter;
        self.actions.push(Action::Weapon(WeaponUse { sequence: self.weapon_sequence, item, item_type, ammo, pellets,
            windup_ms: self.killstar_windup_ms as i32 }));
    }

    /// Evaluates Purifier continuous fire and difficulty-scaled tactical use of ultimates, abilities and gadgets.
    fn use_utility(&mut self, me: &Me, world: &World, roam: &Roam) {
        let now = me.now;
        if self.try_melee(me, world) { return; }
        self.handle_purifier(me, world);
        self.handle_aegis(me, world);
        self.handle_skill_weapon(me, world);
        self.handle_flash_shield(me, world);
        self.handle_teleport(me, world);
        if me.kit.blocks_fire || self.throw_state.is_some() || self.swing.is_some() || self.reload_until.is_some()
            || !self.traverse.is_empty() || self.slide_left > 0 { return; }
        let forced = self.force_use;
        if forced.is_none() && (now < self.next_utility_check || now < self.next_utility_at) { return; }
        self.next_utility_check = now + 400;

        let (base_chance, min_gap_ms, gap_span_ms, scatter) = match self.tier {
            super::Difficulty::Weak => (0.22, 6500u64, 5500usize, 9.5f32),
            super::Difficulty::Medium => (0.50, 2800, 3200, 6.0),
            super::Difficulty::Strong => (0.82, 900, 1600, 3.8),
        };
        // Personality modulates how proactively this bot deploys utility.
        let trigger_chance = if forced.is_some() { 1.0 } else { (base_chance * (0.75 + 0.50 * self.personality.tactical)).clamp(0.10, 0.95) };
        let floor_pos = [self.position[0], self.position[1] - self.jump_offset, self.position[2]];
        let holding = self.hold.is_some() && self.path.is_empty();
        let on_objective = holding || self.active_objective(me, roam, floor_pos).is_some();

        let (used_ability, used_gadget) = match forced {
            Some(ForceUse::Ultimate) => {
                self.force_use = None;
                (self.try_ultimate(me, world, on_objective, 1.0, true), false)
            }
            Some(ForceUse::Ability) => {
                self.force_use = None;
                (self.try_ability(me, world, roam, floor_pos, on_objective, 1.0, true), false)
            }
            Some(ForceUse::Gadget) => {
                self.force_use = None;
                (false, self.try_gadget(me, world, roam, floor_pos, on_objective, 1.0, scatter, true))
            }
            None => {
                let used_ability = self.try_ultimate(me, world, on_objective, trigger_chance, false)
                    || self.try_ability(me, world, roam, floor_pos, on_objective, trigger_chance, false);
                let used_gadget = !used_ability && now >= self.next_grenade_at
                    && self.try_gadget(me, world, roam, floor_pos, on_objective, trigger_chance, scatter, false);
                (used_ability, used_gadget)
            }
        };
        if used_gadget {
            let (g_min, g_span) = match self.tier {
                super::Difficulty::Weak => (35_000u64, 20_000usize),
                super::Difficulty::Medium => (28_000, 16_000),
                super::Difficulty::Strong => (22_000, 14_000),
            };
            self.next_grenade_at = now + g_min + self.random.below(g_span) as u64;
        }
        if used_ability || used_gadget {
            self.next_utility_at = now + min_gap_ms + self.random.below(gap_span_ms) as u64;
        }
    }

    /// Swings at a target that has been in view for a while, once the bot has reacted to it and turned to face it.
    /// The swing hits a moment after it starts, if the target is still within reach.
    fn try_melee(&mut self, me: &Me, world: &World) -> bool {
        if self.swing.is_some_and(|swing| me.now >= swing.ends_at) {
            self.swing = None;
            self.commands.push(BotCommand::MeleeSwing(false));
        }
        let Some((melee, special)) = me.kit.melee else { return false; };
        let reach = melee.range.min(MELEE_REACH);
        let strikes = match &mut self.swing {
            Some(swing) => {
                if swing.strike_at.is_none_or(|at| me.now < at) { return false; }
                swing.strike_at = None;
                Some(swing.conn)
            }
            None => None,
        };
        if strikes.is_none() && (me.now < self.next_melee_at || self.throw_state.is_some()) { return false; }
        let Some(target) = self.target.filter(|target| target.seen_at == me.now && me.now >= target.ready_at) else { return false; };
        if strikes.map_or(me.now < target.in_view_since + MELEE_SIGHT_MS[self.tier as usize], |conn| conn != target.conn) { return false; }
        let Some(entity) = world.enemies.iter().find(|enemy| enemy.conn == target.conn).and_then(|enemy| enemy.entity) else {
            return false;
        };
        let facing = match self.tier {
            super::Difficulty::Weak => 18_f32,
            super::Difficulty::Medium => 22.,
            super::Difficulty::Strong => 26.,
        }.to_radians();
        let delta = sub(target.position, self.position);
        let reach = if strikes.is_some() { (reach + MELEE_FOLLOW).min(melee.range) } else { reach };
        if flat_length(delta) > reach || delta[1].abs() > MELEE_HEIGHT
            || angle_between(self.heading, delta[0].atan2(delta[2])).abs() > facing { return false; }
        if strikes.is_some() {
            self.commands.push(BotCommand::Melee { target: entity, direction: flat_unit(delta), special });
        } else {
            self.swing = Some(Swing { conn: target.conn, strike_at: Some(me.now + MELEE_STRIKE_MS), ends_at: me.now + MELEE_SWING_MS });
            self.next_melee_at = me.now + melee.interval_ms.max(MELEE_SWING_MS);
            self.next_round = self.next_round.max(self.next_melee_at);
            self.commands.push(BotCommand::MeleeSwing(true));
        }
        true
    }

    fn handle_aegis(&mut self, me: &Me, world: &World) {
        let Some((weapon, area)) = me.kit.area_weapon else { return; };
        if me.now < self.next_round { return; }
        let origin = above(self.position, CHEST_HEIGHT);
        let victim = world.enemies.iter().filter(|e| e.alive && e.in_sight && !e.cloaked).filter_map(|enemy| {
            let impact = above(enemy.position, CHEST_HEIGHT);
            let dist = distance(origin, impact);
            if dist > area.radius { return None; }
            let to = sub(enemy.position, self.position);
            let flat = to[0].hypot(to[2]);
            if flat > 0.25 && angle_between(self.heading, to[0].atan2(to[2])).abs() > 45_f32.to_radians() {
                return None;
            }
            world.collision.is_none_or(|c| !c.blocked(origin, impact, Query::Shot)).then_some((dist, impact))
        }).min_by(|a, b| a.0.total_cmp(&b.0));
        let Some((_, impact)) = victim else { return; };
        let delta = sub(impact, origin);
        let len = dot(delta, delta).sqrt();
        let direction = if len > 1e-4 { delta.map(|axis| axis / len) } else { [self.heading.sin(), 0., self.heading.cos()] };
        self.next_round = me.now + area.interval_ms;
        self.commands.push(BotCommand::ContinuousFire { weapon, firing: true, direction });
    }

    fn set_killstar_firing(&mut self, firing: bool) {
        let current = (firing, firing || self.killstar_windup_ms > 0);
        if self.killstar_fire_state == current { return; }
        let previous = std::mem::replace(&mut self.killstar_fire_state, current);
        self.commands.push(BotCommand::Windup { previous, current });
    }

    fn handle_skill_weapon(&mut self, me: &Me, world: &World) {
        let Some(weapon) = me.kit.skill_weapon else {
            self.killstar_windup_ms = 0;
            self.killstar_updated_at = me.now;
            self.set_killstar_firing(false);
            self.skill_reload_until = None;
            return;
        };
        if let Some(until) = self.skill_reload_until {
            if me.now < until { return; }
            self.skill_reload_until = None;
            let loaded = (weapon.capacity - weapon.clip).min(weapon.reserve);
            if loaded > 0 {
                self.weapon_action(weapon.item, weapon.item_type,
                    Ammo { kind: record::RELOAD, counter: 0, clip: weapon.clip + loaded, reserve: weapon.reserve - loaded }, Vec::new());
            }
            return;
        }
        if weapon.clip <= 0 && !weapon.health_ammo {
            if weapon.hitscan && weapon.reserve > 0 {
                self.skill_reload_until = Some(me.now + weapon.reload_ms);
            }
            return;
        }
        let dt_ms = if self.killstar_updated_at == 0 { 0 } else { me.now.saturating_sub(self.killstar_updated_at).min(200) };
        self.killstar_updated_at = me.now;
        let Some(target) = self.target.filter(|target| target.seen_at == me.now) else {
            if weapon.health_ammo { self.update_killstar_windup(weapon, false, dt_ms); }
            return;
        };
        let origin = above(self.position, EYE_HEIGHT);
        let aim = self.aim_point(&target);
        let range = distance(origin, aim);
        let [heading, pitch] = angles(origin, aim);
        let fire_cone = if weapon.flame.is_some() || weapon.projectile.is_some() { 12f32 } else { 6f32 };
        let aimed = angle_between(self.heading, heading).abs() <= fire_cone.to_radians()
            && (self.pitch - pitch).abs() <= fire_cone.to_radians();
        if weapon.health_ammo {
            let stop_hp = match self.tier {
                super::Difficulty::Weak => 0.08,
                super::Difficulty::Medium => 0.22,
                super::Difficulty::Strong => 0.30,
            };
            if me.health_ratio <= stop_hp {
                self.killstar_cooling = true;
            } else if self.killstar_cooling && me.health_ratio >= 0.72 {
                self.killstar_cooling = false;
            }
            let trigger = !self.killstar_cooling && aimed;
            self.update_killstar_windup(weapon, trigger, dt_ms);
            if !trigger || self.killstar_windup_ms < KILLSTAR_WINDUP_MS {
                return;
            }
        } else {
            self.killstar_windup_ms = 0;
            self.set_killstar_firing(false);
        }
        if me.now < self.next_round || !aimed { return; }
        if let Some(flame) = weapon.flame
            && (!self.purifier_firing || range > flame.radius as f32
                || angle_between(self.heading, heading).abs() > (flame.angle_degrees as f32).to_radians()) {
            return;
        }
        if let Some(projectile) = weapon.projectile {
            if range <= projectile.arming_distance + 2. { return; }
            // Ballistic grenade launchers (M79: mass 1.4, steep arc) have a limited effective range and
            // human-like arc/elevation scatter rather than laser-exact mortar solutions at 28+ m.
            let ballistic = projectile.mass > 0.5;
            if ballistic && range > 20. { return; }
            if self.skill_drawn_at.is_some_and(|drawn| me.now < drawn + 900) { return; }
            if projectile.round_scripts[0] != Id::NULL {
                let to = sub(aim, origin);
                let seconds = range / projectile.speed;
                let grav_scale = if ballistic {
                    let spread = match self.tier {
                        super::Difficulty::Weak => 0.30,
                        super::Difficulty::Medium => 0.22,
                        super::Difficulty::Strong => 0.14,
                    };
                    1.0 + (self.random.unit() * 2. - 1.) * spread
                } else { 1.0 };
                let base_dir = [to[0], to[1] + 0.5 * 9.81 * projectile.mass * grav_scale * seconds * seconds, to[2]];
                let base_norm = dot(base_dir, base_dir).sqrt().max(1e-4);
                let base_yaw = base_dir[0].atan2(base_dir[2]);
                let base_pitch = (base_dir[1] / base_norm).clamp(-1., 1.).asin();
                let (yaw_err_deg, pitch_err_deg) = if ballistic {
                    let dist_scale = (range / 14.).clamp(0.5, 1.8);
                    let (y, p) = match self.tier {
                        super::Difficulty::Weak => (3.8, 5.5),
                        super::Difficulty::Medium => (2.6, 3.8),
                        super::Difficulty::Strong => (1.7, 2.4),
                    };
                    (y * dist_scale, p * dist_scale)
                } else {
                    match self.tier {
                        super::Difficulty::Weak => (2.4, 2.0),
                        super::Difficulty::Medium => (1.5, 1.3),
                        super::Difficulty::Strong => (0.9, 0.8),
                    }
                };
                let yaw = base_yaw + (self.random.unit() * 2. - 1.) * yaw_err_deg.to_radians();
                let pitch = (base_pitch + (self.random.unit() * 2. - 1.) * pitch_err_deg.to_radians()).clamp(-1.35, 1.35);
                let direction = [pitch.cos() * yaw.sin(), pitch.sin(), pitch.cos() * yaw.cos()];
                let instance = self.fresh_client_id(me.conn);
                self.commands.push(BotCommand::SkillRound { script: projectile.round_scripts[0], instance,
                    weapon: weapon.item_type, origin, direction });
                let clip = (weapon.clip - 1).max(0);
                self.weapon_action(weapon.item, weapon.item_type, Ammo { kind: record::FIRE, counter: 0, clip, reserve: 0 }, Vec::new());
                self.next_round = me.now + projectile.interval_ms;
                return;
            }
        }
        // Use the bot's actual view + tier/range-scaled spread instead of snapping to the exact target angle.
        // Hitscan ultimate weapons (Sonar Goggles 5.7) fire with tight ADS-level precision.
        let view = self.view(me.now);
        let base_spread = if weapon.hitscan {
            match self.tier {
                super::Difficulty::Weak => 1.3,
                super::Difficulty::Medium => 0.85,
                super::Difficulty::Strong => 0.50,
            }
        } else {
            match self.tier {
                super::Difficulty::Weak => 2.2,
                super::Difficulty::Medium => 1.6,
                super::Difficulty::Strong => 1.1,
            }
        };
        let range_spread = if weapon.hitscan {
            ((range - 15.) / 25.).clamp(0., 1.2) * 0.6
        } else {
            ((range - 12.) / 18.).clamp(0., 2.0) * 1.3
        };
        let cone = (base_spread + range_spread).to_radians();
        let along = self.random.unit() * cone;
        let around = self.random.unit() * TAU;
        let shot_heading = view[0] + along * around.cos();
        let shot_pitch = view[1] + along * around.sin();
        let (end, hit) = shoot(origin, shot_heading, shot_pitch, &target, world);
        self.pellet_counter = self.pellet_counter.wrapping_add(1);
        self.contact_tail += 1;
        let contact = Contact { origin, clock: me.now * 2, end, counter: self.pellet_counter, tail: self.contact_tail, hit };
        self.next_round = me.now + weapon.interval_ms;
        let clip = (weapon.clip - i32::from(weapon.projectile.is_some() || weapon.flame.is_some() || weapon.hitscan)).max(0);
        let contacts = if weapon.health_ammo {
            // Killstar's native ray starts with a clear segment, then carries the impact as a continuation.
            let first = Contact { end: lerp(origin, end, 0.5), hit: None, ..contact };
            self.contact_tail += 1;
            vec![first, Contact { tail: self.contact_tail, ..contact }]
        } else {
            vec![contact]
        };
        self.weapon_action(weapon.item, weapon.item_type, Ammo { kind: record::FIRE, counter: 0, clip, reserve: weapon.reserve }, contacts);
    }

    fn update_killstar_windup(&mut self, weapon: SkillWeapon, trigger: bool, dt_ms: u64) {
        let previous = self.killstar_windup_ms;
        self.killstar_windup_ms = if trigger {
            (previous + dt_ms).min(KILLSTAR_WINDUP_MS)
        } else {
            previous.saturating_sub(dt_ms)
        };
        self.set_killstar_firing(trigger);
        if self.killstar_windup_ms > 0 || previous > 0 {
            self.weapon_sequence += 1;
            self.actions.push(Action::WeaponWindup { sequence: self.weapon_sequence, item: weapon.item,
                item_type: weapon.item_type, elapsed_ms: self.killstar_windup_ms as i32 });
        }
    }

    /// Manages Cleaner Purifier flamethrower firing when active.
    fn handle_purifier(&mut self, me: &Me, world: &World) {
        let Some(weapon) = me.kit.purifier else {
            self.purifier_firing = false;
            return;
        };
        let now = me.now;
        let eye = above(self.position, EYE_HEIGHT);
        let close_enemy = world.enemies.iter().filter(|e| e.alive && e.in_sight && !e.cloaked)
            .min_by(|a, b| distance(self.position, a.position).total_cmp(&distance(self.position, b.position)))
            .filter(|e| distance(self.position, e.position) <= 10.5);
        let should_fire = close_enemy.is_some_and(|enemy| {
            let to = sub(above(enemy.position, CHEST_HEIGHT), eye);
            let aim_heading = to[0].atan2(to[2]);
            angle_between(self.heading, aim_heading).abs() <= 40f32.to_radians()
        });
        let direction = [self.heading.sin() * self.pitch.cos(), self.pitch.sin(), self.heading.cos() * self.pitch.cos()];
        if should_fire && (!self.purifier_firing || now >= self.purifier_sent_at + 250) {
            self.purifier_firing = true;
            self.purifier_sent_at = now;
            self.commands.push(BotCommand::ContinuousFire { weapon, firing: true, direction });
        } else if !should_fire && self.purifier_firing {
            self.purifier_firing = false;
            self.purifier_sent_at = now;
            self.commands.push(BotCommand::ContinuousFire { weapon, firing: false, direction });
        }
    }

    /// Whether the bot knows where a living enemy is: in sight, seen moments ago or shooting at it. Scans and
    /// cloaks may also count enemies it only expects nearby.
    fn knows(&self, me: &Me, enemy: &Soldier) -> bool {
        if !enemy.alive { return false; }
        if enemy.cloaked {
            return self.cloak_pings.get(&enemy.conn).is_some_and(|p| p.ping_at > 0 && me.now < p.ping_at + 1200)
                || me.attackers.contains(&enemy.conn);
        }
        enemy.in_sight || self.spotted.contains_key(&enemy.conn) || me.attackers.contains(&enemy.conn)
    }

    fn try_ultimate(&mut self, me: &Me, world: &World, on_objective: bool, chance: f32, forced: bool) -> bool {
        let Some((item, item_type)) = me.kit.ultimate else { return false };
        let Some(mechanic) = content::get().ability(item_type).and_then(|a| a.mechanic) else { return false };
        let enemies_within = |range: f32| world.enemies.iter().filter(|e| self.knows(me, e) && distance(self.position, e.position) <= range).count();
        let any_within = |range: f32| world.enemies.iter().filter(|e| e.alive && !e.cloaked && distance(self.position, e.position) <= range).count();
        let visible_within = |range: f32| world.enemies.iter().filter(|e| e.alive && e.in_sight && !e.cloaked && distance(self.position, e.position) <= range).count();
        let hurt_allies_near = |range: f32| me.hurt_allies.iter().filter(|&&(pos, _)| distance(self.position, pos) <= range).count();
        let devices_near = |range: f32| me.hostile_devices.iter().filter(|d| distance(self.position, d.position) <= range).count();

        let (should_use, start) = match mechanic {
            Mechanic::DeployedField(field) => {
                let good = match field.effect {
                    FieldEffect::Healing { .. } => {
                        // Medico Supremo: save self at low HP, heal hurt teammates, or anchor a contested fight.
                        me.health_ratio < 0.60
                            || (enemies_within(20.) >= 1 && (hurt_allies_near(10.) >= 1 || on_objective))
                    }
                    FieldEffect::Lockout { .. } => {
                        // Lockout EMP sweep: disrupt nearby enemies, shields/Aegis or hostile devices.
                        let shielded_near = world.enemies.iter().any(|e| e.alive && (e.aegis || e.shield_part.is_some()) && distance(self.position, e.position) <= 22.);
                        let min_enemies = if self.tier == super::Difficulty::Strong { 2 } else { 1 };
                        shielded_near || devices_near(20.) >= 1 || enemies_within(20.) >= min_enemies
                    }
                    FieldEffect::Damage { .. } | FieldEffect::Timed { .. } => {
                        enemies_within(18.) >= 1 || (on_objective && enemies_within(26.) >= 1)
                    }
                    FieldEffect::Shield { .. } | FieldEffect::ShockPunch { .. } => visible_within(18.) >= 1,
                };
                (good, ([field.deploy_script, field.equip_script, field.equip_script], field.flags))
            }
            Mechanic::EquippedTimed(timed) => {
                let good = if timed.health_ammo.is_some() {
                    me.health_ratio >= 0.55 && visible_within(40.) >= 1
                } else if timed.flame.is_some() {
                    // Purifier: pop when enemies are in close-to-mid range.
                    enemies_within(14.) >= 1
                } else if timed.object.is_some() {
                    // Aegis dome: pop when taking fire, pushing objective, or facing enemies.
                    visible_within(22.) >= 1 && (me.health_ratio < 0.80 || on_objective || enemies_within(20.) >= 2 || self.tier == super::Difficulty::Weak)
                } else {
                    // Sonar Goggles / Eagle Vision / etc.: pop when enemies are nearby.
                    any_within(36.) >= 1
                };
                (good, ([timed.equip_script, timed.equip_script, Id::NULL], 0))
            }
            Mechanic::FlashShield(config) => {
                let good = visible_within(18.) >= 1 || (on_objective && enemies_within(20.) >= 1);
                (good, ([config.deploy_script, config.equip_script, config.equip_script], config.flags))
            }
            _ => return false,
        };
        if (!forced && !should_use) || (!forced && !self.random.chance(chance)) { return false; }
        let instance = self.fresh_client_id(me.conn);
        self.ultimate_instance = instance;
        if matches!(mechanic, Mechanic::EquippedTimed(_)) {
            self.equip(item);
            if self.aiming { self.set_aim(false); }
            // Prevent firing or ADSing the previously held weapon on the activation tick before the server applies SkillStart.
            self.weapon_ready_at = self.weapon_ready_at.max(me.now + 350);
        } else if matches!(mechanic, Mechanic::DeployedField(_)) {
            if self.aiming { self.set_aim(false); }
            self.weapon_ready_at = self.weapon_ready_at.max(me.now + 500);
        }
        if let Mechanic::DeployedField(field) = mechanic && field.spawn_position.is_some() {
            let facing = [self.heading.sin(), 0., self.heading.cos()];
            self.commands.push(BotCommand::SkillStartPlaced {
                scripts: start.0, instance, flags: start.1, weapon: item_type, position: self.position, facing,
            });
        } else {
            self.commands.push(BotCommand::SkillStart { scripts: start.0, instance, flags: start.1 });
        }
        true
    }

    /// Flash Shield: the graph flashes on an unaimed trigger press (its network-synced `ShootPressed` listener),
    /// and the 93R counts only aimed rounds. The bot flashes enemies in the cone and aims the sidearm otherwise.
    fn handle_flash_shield(&mut self, me: &Me, world: &World) {
        let Some(shield) = me.kit.flash_shield else { return; };
        let in_cone = world.enemies.iter().any(|enemy| enemy.alive && enemy.in_sight
            && shield.flash.in_cone(self.position, self.heading, enemy.position));
        if shield.can_flash && in_cone {
            if self.aiming { self.set_aim(false); }
            self.commands.push(BotCommand::NodeFinished { instance: shield.instance, node: super::super::skills::flash_shield::FLASH_SHOOT_LISTENER_NODE });
            return;
        }
        let engaged = self.target.is_some_and(|target| target.seen_at == me.now);
        if engaged != self.aiming { self.set_aim(engaged); }
    }

    fn set_aim(&mut self, aiming: bool) {
        self.aiming = aiming;
        self.commands.push(BotCommand::Aim(aiming));
    }

    /// Ultra008: its equip graph asks the server to validate the soldier under the crosshair; the server then moves
    /// the user to the target and lands the strike.
    fn handle_teleport(&mut self, me: &Me, world: &World) {
        let Some(teleport) = me.kit.teleport else { return; };
        if me.now < self.teleport_asked_at + TELEPORT_RETRY_MS { return; }
        let eye = above(self.position, EYE_HEIGHT);
        let Some(target) = self.target.filter(|target| target.seen_at == me.now) else { return; };
        let Some(enemy) = world.enemies.iter().find(|enemy| enemy.conn == target.conn && enemy.alive) else { return; };
        let Some(entity) = enemy.entity else { return; };
        if distance(eye, enemy.position) > teleport.range { return; }
        self.teleport_asked_at = me.now;
        self.commands.push(BotCommand::ValidateTargets { instance: self.ultimate_instance, node: teleport.validate_node, entity,
            position: above(enemy.position, CHEST_HEIGHT), camera: eye });
    }

    fn try_ability(&mut self, me: &Me, world: &World, roam: &Roam, floor_pos: [f32; 3], on_objective: bool, chance: f32, forced: bool) -> bool {
        let Some((item, item_type)) = me.kit.ability else { return false };
        let Some(mechanic) = content::get().ability(item_type).and_then(|a| a.mechanic) else { return false };
        let enemies_within = |range: f32| world.enemies.iter().filter(|e| self.knows(me, e) && distance(floor_pos, e.position) <= range).count();
        let any_within = |range: f32| world.enemies.iter().filter(|e| e.alive && !e.cloaked && distance(floor_pos, e.position) <= range).count();
        let visible_enemy = world.enemies.iter().filter(|e| e.alive && e.in_sight && !e.cloaked)
            .min_by(|a, b| distance(floor_pos, a.position).total_cmp(&distance(floor_pos, b.position)));
        let hurt_allies_near = |range: f32| me.hurt_allies.iter().filter(|&&(pos, _)| distance(floor_pos, pos) <= range).count();
        let allies_near = |range: f32| world.allies.iter().filter(|&&pos| distance(floor_pos, pos) <= range).count();
        let forward = [self.heading.sin(), 0., self.heading.cos()];

        match mechanic {
            Mechanic::ThrownScript(thrown) => {
                let should_use = if thrown.area_heal.is_some() {
                    // Biovida Boost: heal self when hurt or heal injured teammates.
                    me.health_ratio < 0.72 || hurt_allies_near(8.5) >= 1
                } else if thrown.self_status.is_some() {
                    // Digital Ghillie Suit: cloak to flank or disengage when hurt.
                    !me.kit.cloaked && (me.health_ratio < 0.65 || (visible_enemy.is_none() && any_within(30.) >= 1))
                } else if thrown.pulse.is_some() {
                    // Intel Suit: scan when enemies are nearby (especially behind cover) or approaching an objective.
                    any_within(28.) >= 1 || on_objective
                } else if thrown.firebomb.is_some() {
                    // Firebomb: close-range burst around self.
                    enemies_within(6.8) >= 1
                } else if thrown.direct_damage.is_some() {
                    self.target.is_some_and(|target| target.shooting && !target.device
                        && target.seen_at == me.now && distance(floor_pos, target.position) <= 20.)
                } else {
                    enemies_within(8.) >= 1
                };
                if (!forced && !should_use) || (!forced && !self.random.chance(chance)) { return false; }
                let obj0 = if thrown.direct_damage.is_some() { self.fresh_client_id(me.conn) } else { Id::NULL };
                let obj1 = self.fresh_client_id(me.conn);
                let (windup, recovery) = if thrown.firebomb.is_some() { (FIREBOMB_WINDUP_MS, FIREBOMB_RECOVERY_MS) } else { (400, 350) };
                self.quick_deploy(me, false);
                self.emit_throw_with_timing(me, item, [obj0, obj1], above(floor_pos, 1.0), forward, floor_pos, [0., 1., 0.], -1, 0, 0,
                    windup, 0, recovery);
                true
            }
            Mechanic::DeployedNpc(npc) => {
                let (should_use, place_dir, dist, flight_ms) = if npc.blocking {
                    // Mag Barrier: drop between self and threat or on objective.
                    let threat = visible_enemy.map(|e| e.position).or_else(|| {
                        me.attackers.first().and_then(|&c| world.enemies.iter().find(|e| e.conn == c && e.alive).map(|e| e.position))
                    });
                    let dir = threat.map(|t| flat_unit(sub(t, floor_pos))).unwrap_or(forward);
                    let good = threat.is_some() && (me.health_ratio < 0.85 || !me.attackers.is_empty() || on_objective)
                        || (on_objective && enemies_within(24.) >= 1);
                    (good, dir, 1.8f32, 120i64)
                } else if npc.area_heal.is_some() {
                    // El Remedio: drop healing canister when hurt, ally hurt, or anchoring objective.
                    let good = me.health_ratio < 0.75 || hurt_allies_near(8.5) >= 1
                        || (on_objective && (allies_near(8.) >= 1 || enemies_within(22.) >= 1));
                    (good, forward, 1.2, 140)
                } else if npc.incinerator.is_some() {
                    // Incinerator Drone: launch down a clear lane toward a visible enemy or contested objective.
                    let target = visible_enemy.filter(|e| { let d = distance(floor_pos, e.position); (5. ..=28.).contains(&d) })
                        .map(|e| e.position)
                        .or_else(|| roam.objectives.iter().find(|o| o.contested && distance(floor_pos, o.spot) <= 24.).map(|o| o.spot));
                    if let Some(pos) = target {
                        let dir = flat_unit(sub(pos, floor_pos));
                        let clear = world.collision.is_none_or(|c| c.obstacle(above(floor_pos, 1.2), above([floor_pos[0] + dir[0] * 4., floor_pos[1], floor_pos[2] + dir[2] * 4.], 1.2)).is_none());
                        (clear, dir, 1.0, 100)
                    } else {
                        (false, forward, 1.0, 100)
                    }
                } else if npc.spiderbot.is_some() {
                    // Spiderbot: deploy when enemies are in the area.
                    (enemies_within(32.) >= 1, forward, 1.5, 180)
                } else if npc.catcher.is_some() {
                    // GSK ADS: deploy on objective or near allies/enemies to intercept grenades.
                    (on_objective || (allies_near(10.) >= 1 && enemies_within(25.) >= 1) || enemies_within(18.) >= 1, forward, 1.5, 140)
                } else {
                    (enemies_within(24.) >= 1, forward, 1.5, 150)
                };
                if (!forced && !should_use) || (!forced && !self.random.chance(chance)) { return false; }
                let mut landing = self.clamp_placement(floor_pos, place_dir, dist, world);
                // A client's trajectory ends at the resting device's centre, which a negative spawn height takes back
                // down to the floor (El Remedio rests 0.5 m up and spawns 0.5 m below it).
                landing[1] -= npc.spawn_height.min(0.);
                let obj0 = if npc.trajectory_graph { self.fresh_client_id(me.conn) } else { Id::NULL };
                let obj1 = self.fresh_client_id(me.conn);
                self.emit_throw(me, item, [obj0, obj1], above(floor_pos, 1.2), place_dir, landing, [0., 1., 0.], -1, flight_ms.min(npc.max_flight_ms), 0);
                true
            }
            Mechanic::ShockWire(_) => {
                // GSK Shock Wire: place on objectives or chokepoints when enemies are nearby.
                let should_use = on_objective || (!self.sprinting && enemies_within(18.) >= 1);
                if (!forced && !should_use) || (!forced && !self.random.chance(chance)) { return false; }
                let landing = self.clamp_placement(floor_pos, forward, 2.0, world);
                let obj1 = self.fresh_client_id(me.conn);
                self.emit_throw(me, item, [Id::NULL, obj1], above(floor_pos, 1.1), forward, landing, [0., 1., 0.], -1, 150, 0);
                true
            }
            Mechanic::DeployedField(field) => {
                let raises_blitz_shield = matches!(field.effect, FieldEffect::Shield { .. });
                if raises_blitz_shield && (self.jump_step > 0 || self.slide_left > 0
                    || self.slide_exit_pending || !self.traverse.is_empty()) {
                    if forced { self.force_use = Some(ForceUse::Ability); }
                    return false;
                }
                let should_use = match field.effect {
                    FieldEffect::ShockPunch { .. } => visible_enemy.is_some_and(|enemy| distance(floor_pos, enemy.position) <= 6.),
                    _ => visible_enemy.is_some_and(|e| distance(floor_pos, e.position) <= 16.)
                        || (on_objective && enemies_within(18.) >= 1),
                };
                if (!forced && !should_use) || (!forced && !self.random.chance(chance)) { return false; }
                if raises_blitz_shield {
                    self.blitz_shield = true;
                    self.path.clear();
                }
                if self.aiming { self.set_aim(false); }
                self.weapon_ready_at = self.weapon_ready_at.max(me.now + 500);
                let instance = self.fresh_client_id(me.conn);
                self.commands.push(BotCommand::SkillStart {
                    scripts: [field.deploy_script, field.equip_script, field.equip_script],
                    instance,
                    flags: field.flags,
                });
                true
            }
            Mechanic::EquippedTimed(timed) => {
                // Keep equipped-timed launchers (M79 / Saw Launcher) within realistic medium engagement range
                // and wait through the unholster/deploy animation (~900 ms) before firing the first round.
                if !forced && (!visible_enemy.is_some_and(|enemy| (7. ..=18.).contains(&distance(floor_pos, enemy.position)))
                    || !self.random.chance(chance)) { return false; }
                let instance = self.fresh_client_id(me.conn);
                self.equip(item);
                if self.aiming { self.set_aim(false); }
                self.skill_drawn_at = Some(me.now);
                self.weapon_ready_at = self.weapon_ready_at.max(me.now + 900);
                self.next_round = self.next_round.max(me.now + 900);
                self.commands.push(BotCommand::SkillStart {
                    scripts: [timed.equip_script, timed.equip_script, Id::NULL], instance, flags: 0,
                });
                true
            }
            Mechanic::Hijack(hijack) => {
                // DedSec Hijack: avoid hijacking in the middle of an active gunfight against a visible enemy.
                if !forced && self.target.is_some_and(|t| !t.device && t.seen_at == me.now) { return false; }
                // Only hijack a hostile device within clear line of sight and forward view cone.
                let eye = above(floor_pos, EYE_HEIGHT);
                let max_range = hijack.range.min(25.);
                let candidate = me.hostile_devices.iter()
                    .filter(|d| {
                        if d.entity.is_none() { return false; }
                        let target_pt = d.aim.unwrap_or_else(|| above(d.position, 0.35));
                        if distance(floor_pos, d.position) > max_range { return false; }
                        let bearing = (target_pt[0] - floor_pos[0]).atan2(target_pt[2] - floor_pos[2]);
                        if angle_between(self.heading, bearing).abs() > 60_f32.to_radians() { return false; }
                        world.collision.is_none_or(|c| !c.blocked(eye, target_pt, super::super::collision::Query::Sight))
                    })
                    .min_by(|a, b| distance(floor_pos, a.position).total_cmp(&distance(floor_pos, b.position)));
                let Some(device) = candidate else { return false };
                let Some(entity) = device.entity else { return false };
                if !forced && !self.random.chance(chance) { return false; }
                // Play the QuickDeploy arm animation for observers and lock ADS/firing during the hijack cast.
                self.quick_deploy(me, false);
                if self.aiming { self.set_aim(false); }
                self.weapon_ready_at = self.weapon_ready_at.max(me.now + 700);
                self.next_round = self.next_round.max(me.now + 700);
                let instance = self.fresh_client_id(me.conn);
                self.commands.push(BotCommand::SkillStart {
                    scripts: [hijack.equip_script, hijack.equip_script, Id::NULL],
                    instance,
                    flags: 0,
                });
                self.commands.push(BotCommand::ValidateTargets {
                    instance,
                    node: hijack.validate_node,
                    entity,
                    position: device.position,
                    camera: eye,
                });
                true
            }
            _ => false,
        }
    }

    fn try_gadget(&mut self, me: &Me, world: &World, roam: &Roam, floor_pos: [f32; 3], on_objective: bool, chance: f32, scatter: f32, forced: bool) -> bool {
        let Some((item, item_type)) = me.kit.gadget else { return false };
        let Some(Mechanic::ThrownImpact(grenade)) = content::get().ability(item_type).and_then(|g| g.mechanic) else { return false };
        let eye = above(floor_pos, EYE_HEIGHT);
        let forward = [self.heading.sin(), 0., self.heading.cos()];
        let fallback_dest = [floor_pos[0] + forward[0] * 10., floor_pos[1], floor_pos[2] + forward[2] * 10.];

        match grenade.effect {
            GrenadeEffect::Mine(_) => {
                // Proximity Mine: place on objectives or chokepoints when enemies are nearby.
                let enemies_near = world.enemies.iter().any(|e| e.alive && distance(floor_pos, e.position) <= 28.);
                let should_use = on_objective || (enemies_near && !self.sprinting && self.target.is_none());
                if !forced && (!should_use || !self.random.chance(chance * 0.25)) { return false; }
                let landing = self.clamp_placement(floor_pos, forward, 1.5, world);
                let obj0 = self.fresh_client_id(me.conn);
                let obj1 = self.fresh_client_id(me.conn);
                self.emit_throw_with_timing(me, item, [obj0, obj1], above(floor_pos, 1.1), forward, landing, [0., 1., 0.], -1, 180, grenade.variant,
                    100 + grenade.draw_ms, 0, grenade.deploy_ms);
                true
            }
            GrenadeEffect::Smoke(_) => {
                // Smoke Grenade: only a hurt bot cuts the sightline of an enemy pressing it, and only where the cloud
                // takes nobody's view: never at an objective or near a teammate. Rare, with a long gap per bot.
                let hurt_and_pressed = me.health_ratio < 0.45 && self.target.is_some_and(|t| t.seen_at == me.now);
                let dest = if hurt_and_pressed {
                    let target = self.target.unwrap().position;
                    let range = distance(floor_pos, target);
                    (12. ..=26.).contains(&range).then(|| lerp(floor_pos, target, 0.5))
                } else { None }.or(forced.then_some(fallback_dest));
                let Some(dest) = dest else { return false };
                if !forced {
                    if me.now < self.next_smoke_at || on_objective || !self.random.chance(chance * 0.15) { return false; }
                    // Aim at a point along the way; its cloud must clear every objective and teammate.
                    let blocks_objective = roam.objectives.iter().any(|o| distance(o.spot, dest) < SMOKE_OBJECTIVE_CLEARANCE
                        || distance(o.spot, floor_pos) < SMOKE_OBJECTIVE_CLEARANCE);
                    let blocks_ally = world.allies.iter().any(|a| distance(*a, dest) < SMOKE_ALLY_CLEARANCE
                        || distance_to_segment(*a, floor_pos, dest) < 4.);
                    if blocks_objective || blocks_ally { return false; }
                }
                let thrown = self.throw_projectile_gadget(me, item, grenade, eye, dest, scatter, world);
                if thrown { self.next_smoke_at = me.now + SMOKE_GAP_MS.0 + self.random.below(SMOKE_GAP_MS.1) as u64; }
                thrown
            }
            GrenadeEffect::Emp { .. } => {
                // EMP Grenade: prioritize hostile devices, shielded/Aegis enemies, or enemy clusters.
                let device_target = me.hostile_devices.iter()
                    .filter(|d| (5. ..=24.).contains(&distance(floor_pos, d.position)))
                    .min_by(|a, b| distance(floor_pos, a.position).total_cmp(&distance(floor_pos, b.position)))
                    .map(|d| d.position);
                let shield_target = world.enemies.iter()
                    .filter(|e| e.alive && (e.aegis || e.shield_part.is_some()) && (5. ..=24.).contains(&distance(floor_pos, e.position)))
                    .min_by(|a, b| distance(floor_pos, a.position).total_cmp(&distance(floor_pos, b.position)))
                    .map(|e| e.position);
                let enemy_target = self.grenade_target(me, world, roam, floor_pos, 6., 23.);
                let Some(dest) = device_target.or(shield_target).or(enemy_target).or(forced.then_some(fallback_dest)) else { return false };
                let scale = match self.tier { super::Difficulty::Weak => 0.06, super::Difficulty::Medium => 0.12, super::Difficulty::Strong => 0.18 };
                let emp_chance = if device_target.is_some() || shield_target.is_some() { (chance * scale * 2.0).min(0.45) } else { chance * scale };
                if !forced && !self.random.chance(emp_chance) { return false; }
                self.throw_projectile_gadget(me, item, grenade, eye, dest, scatter, world)
            }
            GrenadeEffect::Flash(_) => {
                // Flashbang: blind enemy in medium range before pushing or during duel.
                let Some(dest) = self.grenade_target(me, world, roam, floor_pos, 7., 22.).or(forced.then_some(fallback_dest)) else { return false };
                let scale = match self.tier { super::Difficulty::Weak => 0.05, super::Difficulty::Medium => 0.11, super::Difficulty::Strong => 0.18 };
                if !forced && !self.random.chance(chance * scale) { return false; }
                self.throw_projectile_gadget(me, item, grenade, eye, dest, scatter, world)
            }
            GrenadeEffect::Blast => {
                // Frag / Sticky: flush enemy behind cover, bombard contested objective, or finish duel.
                let Some(dest) = self.grenade_target(me, world, roam, floor_pos, 7., 26.).or(forced.then_some(fallback_dest)) else { return false };
                let scale = match self.tier { super::Difficulty::Weak => 0.05, super::Difficulty::Medium => 0.11, super::Difficulty::Strong => 0.18 };
                if !forced && !self.random.chance(chance * scale) { return false; }
                self.throw_projectile_gadget(me, item, grenade, eye, dest, scatter, world)
            }
            GrenadeEffect::C4(_) => false,
        }
    }

    /// Picks a tactical grenade destination: enemy behind cover (Medium/Strong), contested objective, or visible enemy.
    fn grenade_target(&mut self, me: &Me, world: &World, roam: &Roam, floor_pos: [f32; 3], min_range: f32, max_range: f32) -> Option<[f32; 3]> {
        // Medium/Strong bots love flushing an enemy who just ducked behind cover.
        if self.tier != super::Difficulty::Weak
            && let Some(target) = self.target
            && target.seen_at < me.now
            && (min_range..=max_range).contains(&distance(floor_pos, target.position))
        {
            return Some(target.position);
        }
        // Contested or enemy-held objective with enemies near it.
        if let Some(obj) = roam.objectives.iter().find(|o| {
            (o.contested || o.captor.is_some_and(|c| Some(c) != me.team))
                && (min_range..=max_range).contains(&distance(floor_pos, o.spot))
        }) {
            return Some(obj.spot);
        }
        // Visible enemy in range.
        let enemy = world.enemies.iter()
            .filter(|e| e.alive && e.in_sight && (min_range..=max_range).contains(&distance(floor_pos, e.position)))
            .min_by(|a, b| distance(floor_pos, a.position).total_cmp(&distance(floor_pos, b.position)))?;
        let mut aim = enemy.position;
        if let Some(target) = self.target.filter(|target| target.conn == enemy.conn && target.seen_at == me.now) {
            let lead = match self.tier {
                super::Difficulty::Weak => 0.,
                super::Difficulty::Medium => self.random.unit() * 0.30,
                super::Difficulty::Strong => 0.15 + self.random.unit() * 0.30,
            };
            let travel = (0.4 + distance(floor_pos, aim) / 18.) * lead;
            let speed = flat_length(target.velocity).max(7.);
            for axis in [0, 2] { aim[axis] += target.velocity[axis] * (7. / speed) * travel; }
        }
        Some(aim)
    }

    fn throw_projectile_gadget(&mut self, me: &Me, item: Id, grenade: content::ThrownImpact, eye: [f32; 3], dest: [f32; 3], scatter: f32, world: &World) -> bool {
        let angle = self.random.unit() * TAU;
        let range_scale = (flat_length(sub(dest, eye)) / 14.).clamp(0.85, 1.7);
        let offset = self.random.unit().sqrt() * scatter * range_scale;
        let dest = [dest[0] + angle.sin() * offset, dest[1], dest[2] + angle.cos() * offset];
        let Some((landing, direction, flight_ms)) = gadget_trajectory(eye, dest, world) else { return false; };
        let fuse_ms = self.gadget_fuse(grenade, flight_ms);
        let cook_ms = if grenade.can_be_cooked && fuse_ms >= 0 { (grenade.max_fuse_ms - fuse_ms).max(0) as u64 } else { 0 };
        let obj0 = self.fresh_client_id(me.conn);
        let obj1 = self.fresh_client_id(me.conn);
        // Gadgets holster the current weapon (100 ms), play their authored draw time, and hold any cook time before release.
        self.emit_throw_with_timing(me, item, [obj0, obj1], eye, direction, landing, [0., 1., 0.], fuse_ms, flight_ms, grenade.variant,
            100 + grenade.draw_ms + cook_ms, cook_ms, grenade.deploy_ms);
        true
    }

    fn gadget_fuse(&self, grenade: content::ThrownImpact, flight_ms: i64) -> i64 {
        match grenade.detonation {
            Detonation::Impact | Detonation::Triggered => -1,
            Detonation::FuseAfterImpact => grenade.max_fuse_ms,
            Detonation::Fuse if !grenade.can_be_cooked => grenade.max_fuse_ms,
            Detonation::Fuse => match self.tier {
                super::Difficulty::Strong => (flight_ms + 1350).max(1600).min(grenade.max_fuse_ms),
                super::Difficulty::Medium => (flight_ms + 1900).max(2100).min(grenade.max_fuse_ms),
                super::Difficulty::Weak => grenade.max_fuse_ms,
            },
        }
    }

    /// Places a short-range deployable in front of the bot without clipping through a nearby wall.
    fn clamp_placement(&self, floor_pos: [f32; 3], dir: [f32; 3], dist: f32, world: &World) -> [f32; 3] {
        let mut target = [floor_pos[0] + dir[0] * dist, floor_pos[1], floor_pos[2] + dir[2] * dist];
        if let Some(hit) = world.collision.and_then(|c| c.obstacle(above(floor_pos, 0.8), above(target, 0.8))) {
            let safe = (distance(floor_pos, hit) - 0.5).max(0.4);
            target = [floor_pos[0] + dir[0] * safe, floor_pos[1], floor_pos[2] + dir[2] * safe];
        }
        world.navigation.and_then(|n| n.snap(target)).unwrap_or(target)
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_throw(&mut self, me: &Me, item: Id, object_ids: [Id; 2], origin: [f32; 3], direction: [f32; 3],
        landing: [f32; 3], normal: [f32; 3], fuse_ms: i64, flight_ms: i64, variant: u8) {
        self.emit_throw_with_timing(me, item, object_ids, origin, direction, landing, normal, fuse_ms, flight_ms, variant, 400, 0, 350);
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_throw_with_timing(&mut self, me: &Me, item: Id, object_ids: [Id; 2], origin: [f32; 3], direction: [f32; 3],
        landing: [f32; 3], normal: [f32; 3], fuse_ms: i64, flight_ms: i64, variant: u8,
        windup_ms: u64, cook_ms: u64, recovery_ms: u64) {
        self.throw_sequence += 1;
        self.throw_counter = self.throw_counter.wrapping_add(1).max(1);
        let throw = BotThrow {
            sequence: self.throw_sequence,
            item,
            object_ids,
            origin,
            direction,
            landing,
            landing_rotation: [0.; 3],
            normal,
            started_at: (me.now * 2) as i64,
            fuse_ms,
            flight_ms,
            variant,
            counter: self.throw_counter,
        };
        self.equip(item);
        self.throw_state = Some(ThrowState::Windup { throw, release_at: me.now + windup_ms, position: self.position, cook_ms, recovery_ms });
    }

    /// A dying client drops its held weapon from its hands: its per-weapon `WeaponDrop` fire-event
    /// index (`dropVariant`), no fuse, 1.5 m down to its feet in 390 ms.
    fn drop_weapon(&mut self, me: &Me, item: Id, item_type: Id) {
        let Some(variant) = content::get().drop_variant(item_type) else { return };
        self.throw_sequence += 1;
        self.throw_counter = self.throw_counter.wrapping_add(1).max(1);
        let object_ids = [self.fresh_client_id(me.conn), self.fresh_client_id(me.conn)];
        self.actions.push(Action::Throw(BotThrow { sequence: self.throw_sequence, item, object_ids,
            origin: above(self.position, 1.5), direction: [0., -1., 0.], landing: self.position, landing_rotation: [0.; 3],
            normal: [0., 1., 0.], started_at: (me.now * 2) as i64, fuse_ms: -1, flight_ms: 390,
            variant, counter: self.throw_counter }));
    }

    /// Starts the gesture of an ability thrown from the body, or ends it with the throw.
    fn quick_deploy(&mut self, me: &Me, thrown: bool) {
        let Some(weapon) = &me.weapon else { return };
        self.weapon_sequence += 1;
        self.actions.push(Action::QuickDeploy { sequence: self.weapon_sequence, item: weapon.item, item_type: weapon.item_type, thrown });
    }

    fn equip(&mut self, item: Id) {
        self.equip_sequence += 1;
        self.actions.push(Action::Equip { item, sequence: self.equip_sequence });
    }

    fn advance_throw(&mut self, me: &Me, world: &World) {
        match self.throw_state.take() {
            Some(ThrowState::Windup { mut throw, release_at, position, cook_ms, recovery_ms }) if me.now >= release_at => {
                let ready = [me.kit.ability, me.kit.gadget].into_iter().flatten().find(|(item, _)| *item == throw.item);
                let mut impact = None;
                let mut put_away = None;
                let thrown = throw.item;
                if let Some((_, item_type)) = ready && !me.kit.blocks_fire {
                    let mechanic = content::get().ability(item_type).and_then(|a| a.mechanic);
                    let projectile = match mechanic {
                        Some(Mechanic::ThrownImpact(grenade)) if !matches!(grenade.effect, GrenadeEffect::Mine(_)) => Some(grenade),
                        _ => None,
                    };
                    for (axis, delta) in sub(self.position, position).into_iter().enumerate() {
                        throw.origin[axis] += delta;
                        if projectile.is_none() { throw.landing[axis] += delta; }
                    }
                    throw.started_at = (me.now * 2) as i64;
                    let direct = match mechanic {
                        Some(Mechanic::ThrownScript(thrown)) => thrown.direct_damage,
                        _ => None,
                    };
                    if let Some(direct) = direct {
                        impact = self.aim_blade(&mut throw, direct, world)
                            .map(|hit| (me.now + hit.elapsed_ms as u64, hit));
                        self.actions.push(Action::Throw(throw));
                    } else if let Some(grenade) = projectile {
                        if let Some((landing, direction, flight_ms)) = gadget_trajectory(throw.origin, throw.landing, world) {
                            throw.landing = landing;
                            throw.direction = direction;
                            throw.flight_ms = flight_ms;
                            throw.fuse_ms = if grenade.can_be_cooked {
                                (grenade.max_fuse_ms - cook_ms as i64).max(200)
                            } else {
                                self.gadget_fuse(grenade, flight_ms)
                            };
                            self.actions.push(Action::Throw(throw));
                        }
                    } else {
                        if let Some(Mechanic::DeployedNpc(npc)) = mechanic
                            && npc.align_landing_to_surface {
                            // Bot device trajectories specify a flat landing plane.
                            throw.landing_rotation[0] = throw.direction[0].atan2(throw.direction[2]);
                        }
                        self.actions.push(Action::Throw(throw));
                    }
                    if matches!(mechanic, Some(Mechanic::ThrownScript(_))) { self.quick_deploy(me, true); }
                    if projectile.is_none() && me.kit.ability.is_some_and(|(item, _)| item == thrown) {
                        put_away = Some(thrown);
                    }
                }
                self.throw_state = Some(ThrowState::Recovery { until: me.now + recovery_ms, impact, put_away });
            }
            Some(ThrowState::Recovery { until, mut impact, put_away }) => {
                if impact.as_ref().is_some_and(|(at, _)| me.now >= *at) {
                    self.actions.push(Action::Impact(impact.take().unwrap().1));
                }
                if me.now < until || impact.is_some() || me.kit.blocks_fire {
                    self.throw_state = Some(ThrowState::Recovery { until, impact, put_away });
                } else {
                    // Without the put-away, observers' copies of the soldier keep the ability's draw requested
                    // and replay it, which removes the device they show.
                    if let Some(item) = put_away {
                        self.equip_sequence += 1;
                        self.actions.push(Action::PutAway { item, sequence: self.equip_sequence });
                    }
                    if let Some(weapon) = &me.weapon { self.equip(weapon.item); }
                }
            }
            state => self.throw_state = state,
        }
    }

    fn aim_blade(&mut self, throw: &mut BotThrow, direct: content::DirectDamage, world: &World) -> Option<record::BotImpact> {
        let [heading, pitch] = self.view((throw.started_at / 2) as u64);
        let spread = match self.tier {
            super::Difficulty::Weak => 15_f32,
            super::Difficulty::Medium => 12_f32,
            super::Difficulty::Strong => 9_f32,
        };
        let offset = self.random.unit().sqrt() * spread.to_radians();
        let roll = self.random.unit() * TAU;
        let heading = heading + offset * roll.cos();
        let pitch = pitch + offset * roll.sin();
        throw.direction = [heading.sin() * pitch.cos(), pitch.sin(), heading.cos() * pitch.cos()];
        let end_ms = (20. / direct.speed * 1000.).ceil() as u64;
        let position = |ms| super::super::skills::ballistic::throw_position(
            throw.origin, throw.direction, direct.speed, direct.mass, ms);
        let mut from = throw.origin;
        for ms in (10..end_ms + 10).step_by(10).map(|ms| ms.min(end_ms)) {
            let end = position(ms);
            let length = distance(from, end);
            let direction = sub(end, from).map(|axis| axis / length);
            let wall = world.collision.and_then(|c| c.obstacle(from, end));
            let stop = wall.map_or(length, |hit| distance(from, hit));
            let hit = world.enemies.iter().filter(|enemy| enemy.alive).filter_map(|enemy| {
                let entity = enemy.entity?;
                let along = cylinder_hit(from, direction, enemy.position, SOLDIER_HEIGHT * body_scale(enemy.crouched))?;
                (along < stop).then_some((along, entity))
            }).min_by(|a, b| a.0.total_cmp(&b.0));
            if let Some((along, entity)) = hit {
                throw.landing = std::array::from_fn(|axis| from[axis] + direction[axis] * along);
                let elapsed_ms = ms as i64 - ((length - along) / direct.speed * 1000.).round() as i64;
                // Leave time for the matching impact report to arrive on a later bot tick.
                throw.flight_ms = elapsed_ms + 100;
                return Some(record::BotImpact { sequence: throw.sequence, entity, position: throw.landing,
                    started_at: throw.started_at, elapsed_ms });
            }
            if let Some(wall) = wall {
                throw.landing = wall;
                throw.flight_ms = ms as i64;
                return None;
            }
            from = end;
        }
        throw.landing = from;
        throw.flight_ms = end_ms as i64;
        None
    }
}

fn is_marksman(item_type: Id) -> bool {
    content::get().weapon_group(item_type) == Some(WeaponGroup::Rifle)
}

/// The ground cell of `p` for lane bookkeeping.
fn lane_cell(p: [f32; 3]) -> (i32, i32) {
    ((p[0] / LANE_CELL).floor() as i32, (p[2] / LANE_CELL).floor() as i32)
}

/// The cells a route from `from` crosses, sampled every metre.
fn lane_cells(from: [f32; 3], legs: &[Leg]) -> Vec<(i32, i32)> {
    let mut cells = vec![lane_cell(from)];
    let mut at = from;
    for leg in legs {
        let end = leg.end();
        let steps = distance(at, end).ceil().max(1.) as usize;
        for step in 1..=steps {
            let t = step as f32 / steps as f32;
            let cell = lane_cell([at[0] + (end[0] - at[0]) * t, at[1], at[2] + (end[2] - at[2]) * t]);
            if cells.last() != Some(&cell) { cells.push(cell); }
        }
        at = end;
    }
    cells
}

fn route_length(mut cursor: [f32; 3], path: &[Leg]) -> f32 {
    path.iter().map(|leg| {
        let end = leg.end();
        let length = distance(cursor, end);
        cursor = end;
        length
    }).sum()
}

fn route_clearance(point: [f32; 3], mut cursor: [f32; 3], path: &[Leg]) -> f32 {
    let mut nearest = distance(point, cursor);
    for leg in path {
        let end = leg.end();
        let segment = sub(end, cursor);
        let fraction = (dot(sub(point, cursor), segment) / dot(segment, segment).max(1e-6)).clamp(0., 1.);
        nearest = nearest.min(distance(point, lerp(cursor, end, fraction)));
        cursor = end;
    }
    nearest
}

fn gadget_trajectory(eye: [f32; 3], mut landing: [f32; 3], world: &World) -> Option<([f32; 3], [f32; 3], i64)> {
    if let Some(hit) = world.collision.and_then(|c| c.obstacle(eye, above(landing, 0.5))) {
        if distance(eye, hit) < 4.5 { return None; }
        // The device drops on the thrower's side of the wall, not on its face.
        let back = flat_unit(sub(eye, hit));
        landing = [hit[0] + back[0] * 0.5, landing[1].min(hit[1]), hit[2] + back[2] * 0.5];
    }
    // The nearest walkable ground may lie behind a wall; the device stays where it fell then.
    if let Some(snapped) = world.navigation.and_then(|n| n.snap(landing))
        && world.collision.is_none_or(|c| c.obstacle(above(landing, 0.3), above(snapped, 0.3)).is_none()) {
        landing = snapped;
    }
    let flight_ms = (distance(eye, landing) / 18. * 1000.).round().clamp(150., 1600.) as i64;
    let to = sub(above(landing, 0.6), eye);
    let norm = dot(to, to).sqrt().max(1e-4);
    Some((landing, to.map(|axis| axis / norm), flight_ms))
}

fn flat_unit(v: [f32; 3]) -> [f32; 3] {
    let len = flat_length(v);
    if len < 1e-4 { [0., 0., 1.] } else { [v[0] / len, 0., v[2] / len] }
}

/// Distance along unit ray `(origin, direction)` to the surface of a sphere `(center, radius)` when `origin` is outside it.
fn sphere_hit(origin: [f32; 3], direction: [f32; 3], center: [f32; 3], radius: f32) -> Option<f32> {
    let oc = sub(origin, center);
    let c = dot(oc, oc) - radius * radius;
    if c <= 0. { return None; } // Inside the dome: shots are not blocked by its outer wall.
    let b = dot(oc, direction);
    let disc = b * b - c;
    if disc < 0. { return None; }
    let t = -b - disc.sqrt();
    (t > 0.).then_some(t)
}

/// Where a round leaving `eye` along heading and pitch ends: on a wall, hostile Mag Barrier, Phantom Aegis
/// dome, held shield or the target's body.
fn shoot(eye: [f32; 3], heading: f32, pitch: f32, target: &Target, world: &World) -> ([f32; 3], Option<SoldierHit>) {
    shoot_capped(eye, heading, pitch, SHOT_RANGE, target, world)
}

fn shoot_capped(eye: [f32; 3], heading: f32, pitch: f32, max_range: f32, target: &Target, world: &World) -> ([f32; 3], Option<SoldierHit>) {
    let direction = [heading.sin() * pitch.cos(), pitch.sin(), heading.cos() * pitch.cos()];
    let far = std::array::from_fn(|axis| eye[axis] + direction[axis] * max_range);
    let wall = world.collision.and_then(|collision| collision.obstacle(eye, far));
    let mut stop_distance = wall.map_or(max_range, |at| distance(eye, at));
    let mut stop_point = wall.unwrap_or(far);
    // Hostile Mag Barriers stop rounds before any soldier behind them.
    for barrier in world.barriers {
        if let Some((_, dist)) = barrier.hit_segment(eye, far) && dist < stop_distance {
            stop_distance = dist;
            stop_point = std::array::from_fn(|axis| eye[axis] + direction[axis] * dist);
        }
    }
    if let Some(fraction) = zone_crossing(world.spawn_barriers, eye, far) && fraction * max_range < stop_distance {
        stop_distance = fraction * max_range;
        stop_point = std::array::from_fn(|axis| eye[axis] + direction[axis] * stop_distance);
    }
    let covered = world.cover.iter().map(std::slice::from_ref).filter(|&cover| !in_cover(cover, target.position, 0.))
        .filter_map(|cover| cover_crossing(cover, eye, far)).min_by(f32::total_cmp);
    if let Some(fraction) = covered && fraction * max_range < stop_distance {
        stop_distance = fraction * max_range;
        stop_point = std::array::from_fn(|axis| eye[axis] + direction[axis] * stop_distance);
    }
    // Active hostile Phantom Aegis domes stop rounds fired from outside the dome.
    for enemy in world.enemies.iter().filter(|e| e.alive && e.aegis) {
        let center = above(enemy.position, 1.0);
        if let Some(dist) = sphere_hit(eye, direction, center, AEGIS_RADIUS) && dist < stop_distance {
            stop_distance = dist;
            stop_point = std::array::from_fn(|axis| eye[axis] + direction[axis] * dist);
        }
    }
    let soldier = world.enemies.iter().find(|soldier| soldier.conn == target.conn && soldier.alive);
    if let Some(soldier) = soldier && let Some(entity) = soldier.entity
        && let Some(along) = cylinder_hit(eye, direction, soldier.position, SOLDIER_HEIGHT * body_scale(soldier.crouched))
        && along < stop_distance {
        let impact = std::array::from_fn(|axis| eye[axis] + direction[axis] * along);
        // Double-check both Sight and Shot collision to the exact impact point so rounds never clip through thin cover.
        if world.collision.is_some_and(|c| c.blocked(eye, impact, Query::Sight) || c.blocked(eye, impact, Query::Shot)) {
            return (stop_point, None);
        }
        let local: [f32; 3] = sub(impact, soldier.position);
        // A raised Blitz Shield or Flash Shield absorbs frontal hits.
        let part = if let Some(shield) = soldier.shield_part {
            let to_shooter = sub(eye, soldier.position);
            let len = flat_length(to_shooter).max(1e-4);
            let facing_dot = (soldier.heading.sin() * to_shooter[0] + soldier.heading.cos() * to_shooter[2]) / len;
            if facing_dot > 0.15 { shield } else { super::super::damage_feedback::body_part(part_at(local[1] / body_scale(soldier.crouched))) }
        } else {
            super::super::damage_feedback::body_part(part_at(local[1] / body_scale(soldier.crouched)))
        };
        return (impact, Some(SoldierHit { entity, part, local }));
    }
    (stop_point, None)
}

/// The distance along a unit ray at which it enters a soldier's cylinder of this height.
fn cylinder_hit(from: [f32; 3], direction: [f32; 3], feet: [f32; 3], body: f32) -> Option<f32> {
    let (dx, dz) = (from[0] - feet[0], from[2] - feet[2]);
    let a = direction[0] * direction[0] + direction[2] * direction[2];
    let b = 2. * (dx * direction[0] + dz * direction[2]);
    let c = dx * dx + dz * dz - SOLDIER_RADIUS * SOLDIER_RADIUS;
    let height = |t: f32| from[1] + direction[1] * t - feet[1];
    let inside = |t: f32| (0. ..=body).contains(&height(t));
    if a < 1e-6 { return None; }
    let root = b * b - 4. * a * c;
    if root < 0. { return None; }
    let (near, far) = ((-b - root.sqrt()) / (2. * a), (-b + root.sqrt()) / (2. * a));
    if near > 0. && inside(near) { return Some(near); }
    // A steep ray enters through the top of the head.
    if direction[1].abs() > 1e-6 {
        let top = (feet[1] + body - from[1]) / direction[1];
        if top > 0. && top >= near && top <= far { return Some(top); }
    }
    None
}

/// The body part a hit at this height above a standing soldier's feet strikes.
fn part_at(height: f32) -> TargetPart {
    match height {
        h if h >= 1.5 => TargetPart::Head,
        h if h >= 1.15 => TargetPart::UpperBody,
        h if h >= 0.9 => TargetPart::MiddleBody,
        h if h >= 0.7 => TargetPart::LowerBody,
        h if h >= 0.4 => TargetPart::UpperLegs,
        _ => TargetPart::LowerLegs,
    }
}

/// How fast a soldier runs that looks `aside` radians away from where it goes.
fn run_speed(aside: f32) -> f32 {
    let along = if aside.cos() > 0. { RUN_SPEED } else { BACK_SPEED };
    1. / (aside.cos() / along).hypot(aside.sin() / STRAFE_SPEED)
}

/// The spread cone's half angle in radians: the hip-fire spread widened by `blend` of sustained fire, plus the movement
/// spread of `speed` metres per second (the client's weapon spread, `sub_7FF72D897970`).
fn spread_angle(spread: &HipFire, blend: f32, speed: f32) -> f32 {
    let moving = ((speed - spread.movement_threshold) / spread.movement_speed_cap).clamp(0., 1.) * spread.movement;
    (spread.min + (spread.max - spread.min) * blend + moving).to_radians()
}

fn hip_fire(weapon: &Held) -> HipFire {
    weapon.combat.hip_fire.expect("player bot builds carry weapon hip fire")
}

/// Whether `weapon` is a bolt-action sniper rifle (single projectile, < 60 RPM).
fn is_sniper(weapon: &WeaponCombat) -> bool {
    weapon.bullets_per_round == 1 && weapon.rpm < 60.
}

/// Authored reload duration in milliseconds for `weapon` (empty-clip vs tactical), matching real clients.
fn reload_duration_ms(weapon: &Held) -> u64 {
    if weapon.clip <= 0 {
        weapon.combat.empty_reload_ms.or(weapon.combat.reload_ms).unwrap_or(RELOAD_MS)
    } else {
        weapon.combat.reload_ms.unwrap_or(RELOAD_MS)
    }
}

/// The range a bot keeps from its target with this weapon.
fn preferred_range(weapon: Option<&WeaponCombat>) -> f32 {
    match weapon {
        Some(weapon) if weapon.bullets_per_round > 1 => 7.,
        Some(weapon) if weapon.rpm < 120. => 35.,
        _ => 13.,
    }
}

fn angles(from: [f32; 3], to: [f32; 3]) -> [f32; 2] {
    let delta = sub(to, from);
    [delta[0].atan2(delta[2]), delta[1].atan2(flat_length(delta))]
}

/// The signed shortest turn from `from` to `to`.
fn angle_between(from: f32, to: f32) -> f32 {
    (to - from + PI).rem_euclid(TAU) - PI
}

fn above(feet: [f32; 3], height: f32) -> [f32; 3] { [feet[0], feet[1] + height, feet[2]] }

/// Whether overhead map geometry at `feet` is too low for a standing soldier (1.75 m), requiring a slide or crouch.
fn low_ceiling(feet: [f32; 3], world: &World) -> bool {
    world.collision.is_some_and(|c| c.obstacle(above(feet, 0.35), above(feet, 1.75)).is_some())
}
fn add(a: [f32; 3], b: [f32; 3]) -> [f32; 3] { std::array::from_fn(|axis| a[axis] + b[axis]) }
fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] { std::array::from_fn(|axis| a[axis] - b[axis]) }
fn flat_length(v: [f32; 3]) -> f32 { v[0].hypot(v[2]) }
fn lerp(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] { std::array::from_fn(|axis| a[axis] + (b[axis] - a[axis]) * t) }
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 { a[0] * b[0] + a[1] * b[1] + a[2] * b[2] }
/// How far `point` lies from the segment `a`-`b`.
fn distance_to_segment(point: [f32; 3], a: [f32; 3], b: [f32; 3]) -> f32 {
    let ab = sub(b, a);
    let length_squared = ab[0] * ab[0] + ab[1] * ab[1] + ab[2] * ab[2];
    if length_squared <= f32::EPSILON { return distance(point, a); }
    let ap = sub(point, a);
    let t = ((ap[0] * ab[0] + ap[1] * ab[1] + ap[2] * ab[2]) / length_squared).clamp(0., 1.);
    distance(point, lerp(a, b, t))
}

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 { let d = sub(a, b); (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt() }

/// A small xorshift generator; bots need no cryptographic randomness.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    /// Uniform in [0, 1).
    fn unit(&mut self) -> f32 { (self.next() >> 40) as f32 / (1u64 << 24) as f32 }
    fn chance(&mut self, likelihood: f32) -> bool { self.unit() < likelihood }
    fn below(&mut self, count: usize) -> usize { (self.next() % count as u64) as usize }
}

/// Whether a forbidden zone (an enemy spawn room or a closed door) holds `point`.
pub fn zone_holds(zone: &crate::build::SpawnZone, point: [f32; 3]) -> bool {
    zone_contains(zone, point, 0.)
}

fn in_forbidden(zones: &[crate::build::SpawnZone], point: [f32; 3], margin: f32) -> bool {
    zones.iter().any(|zone| zone_contains(zone, point, margin))
}

fn zone_contains(zone: &crate::build::SpawnZone, point: [f32; 3], margin: f32) -> bool {
    if zone.polygon.len() < 3 { return false; }
    // Feet below the room's floor (allowing minor ramp/navmesh tolerance) or at/above its ceiling
    // belong to a different story (e.g. Zoo's upper defender spawn directly above a lower attacker spawn).
    if point[1] < zone.floor - 0.5 || point[1] >= zone.floor + zone.height { return false; }
    let p = [point[0], point[2]];
    if point_in_polygon_2d(p, &zone.polygon) { return true; }
    if margin <= 0. { return false; }
    let limit = margin * margin;
    let n = zone.polygon.len();
    for i in 0..n {
        if dist_sq_point_segment_2d(p, zone.polygon[i], zone.polygon[(i + 1) % n]) <= limit {
            return true;
        }
    }
    false
}

/// Whether the way from `a` to `b` enters a zone or comes within `margin` of one. A soldier inside a zone, or already
/// that near it, may leave; the other zones still stop it.
fn segment_enters_forbidden(zones: &[crate::build::SpawnZone], a: [f32; 3], b: [f32; 3], margin: f32) -> bool {
    let a2 = [a[0], a[2]];
    let b2 = [b[0], b[2]];
    for zone in zones {
        if zone.polygon.len() < 3 || zone_contains(zone, a, 0.) { continue; }
        if zone_contains(zone, b, if zone_contains(zone, a, margin) { 0. } else { margin }) { return true; }
        let y_min = a[1].min(b[1]);
        let y_max = a[1].max(b[1]);
        if y_max < zone.floor - 0.5 || y_min >= zone.floor + zone.height { continue; }
        let n = zone.polygon.len();
        for i in 0..n {
            if segments_intersect_2d(a2, b2, zone.polygon[i], zone.polygon[(i + 1) % n]) {
                return true;
            }
        }
    }
    false
}

fn point_in_polygon_2d(p: [f32; 2], poly: &[[f32; 2]]) -> bool {
    let mut inside = false;
    let mut j = poly.len() - 1;
    for i in 0..poly.len() {
        let (xi, zi) = (poly[i][0], poly[i][1]);
        let (xj, zj) = (poly[j][0], poly[j][1]);
        if ((zi > p[1]) != (zj > p[1])) && (p[0] < (xj - xi) * (p[1] - zi) / (zj - zi + 1e-12) + xi) {
            inside = !inside;
        }
        j = i;
    }
    inside
}

fn dist_sq_point_segment_2d(p: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    let dx = b[0] - a[0];
    let dz = b[1] - a[1];
    let len_sq = dx * dx + dz * dz;
    if len_sq <= 1e-8 { return (p[0] - a[0]).powi(2) + (p[1] - a[1]).powi(2); }
    let t = (((p[0] - a[0]) * dx + (p[1] - a[1]) * dz) / len_sq).clamp(0., 1.);
    (p[0] - (a[0] + dx * t)).powi(2) + (p[1] - (a[1] + dz * t)).powi(2)
}

/// Where along `a` -> `b` (0 to 1) the segment first crosses a zone's outline within the zone's height.
pub(in crate::game) fn zone_crossing(zones: &[crate::build::SpawnZone], a: [f32; 3], b: [f32; 3]) -> Option<f32> {
    let (dx, dz) = (b[0] - a[0], b[2] - a[2]);
    zones.iter().flat_map(|zone| {
        let edges = zone.polygon.iter().zip(zone.polygon.iter().cycle().skip(1));
        edges.filter_map(move |(p, q)| {
            let (ex, ez) = (q[0] - p[0], q[1] - p[1]);
            let denominator = dx * ez - dz * ex;
            if denominator.abs() < 1e-9 { return None; }
            let (px, pz) = (p[0] - a[0], p[1] - a[2]);
            let t = (px * ez - pz * ex) / denominator;
            let u = (px * dz - pz * dx) / denominator;
            let height = a[1] + (b[1] - a[1]) * t;
            ((0. ..=1.).contains(&t) && (0. ..=1.).contains(&u) && (zone.floor - 0.5..zone.floor + zone.height).contains(&height)).then_some(t)
        })
    }).min_by(f32::total_cmp)
}

/// Whether feet at height `y` are level with the body. The payload's path runs up to 1.6 m above the floor.
fn beside_cover(cover: &crate::build::SpawnZone, y: f32) -> bool {
    (cover.floor - 2.5..cover.floor + cover.height).contains(&y)
}

/// Whether feet at `point` stand within `margin` of one of the bodies.
fn in_cover(covers: &[crate::build::SpawnZone], point: [f32; 3], margin: f32) -> bool {
    covers.iter().any(|cover| {
        let p = [point[0], point[2]];
        beside_cover(cover, point[1]) && (point_in_polygon_2d(p, &cover.polygon) || margin > 0.
            && (0..cover.polygon.len()).any(|i| dist_sq_point_segment_2d(p, cover.polygon[i], cover.polygon[(i + 1) % cover.polygon.len()]) <= margin * margin))
    })
}

/// Where along `a` -> `b` (0 to 1) the first body stands in between. A body hides nobody who is inside it: whoever
/// gets in there must stay able to see, shoot and be shot.
pub(in crate::game) fn cover_crossing(covers: &[crate::build::SpawnZone], a: [f32; 3], b: [f32; 3]) -> Option<f32> {
    covers.iter().filter(|cover| [a, b].iter().all(|p| !point_in_polygon_2d([p[0], p[2]], &cover.polygon)))
        .filter_map(|cover| zone_crossing(std::slice::from_ref(cover), a, b)).min_by(f32::total_cmp)
}

/// [`around_cover`] for every body the soldier is level with: the first one in the way decides.
fn around_covers(covers: &[crate::build::SpawnZone], from: [f32; 3], to: [f32; 3], navigation: Option<&Navigation>) -> Option<[f32; 3]> {
    for cover in covers.iter().filter(|cover| beside_cover(cover, from[1])) {
        let way = around_cover(cover, from, to, navigation);
        if way != Some(to) { return way; }
    }
    Some(to)
}

/// Where a soldier at `from` walks next to get to `to` around a body (the payload, a terminal): `to` itself while the way is clear, a corner
/// of the body otherwise, or the way out of it. None means `to` lies in the body and the soldier is as near as it gets.
fn around_cover(cover: &crate::build::SpawnZone, from: [f32; 3], to: [f32; 3], navigation: Option<&Navigation>) -> Option<[f32; 3]> {
    let [a, b, c, _] = cover.polygon[..] else { return Some(to) };
    let half = |p: [f32; 2], q: [f32; 2]| [(q[0] - p[0]) / 2., (q[1] - p[1]) / 2.];
    let (side, along) = (half(a, b), half(b, c));
    let size = [side[0].hypot(side[1]), along[0].hypot(along[1])];
    if size[0] < 1e-3 || size[1] < 1e-3 { return Some(to); }
    let axes = [side.map(|v| v / size[0]), along.map(|v| v / size[1])];
    let centre = [(a[0] + c[0]) / 2., (a[1] + c[1]) / 2.];
    let local = |p: [f32; 3]| axes.map(|axis| (p[0] - centre[0]) * axis[0] + (p[2] - centre[1]) * axis[1]);
    let world = |p: [f32; 2]| {
        let at = [centre[0] + axes[0][0] * p[0] + axes[1][0] * p[1], from[1], centre[1] + axes[0][1] * p[0] + axes[1][1] * p[1]];
        // Beside a wall there may be no room to pass; without navigation every place is fine.
        navigation.map_or(Some(at), |navigation| navigation.snap(at).filter(|&snapped| flat_length(sub(snapped, at)) < 0.4))
    };
    let near = size.map(|half| half + COVER_MARGIN);
    let inside = |p: [f32; 2]| p[0].abs() < near[0] - 1e-3 && p[1].abs() < near[1] - 1e-3;
    // The place just outside the body nearest to `p`.
    let out = |p: [f32; 2]| {
        let edge = size.map(|half| half + COVER_MARGIN + 0.05);
        let mut exits: Vec<_> = (0..2).flat_map(|axis| [-1.0f32, 1.].map(|sign| {
            let mut at = p;
            at[axis] = sign * edge[axis];
            ((at[axis] - p[axis]).abs(), at)
        })).collect();
        exits.sort_by(|a, b| a.0.total_cmp(&b.0));
        exits.into_iter().find_map(|(_, at)| world(at))
    };
    let (start, mut end) = (local(from), local(to));
    if inside(start) { return out(start).or(Some(to)); }
    let mut goal = to;
    if inside(end) {
        let Some(exit) = out(end) else { return Some(to) };
        (goal, end) = (exit, local(exit));
        if flat_length(sub(goal, from)) < 0.15 { return None; }
    }
    let clear = |a: [f32; 2], b: [f32; 2]| {
        let (mut enter, mut leave) = (0.0f32, 1.0f32);
        for axis in 0..2 {
            let (d, limit) = (b[axis] - a[axis], near[axis] - 1e-3);
            if d.abs() < 1e-6 {
                if a[axis].abs() >= limit { return true; }
                continue;
            }
            let (first, second) = ((-limit - a[axis]) / d, (limit - a[axis]) / d);
            enter = enter.max(first.min(second));
            leave = leave.min(first.max(second));
        }
        enter >= leave
    };
    if clear(start, end) { return Some(goal); }
    let length = |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
    let edge = size.map(|half| half + COVER_CORNER);
    let corners = [[-edge[0], -edge[1]], [edge[0], -edge[1]], [edge[0], edge[1]], [-edge[0], edge[1]]];
    let open: Vec<_> = corners.iter().map(|&corner| world(corner)).collect();
    let onward = |index: usize| {
        if clear(corners[index], end) { return length(corners[index], end); }
        [(index + 1) % 4, (index + 3) % 4].into_iter()
            .filter(|&next| open[next].is_some() && clear(corners[next], end))
            .map(|next| length(corners[index], corners[next]) + length(corners[next], end)).fold(f32::INFINITY, f32::min)
    };
    let corner = (0..4).filter(|&index| open[index].is_some() && length(start, corners[index]) > 0.15 && clear(start, corners[index]))
        .map(|index| (length(start, corners[index]) + onward(index), index))
        .filter(|&(cost, _)| cost.is_finite()).min_by(|a, b| a.0.total_cmp(&b.0));
    // Without a way around, walking through it beats standing in front of it for ever.
    Some(corner.and_then(|(_, index)| open[index]).unwrap_or(goal))
}

fn segments_intersect_2d(a: [f32; 2], b: [f32; 2], c: [f32; 2], d: [f32; 2]) -> bool {
    let cross = |o: [f32; 2], u: [f32; 2], v: [f32; 2]| (u[0] - o[0]) * (v[1] - o[1]) - (u[1] - o[1]) * (v[0] - o[0]);
    let d1 = cross(c, d, a);
    let d2 = cross(c, d, b);
    let d3 = cross(a, b, c);
    let d4 = cross(a, b, d);
    ((d1 > 0. && d2 < 0.) || (d1 < 0. && d2 > 0.)) && ((d3 > 0. && d4 < 0.) || (d3 < 0. && d4 > 0.))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn floor() -> Navigation {
        let vertices = vec![[-50., 0., -50.], [50., 0., -50.], [50., 0., 50.], [-50., 0., 50.]];
        Navigation::new(vertices, vec![[0, 1, 2], [0, 2, 3]], Vec::new()).unwrap()
    }

    pub(super) fn me(now: u64) -> Me<'static> {
        Me { conn: 1, team: None, now, alive: true, active: true, incarnation: 1, teleported: false, spawn: Spawn { position: [0.; 3], angle: 0. }, origin: [0.; 3],
            weapon: None, attackers: Vec::new(), health_ratio: 1., kit: BotKit::default(), hurt_allies: Vec::new(), hostile_devices: Vec::new() }
    }

    fn payload() -> crate::build::SpawnZone {
        crate::build::SpawnZone { floor: 0., height: 1.8, polygon: vec![[-0.95, -1.6], [0.95, -1.6], [0.95, 1.6], [-0.95, 1.6]] }
    }

    fn unheld(spot: [f32; 3]) -> Objective {
        Objective { spot, held_by: None, captor: None, contested: false }
    }

    #[test]
    fn the_nearest_bots_of_each_team_take_the_post_and_keep_it() {
        let mut roam = Roam::new(vec![[0.; 3]], Ledges::default());
        roam.set_objectives(vec![unheld([0.; 3]), unheld([0., 0., 20.])]);
        let post = Post { bots: [2, 1], area: None };
        let at = |conn: usize, team, x: f32| (conn, team, [x, 0., 0.]);
        let held = |roam: &Roam| { let mut held: Vec<_> = roam.posted.keys().copied().collect(); held.sort(); held };
        roam.set_post(Some(post.clone()), &[at(1, Team::Alpha, 30.), at(2, Team::Alpha, 10.), at(3, Team::Alpha, 20.), at(4, Team::Bravo, 50.), at(5, Team::Bravo, 40.)]);
        assert_eq!(held(&roam), [2, 3, 5]);
        assert_eq!(roam.objectives_of(1).len(), 1, "the others leave the post alone");
        assert_eq!(roam.objectives_of(2).len(), 2);
        roam.set_post(Some(post.clone()), &[at(1, Team::Alpha, 5.), at(2, Team::Alpha, 10.), at(3, Team::Alpha, 20.), at(4, Team::Bravo, 35.), at(5, Team::Bravo, 40.)]);
        assert_eq!(held(&roam), [2, 3, 5], "a little nearer is no reason to trade places");
        roam.set_post(Some(post), &[at(1, Team::Alpha, 5.), at(3, Team::Alpha, 20.), at(4, Team::Bravo, 5.), at(5, Team::Bravo, 40.)]);
        assert_eq!(held(&roam), [1, 3, 4], "a dead or distant bot is replaced");
        roam.set_post(None, &[]);
        assert!(held(&roam).is_empty() && roam.objectives_of(1).len() == 2);
    }

    #[test]
    fn bots_holding_the_payload_stand_around_it_and_not_inside_each_other() {
        let navigation = floor();
        let payload = payload();
        let mut roam = Roam::new(vec![[0., 0., 30.]], Ledges::default());
        roam.set_objectives(vec![unheld([0.; 3])]);
        let spawn = |conn: usize| [conn as f32 * 0.5, 0., -20.];
        let mut brains: Vec<_> = (1..=4).map(|conn| Brain::new(super::super::Difficulty::Medium, conn as u64)).collect();
        for tick in 0..900u64 {
            let now = 1000 + tick * 33;
            let places: Vec<_> = brains.iter().enumerate().map(|(index, brain)| if tick == 0 { spawn(index + 1) } else { brain.position }).collect();
            let bots: Vec<_> = places.iter().enumerate().map(|(index, &at)| (index + 1, Team::Alpha, at)).collect();
            roam.set_post(Some(Post { bots: [4, 0], area: None }), &bots);
            for (index, brain) in brains.iter_mut().enumerate() {
                let allies: Vec<_> = places.iter().enumerate().filter(|&(other, _)| other != index).map(|(_, &at)| at).collect();
                let world = World { enemies: &[], allies: &allies, barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: std::slice::from_ref(&payload),
                    collision: None, navigation: Some(&navigation) };
                let at = Spawn { position: spawn(index + 1), angle: 0. };
                brain.think(&Me { conn: index + 1, team: Some(Team::Alpha), spawn: at, origin: at.position, ..me(now) }, &world, &mut roam);
                assert!(!in_cover(std::slice::from_ref(&payload), brain.position, 0.2), "bot {} walks through the payload at {:?}", index + 1, brain.position);
            }
            if tick < 400 || tick % 30 != 0 { continue; }
            for (index, brain) in brains.iter().enumerate() {
                assert!(flat_length(brain.position) < 6., "bot {} left the payload for {:?}", index + 1, brain.position);
            }
        }
        for (index, a) in brains.iter().enumerate() {
            for b in &brains[index + 1..] {
                assert!(flat_length(sub(a.position, b.position)) > 0.8, "{:?} and {:?} stand inside each other", a.position, b.position);
            }
        }
    }

    #[test]
    fn a_bot_walks_around_the_payload_and_out_of_its_way() {
        let cover = payload();
        let navigation = floor();
        for (from, to) in [([0.1, 0., -6.], [0., 0., 6.]), ([-5., 0., 0.2], [5., 0., 0.]), ([0.3, 0., 0.4], [0., 0., -8.]), ([2., 0., -3.], [-2., 0., 3.])] {
            let (mut at, mut steps, mut left) = (from, 0, !in_cover(std::slice::from_ref(&cover), from, 0.));
            while distance(at, to) > 0.1 {
                let way = around_cover(&cover, at, to, Some(&navigation)).expect("the goal lies outside");
                let step = sub(way, at);
                at = lerp(at, way, (0.1 / flat_length(step).max(1e-4)).min(1.));
                let inside = in_cover(std::slice::from_ref(&cover), at, COVER_MARGIN - 0.05);
                assert!(!(left && inside), "{from:?} to {to:?} leads through the payload at {at:?}");
                left |= !inside;
                steps += 1;
                assert!(steps < 250, "{from:?} to {to:?} never arrives, stopped at {at:?}");
            }
        }
        // A goal inside it is reached at its side.
        assert_eq!(around_cover(&cover, [1.4, 0., 0.], [0.9, 0., 0.], Some(&navigation)), None);
        // It rolls towards a bot that stands still, which steps aside.
        let mut brain = Brain::new(super::super::Difficulty::Medium, 3);
        let mut roam = Roam::new(vec![], Ledges::default());
        brain.set_control_mode(ControlMode::Hold);
        for tick in 0..60u64 {
            let world = World { enemies: &[], allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[],
                cover: if tick > 10 { std::slice::from_ref(&cover) } else { &[] }, collision: None, navigation: Some(&navigation) };
            brain.think(&me(1000 + tick * 33), &world, &mut roam);
        }
        assert!(!in_cover(std::slice::from_ref(&cover), brain.position, 0.2), "still under the payload at {:?}", brain.position);
    }

    #[test]
    fn a_bot_walks_around_each_of_several_bodies_on_its_own_floor() {
        let navigation = floor();
        let body = |z: f32, floor: f32| crate::build::SpawnZone { floor, height: 2.34,
            polygon: vec![[-0.48, z - 0.48], [0.48, z - 0.48], [0.48, z + 0.48], [-0.48, z + 0.48]] };
        let bodies = [body(-4., 0.), body(4., 0.)];
        let (mut at, to, mut steps) = ([0.1, 0., -9.], [0., 0., 9.], 0);
        while distance(at, to) > 0.1 {
            let way = around_covers(&bodies, at, to, Some(&navigation)).expect("the goal lies outside");
            at = lerp(at, way, (0.1 / flat_length(sub(way, at)).max(1e-4)).min(1.));
            assert!(!in_cover(&bodies, at, COVER_MARGIN - 0.05), "walks through a terminal at {at:?}");
            steps += 1;
            assert!(steps < 250, "never arrives, stopped at {at:?}");
        }
        assert_eq!(around_covers(&[body(0., 6.)], [0., 0., -3.], [0., 0., 3.], Some(&navigation)), Some([0., 0., 3.]), "one storey up is not in the way");
        let sight = |z: f32| cover_crossing(&bodies, [0., 1.6, -9.], [0., 1.2, z]);
        assert!(sight(-6.).is_none() && sight(0.).unwrap() < sight(-3.).unwrap() + 1. && sight(9.).is_some(), "both hide what stands behind them");
    }

    #[test]
    fn strong_teammates_take_separate_staging_routes_while_one_pushes_directly() {
        let navigation = floor();
        let objective = [0., 0., 16.];
        let from = [0., 0., -20.];
        let left = [-14., 0., 13.];
        let right = [14., 0., 13.];
        let mut roam = Roam::new(vec![left, right], Ledges::default());
        let mut player = Me { team: Some(Team::Alpha), ..me(1000) };
        let mut brain = Brain::new(super::super::Difficulty::Strong, 23);
        brain.route_to_objective(&player, &mut roam, &navigation, from, objective, objective);
        assert!(roam.approaches[&player.conn].staging.is_none());
        player.conn = 2;
        brain.route_to_objective(&player, &mut roam, &navigation, from, objective, objective);
        let first = roam.approaches[&2].staging.unwrap();
        assert!(route_clearance(objective, from, &brain.path) > 4.);
        player.conn = 3;
        brain.route_to_objective(&player, &mut roam, &navigation, from, objective, objective);
        let other = roam.approaches[&3].staging.unwrap();
        assert!(first[0] * other[0] < 0.);
        player.conn = 4;
        brain.route_to_objective(&player, &mut roam, &navigation, from, objective, objective);
        assert!(roam.approaches[&4].staging.is_none());
    }

    #[test]
    fn teammates_without_flank_slots_take_the_other_lane_to_an_objective() {
        // A 24 m by 60 m yard of 4 m squares with a 16 m by 36 m block in the middle: a 4 m lane either side.
        let vertices: Vec<[f32; 3]> = (0..16).flat_map(|z| (0..7).map(move |x| [x as f32 * 4., 0., z as f32 * 4.])).collect();
        let mut triangles = Vec::new();
        for z in 0..15 {
            for x in 0..6 {
                if (3..12).contains(&z) && (1..5).contains(&x) { continue; }
                let a = z * 7 + x;
                triangles.extend([[a, a + 1, a + 8], [a, a + 8, a + 7]]);
            }
        }
        let navigation = Navigation::new(vertices, triangles, Vec::new()).unwrap();
        let (from, objective) = ([12., 0., 2.], [12., 0., 58.]);
        let mut roam = Roam::new(Vec::new(), Ledges::default());
        let mut brain = Brain::new(super::super::Difficulty::Weak, 5);
        let side = |path: &[Leg]| {
            let beside: Vec<f32> = path.iter().map(|leg| leg.end()).filter(|p| (14. ..46.).contains(&p[2])).map(|p| p[0]).collect();
            assert!(!beside.is_empty(), "{path:?}");
            beside.iter().all(|&x| x < 4.)
        };
        let mut sides = Vec::new();
        for conn in 1..=2 {
            let player = Me { conn, team: Some(Team::Alpha), ..me(1000) };
            brain.route_to_objective(&player, &mut roam, &navigation, from, objective, objective);
            assert!(roam.approaches[&conn].staging.is_none(), "Weak bots have no flank slots");
            sides.push(side(&brain.path));
        }
        assert_ne!(sides[0], sides[1], "the second bot avoids the first one's lane");
        // A bot of the other team ignores Alpha's lanes and takes the same lane as Alpha's first bot.
        let enemy = Me { conn: 9, team: Some(Team::Bravo), ..me(1000) };
        brain.route_to_objective(&enemy, &mut roam, &navigation, from, objective, objective);
        assert_eq!(side(&brain.path), sides[0]);
    }

    #[test]
    fn without_objectives_anchors_hold_an_angle_and_flankers_come_from_the_side() {
        let navigation = floor();
        let points: Vec<[f32; 3]> = (-12..=12).flat_map(|z| (-12..=12).map(move |x| [x as f32 * 4., 0., z as f32 * 4.])).collect();
        let enemy = [Soldier { conn: 9, entity: Some(Id { low: 9, high: 1 }), position: [0., 0., 30.], heading: 0., alive: true,
            crouched: false, shield_part: None, aegis: false, in_sight: false , cloaked: false}];
        let world = World { enemies: &enemy, allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: Some(&navigation) };
        let from = [0., 0., -30.];
        let player = Me { team: Some(Team::Alpha), ..me(1000) };

        let mut roam = Roam::new(points.clone(), Ledges::default());
        let mut anchor = Brain::new(super::super::Difficulty::Medium, 7);
        anchor.position = from;
        anchor.role = Role::Anchor;
        anchor.skirmish_route(&player, &world, &mut roam, &navigation, from);
        let (spot, _, watch) = anchor.hold.expect("an anchor holds a spot");
        assert_eq!(watch, enemy[0].position);
        assert!(ANCHOR_RANGE.contains(&flat_length(sub(spot, watch))), "{spot:?}");

        let mut roam = Roam::new(points, Ledges::default());
        let mut flanker = Brain::new(super::super::Difficulty::Medium, 7);
        flanker.position = from;
        flanker.role = Role::Flank;
        flanker.skirmish_route(&player, &world, &mut roam, &navigation, from);
        assert!(flanker.path.iter().any(|leg| leg.end()[0].abs() > 10.), "the flanker stages off the line: {:?}", flanker.path);
        let end = flanker.path.last().expect("a route").end();
        assert!(distance(end, enemy[0].position) < 10., "then comes at the enemy: {end:?}");
    }

    #[test]
    fn roaming_teammates_take_separate_lanes() {
        // The yard of `teammates_without_flank_slots_take_the_other_lane_to_an_objective`.
        let vertices: Vec<[f32; 3]> = (0..16).flat_map(|z| (0..7).map(move |x| [x as f32 * 4., 0., z as f32 * 4.])).collect();
        let mut triangles = Vec::new();
        for z in 0..15 {
            for x in 0..6 {
                if (3..12).contains(&z) && (1..5).contains(&x) { continue; }
                let a = z * 7 + x;
                triangles.extend([[a, a + 1, a + 8], [a, a + 8, a + 7]]);
            }
        }
        let navigation = Navigation::new(vertices, triangles, Vec::new()).unwrap();
        let (from, goal) = ([12., 0., 2.], [12., 0., 58.]);
        let mut roam = Roam::new(Vec::new(), Ledges::default());
        let side = |path: &[Leg]| path.iter().map(|leg| leg.end()).filter(|p| (14. ..46.).contains(&p[2])).all(|p| p[0] < 4.);
        for conn in [1, 2, 9] {
            roam.assign_role(conn, if conn == 9 { Team::Bravo } else { Team::Alpha }, [0.; 4]);
        }
        let first = side(&roam.spread_route(true, &navigation, 1, from, goal));
        assert_ne!(side(&roam.spread_route(true, &navigation, 2, from, goal)), first, "a teammate takes the other lane");
        assert_eq!(side(&roam.spread_route(true, &navigation, 9, from, goal)), first, "an enemy ignores Alpha's lanes");
    }

    #[test]
    fn a_bot_melees_only_after_reacting_and_turning_to_face_its_target() {
        let navigation = floor();
        let difficulty = super::super::Difficulty::Strong.values();
        let reacted = 1000 + (difficulty.perception_delay * 1000.) as u64 + MELEE_SIGHT_MS[2];
        // In front of and behind the bot, which faces +z, inside melee range.
        for position in [[0., 0., 1.5], [0., 0., -1.5]] {
            let enemy = [Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position, heading: 0., alive: true,
                crouched: false, shield_part: None, aegis: false, in_sight: true , cloaked: false}];
            let world = World { enemies: &enemy, allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: Some(&navigation) };
            let mut roam = Roam::new(vec![[0., 0., 30.]], Ledges::default());
            let mut brain = Brain::new(super::super::Difficulty::Strong, 42);
            // A Blitz Shield bot: it melees and closes to melee range.
            let kit = BotKit { melee: Some((MeleeCombat { damage: 50., range: 2.5, interval_ms: 800 }, false)), held_shield: true, ..BotKit::default() };
            let mut until = |wanted: fn(&BotCommand) -> bool, from: u64| (0..150u64).map(|tick| from + tick * 33).find(|&now| {
                brain.think(&Me { kit, ..me(now) }, &world, &mut roam);
                brain.take_commands().iter().any(wanted)
            });
            let swing = until(|command| matches!(command, BotCommand::MeleeSwing(true)), 1000).expect("the bot swings once it faces the enemy");
            assert!(swing >= reacted, "swung at {swing} before watching its target until {reacted}");
            let hit = until(|command| matches!(command, BotCommand::Melee { .. }), swing + 33).expect("the swing lands");
            assert!((MELEE_STRIKE_MS..MELEE_STRIKE_MS + 200).contains(&(hit - swing)), "hit {} ms into the swing", hit - swing);
            let end = until(|command| matches!(command, BotCommand::MeleeSwing(false)), hit + 33).expect("the swing ends");
            assert!(end >= swing + MELEE_SWING_MS);
            let to = sub(position, brain.position);
            assert!(angle_between(brain.heading, to[0].atan2(to[2])).abs() <= 26_f32.to_radians());
        }
    }

    #[test]
    fn a_hit_shakes_the_view_and_rounds_but_not_the_aim_and_recovers() {
        let shake = CameraShake { duration_ms: 400, pitch: [[0., 0.], [0.25, 0.02], [0.75, -0.02], [1., 0.]],
            yaw: [[0., 0.], [0.25, 0.01], [0.75, -0.01], [1., 0.]] };
        let mut brain = Brain::new(super::super::Difficulty::Medium, 3);
        brain.heading = 0.5;
        brain.pitch = 0.1;
        brain.flinch(1000, 0.5, shake);
        let [heading, pitch] = brain.view(1100);
        assert!((heading - 0.505).abs() < 1e-6 && (pitch - 0.11).abs() < 1e-6, "half amplitude a quarter in: {heading} {pitch}");
        assert_eq!((brain.heading, brain.pitch), (0.5, 0.1), "the aim itself stays put");
        assert_eq!(brain.view(1400), [0.5, 0.1], "the view is back on the aim when the shake ends");
        let record = brain.record(1100, [0.; 3], [0.; 2], STANDING);
        assert!((record.heading - 0.505).abs() < 1e-6, "observers see the flinch");
        brain.flinch(1500, 0., shake);
        assert_eq!(brain.view(1600), [0.5, 0.1], "out-of-range hits do not flinch");
    }

    #[test]
    fn a_bots_el_remedio_throw_ends_where_a_clients_canister_rests() {
        let el_remedio = Id::from_guid("2736EF8C5E3874D00004E7BEEE0A72DB").unwrap();
        let item = Id { low: 1, high: 2 };
        let mut player = me(1000);
        player.kit.ability = Some((item, el_remedio));
        player.health_ratio = 0.5;
        let world = World { enemies: &[], allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: None };
        let mut brain = Brain::new(super::super::Difficulty::Strong, 3);
        let roam = Roam::new(Vec::new(), Ledges::default());
        assert!(brain.try_ability(&player, &world, &roam, [0.; 3], false, 1., false));
        let Some(ThrowState::Windup { throw, .. }) = &brain.throw_state else { panic!("a thrown canister") };
        assert_eq!(throw.landing[1], 0.5, "the graph spawns the NPC 0.5 m below the trajectory's end, on the floor");
    }

    #[test]
    fn every_bot_factions_ability_has_a_build_and_brain_path() {
        let content = content::get();
        let build = crate::build::season3();
        let world = World { enemies: &[], allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: None };
        let roam = Roam::new(Vec::new(), Ledges::default());
        let devices = [HostileDevice { entity: Some(Id { low: 2, high: 1 }), position: [0., 0., 5.], aim: None, threatening: false }];
        for look in content.bots.allies.profiles.iter().chain(content.bots.heroes.iter().map(|hero| &hero.look)) {
            for &ability in &content.faction(look.faction).unwrap().abilities {
                assert!(build.ability_mechanics.contains(&ability), "{} lacks {}", look.name, ability.to_guid());
                let player = Me { hostile_devices: devices.to_vec(),
                    kit: BotKit { ability: Some((Id { low: 1, high: 2 }, ability)), ..BotKit::default() }, ..me(1000) };
                let mut brain = Brain::new(super::super::Difficulty::Medium, 7);
                assert!(brain.try_ability(&player, &world, &roam, [0.; 3], false, 0., true),
                    "{} cannot use {}", look.name, ability.to_guid());
            }
        }
    }

    #[test]
    fn a_bot_shuriken_throw_can_miss_an_enemy_it_is_looking_at() {
        let shuriken = Id::from_guid("E514ACF964F528D800063CA415DE0130").unwrap();
        let item = Id { low: 1, high: 2 };
        let player = Me { kit: BotKit { ability: Some((item, shuriken)), ..BotKit::default() }, ..me(1000) };
        let Some(Mechanic::ThrownScript(script)) = content::get().ability(shuriken).unwrap().mechanic else { panic!("Shuriken"); };
        let enemy = Soldier { conn: 2, entity: Some(Id { low: 2, high: 1 }), position: [0., 0., 15.], heading: PI,
            alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true , cloaked: false};
        let world = World { enemies: &[enemy], allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[],
            collision: None, navigation: None };
        let roam = Roam::new(Vec::new(), Ledges::default());
        let mut brain = Brain::new(super::super::Difficulty::Medium, 3);
        assert!(brain.try_ability(&player, &world, &roam, [0.; 3], false, 0., true));
        let Some(ThrowState::Windup { throw, .. }) = &brain.throw_state else { panic!("a drawn blade"); };
        let throw = throw.clone();
        let direct = script.direct_damage.unwrap();
        assert_eq!(direct.damage, 100.);
        for (range, expected) in [(6., 15..65), (15., 3..35)] {
            let enemies = [Soldier { position: [0., 0., range], ..enemy }];
            let world = World { enemies: &enemies, ..world };
            let hits = (0..100).filter(|_| brain.aim_blade(&mut throw.clone(), direct, &world).is_some()).count();
            assert!(expected.contains(&hits), "hits on a stationary enemy at {range} m: {hits}/100");
        }
    }

    #[test]
    fn a_medium_bot_draws_and_throws_a_flashbang_within_its_fuse_limit() {
        let flashbang = Id::from_guid("5C421F5C5FCDF5BA0002D89095A8DA37").unwrap();
        let Some(Mechanic::ThrownImpact(grenade)) = content::get().ability(flashbang).unwrap().mechanic else {
            panic!("expected a thrown flashbang");
        };
        let item = Id { low: 1, high: 2 };
        let mut player = me(1000);
        player.kit.gadget = Some((item, flashbang));
        let world = World { enemies: &[], allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: None };
        let mut brain = Brain::new(super::super::Difficulty::Medium, 7);
        assert!(brain.throw_projectile_gadget(&player, item, grenade, [0., 1.5, 0.], [0., 0., 12.], 0., &world));
        assert!(matches!(brain.actions.as_slice(), [Action::Equip { item: drawn, .. }] if *drawn == item));
        brain.actions.clear();
        player.now += 599;
        brain.advance_throw(&player, &world);
        assert!(brain.actions.is_empty());
        player.now += 1;
        brain.advance_throw(&player, &world);
        assert!(matches!(brain.actions.as_slice(), [Action::Throw(throw)]
            if throw.fuse_ms == 1500 && throw.started_at == 3200));
        assert!(matches!(brain.throw_state, Some(ThrowState::Recovery { until: 2100, impact: None, put_away: None })));
    }

    #[test]
    fn bots_respect_authored_gadget_draw_cook_and_deploy_timings() {
        let smoke = Id::from_guid("5C421F5C5FCDF94F0002D8AE59999EB6").unwrap();
        let Some(Mechanic::ThrownImpact(smoke_cfg)) = content::get().ability(smoke).unwrap().mechanic else { panic!("smoke"); };
        let frag = Id::from_guid("5C421F5C5FCDF4600002D876115C6466").unwrap();
        let Some(Mechanic::ThrownImpact(frag_cfg)) = content::get().ability(frag).unwrap().mechanic else { panic!("frag"); };
        let world = World { enemies: &[], allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: None };

        // Smoke grenade: 100 ms holster + 600 ms draw = 700 ms windup, 500 ms deploy recovery.
        let item = Id { low: 1, high: 2 };
        let mut player = me(1000);
        player.kit.gadget = Some((item, smoke));
        let mut brain = Brain::new(super::super::Difficulty::Strong, 7);
        assert!(brain.throw_projectile_gadget(&player, item, smoke_cfg, [0., 1.5, 0.], [0., 0., 12.], 0., &world));
        brain.actions.clear();
        player.now = 1699;
        brain.advance_throw(&player, &world);
        assert!(brain.actions.is_empty(), "smoke must not release before holster + draw time");
        player.now = 1700;
        brain.advance_throw(&player, &world);
        assert!(matches!(brain.actions.as_slice(), [Action::Throw(throw)] if throw.fuse_ms == -1));
        assert!(matches!(brain.throw_state, Some(ThrowState::Recovery { until: 2200, .. })));

        // Strong bot cooking a Frag grenade holds it for holster + draw + cook duration before releasing.
        let mut player = me(1000);
        player.kit.gadget = Some((item, frag));
        let mut brain = Brain::new(super::super::Difficulty::Strong, 7);
        assert!(brain.throw_projectile_gadget(&player, item, frag_cfg, [0., 1.5, 0.], [0., 0., 12.], 0., &world));
        let Some(ThrowState::Windup { release_at, cook_ms, .. }) = brain.throw_state else { panic!("windup"); };
        assert!(cook_ms > 0, "strong bot cooks frag");
        assert_eq!(release_at, 1000 + 100 + frag_cfg.draw_ms + cook_ms);
        brain.actions.clear();
        player.now = release_at - 1;
        brain.advance_throw(&player, &world);
        assert!(brain.actions.is_empty(), "cooked frag must wait through its cook time");
        player.now = release_at;
        brain.advance_throw(&player, &world);
        assert!(matches!(brain.actions.as_slice(), [Action::Throw(throw)] if throw.fuse_ms == (frag_cfg.max_fuse_ms - cook_ms as i64).max(200)));
    }

    #[test]
    fn a_roaming_bot_runs_to_a_waypoint_at_a_players_speed_and_faces_its_way() {
        let navigation = floor();
        let mut roam = Roam::new(vec![[30., 0., 0.]], Ledges::default());
        let world = World { enemies: &[], allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: Some(&navigation) };
        let mut brain = Brain::new(super::super::Difficulty::Medium, 7);
        let mut previous: Option<Record> = None;
        for tick in 0..200u64 {
            for record in brain.think(&me(1000 + tick * 33), &world, &mut roam) {
                if let Some(previous) = &previous {
                    let seconds = (record.clock - previous.clock) as f32 / 1000.;
                    let step = sub(record.offset, previous.offset);
                    assert!(flat_length(step) <= SLIDE_SPEED * seconds + 1e-3, "{step:?} in {seconds} s");
                    assert!(record.sequence == previous.sequence + 1 && record.clock > previous.clock);
                }
                previous = Some(record);
            }
        }
        let last = previous.unwrap();
        assert!((last.offset[0] - 30.).abs() < 0.5 && last.offset[2].abs() < 0.5, "{:?}", last.offset);
        assert_eq!(last.state, STANDING, "it arrived");
        assert!((brain.heading - PI / 2.).abs() < 0.1, "it turned towards +x: {}", brain.heading);
    }

    #[test]
    fn a_bot_mantles_only_where_the_map_has_a_link() {
        // The same 1.8 m wall as below, without the game's link: clients cannot mantle it, so neither do bots.
        let vertices = vec![[-6., 0., -6.], [0., 0., -6.], [0., 0., 6.], [-6., 0., 6.],
            [0.4, 1.8, -6.], [6., 1.8, -6.], [6., 1.8, 6.], [0.4, 1.8, 6.]];
        let navigation = Navigation::new(vertices, vec![[0, 1, 2], [0, 2, 3], [4, 5, 6], [4, 6, 7]], Vec::new()).unwrap();
        let ledges = navigation.ledges(|_, _| true);
        assert!(!ledges.list.is_empty() && ledges.list.iter().all(|ledge| ledge.link.is_none()), "it can still drop down");
        let mut roam = Roam::new(vec![[3., 1.8, 0.]], ledges);
        let world = World { enemies: &[], allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: Some(&navigation) };
        let mut brain = Brain::new(super::super::Difficulty::Medium, 5);
        let at = |now| Me { spawn: Spawn { position: [-3., 0., 0.], angle: PI / 2. }, origin: [-3., 0., 0.], ..me(now) };
        for tick in 0..120u64 {
            for record in brain.think(&at(1000 + tick * 33), &world, &mut roam) {
                assert!(!record.actions.iter().any(|action| matches!(action, Action::Navigation { mantle: Some(_), .. })));
                assert!(record.offset[1].abs() < 1e-3, "it stays on the floor");
            }
        }
    }

    #[test]
    fn a_bot_mantles_onto_a_platform_as_a_client_does() {
        // A floor and, 0.4 m across a wall, a platform 1.8 m higher.
        let vertices = vec![[-6., 0., -6.], [0., 0., -6.], [0., 0., 6.], [-6., 0., 6.],
            [0.4, 1.8, -6.], [6., 1.8, -6.], [6., 1.8, 6.], [0.4, 1.8, 6.]];
        let link = crate::game::navigation::Link { foot: [[-0.4, 0., -1.], [-0.4, 0., 1.]], top: [[0.8, 1.8, -1.], [0.8, 1.8, 1.]] };
        let navigation = Navigation::new(vertices, vec![[0, 1, 2], [0, 2, 3], [4, 5, 6], [4, 6, 7]], vec![link]).unwrap();
        let ledges = navigation.ledges(|_, _| true);
        assert!(!ledges.list.is_empty());
        let mut roam = Roam::new(vec![[3., 1.8, 0.]], ledges);
        let world = World { enemies: &[], allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: Some(&navigation) };
        let mut brain = Brain::new(super::super::Difficulty::Medium, 5);
        let at = |now| Me { spawn: Spawn { position: [-3., 0., 0.], angle: PI / 2. }, origin: [-3., 0., 0.], ..me(now) };
        let mut records = Vec::new();
        for tick in 0..120u64 {
            records.extend(brain.think(&at(1000 + tick * 33), &world, &mut roam));
        }
        let mantle = |record: &Record, started: bool| record.actions.iter().any(|action|
            matches!(action, Action::Navigation { mantle, .. } if mantle.is_some() == started));
        let begin = records.iter().position(|record| mantle(record, true)).expect("it starts a mantle");
        let end = records.iter().position(|record| mantle(record, false)).expect("it ends the mantle");
        assert_eq!(end - begin, MANTLE_RECORDS, "a 1.8 m mantle takes as long as a player's");
        for pair in records[begin..=end].windows(2) {
            assert!(pair[1].offset[1] >= pair[0].offset[1] && pair[1].offset[1] - pair[0].offset[1] < 0.1);
        }
        assert!((records[end].offset[1] - 1.8).abs() < 1e-3, "it stands on the platform");
        assert!((records.last().unwrap().offset[0] - 6.).abs() < 0.5, "and walks on to its goal");
    }

    #[test]
    fn bot_records_keep_a_steady_clock_whatever_the_tick_timing() {
        // Windows timers fire a 33 ms tick after 31 or 47 ms.
        let navigation = floor();
        let mut roam = Roam::new(vec![[0., 0., 30.]], Ledges::default());
        let world = World { enemies: &[], allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: Some(&navigation) };
        let mut brain = Brain::new(super::super::Difficulty::Medium, 3);
        let mut now = 1000;
        let mut records = Vec::new();
        for tick in 0..60 {
            now += if tick % 3 == 2 { 47 } else { 31 };
            let batch = brain.think(&me(now), &world, &mut roam);
            assert!(batch.last().is_none_or(|record| now - record.clock < RECORD_MS), "records keep up with the clock");
            records.extend(batch);
        }
        assert!(records.windows(2).all(|pair| pair[1].clock - pair[0].clock == RECORD_MS));
    }

    #[test]
    fn a_bot_holds_fire_while_it_mantles() {
        let vertices = vec![[-6., 0., -6.], [0., 0., -6.], [0., 0., 6.], [-6., 0., 6.],
            [0.4, 1.8, -6.], [6., 1.8, -6.], [6., 1.8, 6.], [0.4, 1.8, 6.]];
        let link = crate::game::navigation::Link { foot: [[-0.4, 0., -1.], [-0.4, 0., 1.]], top: [[0.8, 1.8, -1.], [0.8, 1.8, 1.]] };
        let navigation = Navigation::new(vertices, vec![[0, 1, 2], [0, 2, 3], [4, 5, 6], [4, 6, 7]], vec![link]).unwrap();
        let mut roam = Roam::new(vec![[3., 1.8, 0.]], navigation.ledges(|_, _| true));
        let item_type = Id::from_guid("6ACD23B05EDFC6A500033109DC46488C").unwrap();
        let combat = &crate::build::season3().combat.weapons[&item_type];
        let enemy = [Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [5., 1.8, 0.], heading: 0., alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true , cloaked: false}];
        let empty = World { enemies: &[], allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: Some(&navigation) };
        let mut brain = Brain::new(super::super::Difficulty::Strong, 5);
        let armed = |now| Me { spawn: Spawn { position: [-3., 0., 0.], angle: PI / 2. }, origin: [-3., 0., 0.],
            weapon: Some(Held { item: Id { low: 3, high: 1 }, item_type, clip: 300, reserve: 900, capacity: 300, combat, bonus: CombatBonus::default() }), ..me(now) };
        let mantle = |record: &Record, started: bool| record.actions.iter().any(|action|
            matches!(action, Action::Navigation { mantle, .. } if mantle.is_some() == started));
        let fires = |record: &Record| record.actions.iter().any(|action| matches!(action, Action::Weapon(shot) if shot.ammo.kind == record::FIRE));
        let mut tick = 0;
        while !brain.think(&armed(1000 + tick * 33), &empty, &mut roam).iter().any(|record| mantle(record, true)) { tick += 1; }
        // An enemy ready to be shot at shows up as the mantle starts.
        let world = World { enemies: &enemy, ..empty };
        let now = 1000 + tick * 33;
        brain.target = Some(Target { conn: 2, since: 0, seen_at: now, in_view_since: 0, position: enemy[0].position, crouched: false, velocity: [0.; 3],
            error: [0.; 2], error_until: u64::MAX, aim_height: CHEST_HEIGHT, shooting: true, ready_at: 0, device: false });
        let mut mantling = true;
        let (mut during, mut after) = (false, false);
        for tick in tick + 1..tick + 120 {
            for record in brain.think(&armed(1000 + tick * 33), &world, &mut roam) {
                if mantling { during |= fires(&record) } else { after |= fires(&record) }
                if mantle(&record, false) { mantling = false; }
            }
        }
        assert!(!mantling && !during, "no round while it mantles");
        assert!(after, "it fires once it stands on top");
    }

    #[test]
    fn a_bot_walks_through_a_door_the_baked_collision_keeps_shut() {
        // The bake keeps spawn doors shut; where a soldier walks is the navigation mesh's to say.
        let navigation = floor();
        let solid = crate::game::collision::Blocks { sight: true, shots: true };
        let collision = Collision::new([([[-50., 0., 5.], [50., 0., 5.], [0., 9., 5.]], solid)]);
        let mut roam = Roam::new(vec![[0., 0., 30.]], Ledges::default());
        let world = World { enemies: &[], allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: Some(&collision), navigation: Some(&navigation) };
        let mut brain = Brain::new(super::super::Difficulty::Medium, 9);
        for tick in 0..240u64 { brain.think(&me(1000 + tick * 33), &world, &mut roam); }
        assert!(brain.position[2] > 15., "the bot stands at {:?}", brain.position);
        assert!(brain.take_stuck(1000 + 240 * 33).is_none());
    }

    #[test]
    fn a_bot_holds_fire_at_an_enemy_beyond_a_spawn_barrier() {
        let navigation = floor();
        let item_type = Id::from_guid("6ACD23B05EDFC6A500033109DC46488C").unwrap();
        let combat = &crate::build::season3().combat.weapons[&item_type];
        let enemy = [Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [0., 0., 40.], heading: 0., alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true , cloaked: false}];
        let barrier = [crate::build::SpawnZone { floor: 0., height: 4., polygon: vec![[-45., -45.], [45., -45.], [45., 30.], [-45., 30.]] }];
        let fires = |spawn_barriers: &[crate::build::SpawnZone]| {
            let world = World { enemies: &enemy, allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers, cover: &[], collision: None, navigation: Some(&navigation) };
            let mut brain = Brain::new(super::super::Difficulty::Medium, 9);
            let mut roam = Roam::new(vec![[0., 0., 30.]], Ledges::default());
            (0..60u64).any(|tick| {
                let now = 1000 + tick * 33;
                let armed = Me { weapon: Some(Held { item: Id { low: 3, high: 1 }, item_type, clip: 30, reserve: 90, capacity: 30, combat, bonus: CombatBonus::default() }), ..me(now) };
                brain.think(&armed, &world, &mut roam).iter()
                    .any(|record| record.actions.iter().any(|action| matches!(action, Action::Weapon(shot) if shot.ammo.kind == record::FIRE)))
            })
        };
        assert!(fires(&[]), "it fires without the barrier");
        assert!(!fires(&barrier), "the barrier would stop its rounds");
    }

    #[test]
    fn a_leashed_bot_picks_goals_near_its_objective() {
        let mut roam = Roam::new(vec![[0., 0., 30.], [0., 0., 200.]], Ledges::default());
        assert!(roam.on_mission([0., 0., 200.], 0.), "without a leash every goal counts");
        roam.set_leash(Some(OBJECTIVE_LEASH));
        assert!(roam.on_mission([0., 0., 200.], 0.), "without an objective neither");
        roam.set_objectives(vec![Objective { spot: [0., 5., 10.], held_by: None, captor: None, contested: false }]);
        assert!(roam.on_mission([0., 0., 30.], 0.) && !roam.on_mission([0., 0., 200.], LEASH_SLACK));
    }

    #[test]
    fn a_bot_fires_at_a_seen_enemy_while_its_aim_still_settles() {
        let navigation = floor();
        let mut roam = Roam::new(vec![[0., 0., 30.]], Ledges::default());
        let item_type = Id::from_guid("6ACD23B05EDFC6A500033109DC46488C").unwrap();
        let combat = &crate::build::season3().combat.weapons[&item_type];
        let enemy = [Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [0., 0., 20.], heading: 0., alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true , cloaked: false}];
        let world = World { enemies: &enemy, allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: Some(&navigation) };
        let mut brain = Brain::new(super::super::Difficulty::Medium, 9);
        let armed = |now| Me { weapon: Some(Held { item: Id { low: 3, high: 1 }, item_type, clip: 30, reserve: 90, capacity: 30, combat, bonus: CombatBonus::default() }), ..me(now) };
        let first = (0..60u64).find(|tick| brain.think(&armed(1000 + tick * 33), &world, &mut roam).iter()
            .any(|record| record.actions.iter().any(|action| matches!(action, Action::Weapon(shot) if shot.ammo.kind == record::FIRE))));
        // Perception delay (0.34 s) + shoot reaction (0.18 s) plus aim settle.
        assert!(first.is_some_and(|tick| (300..=900).contains(&(tick * 33))), "first round after {first:?} ticks");
    }

    #[test]
    fn a_bot_without_an_enemy_in_view_shoots_a_hostile_device_and_turns_to_a_soldier() {
        let navigation = floor();
        let mut roam = Roam::new(vec![[0., 0., 30.]], Ledges::default());
        let item_type = Id::from_guid("6ACD23B05EDFC6A500033109DC46488C").unwrap();
        let combat = &crate::build::season3().combat.weapons[&item_type];
        let aim = [0., 0.6, 15.];
        let turret = vec![HostileDevice { entity: None, position: [0., 0., 15.], aim: Some(aim), threatening: true }];
        let empty = World { enemies: &[], allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: Some(&navigation) };
        let mut brain = Brain::new(super::super::Difficulty::Strong, 9);
        let armed = |now| Me { weapon: Some(Held { item: Id { low: 3, high: 1 }, item_type, clip: 30, reserve: 90, capacity: 30, combat, bonus: CombatBonus::default() }),
            hostile_devices: turret.clone(), ..me(now) };
        let mut rounds = Vec::new();
        for tick in 0..60u64 {
            for record in brain.think(&armed(1000 + tick * 33), &empty, &mut roam) {
                for action in record.actions {
                    if let Action::Weapon(shot) = action && shot.ammo.kind == record::FIRE { rounds.extend(shot.pellets); }
                }
            }
        }
        assert!(brain.target.is_some_and(|target| target.device), "the bot targets the turret");
        assert!(!rounds.is_empty(), "the bot fires at the turret");
        // Rounds leave towards the turret's hitbox, within the bot's spread.
        let towards = rounds.iter().filter(|round| {
            let [heading, _] = angles(round.origin, round.end);
            let [wanted, _] = angles(round.origin, aim);
            angle_between(heading, wanted).abs() < 3f32.to_radians()
        }).count();
        // The bot fires while its aim still settles (as at soldiers), so only some rounds are on target.
        assert!(towards >= 2 && towards * 4 >= rounds.len(), "{towards} of {} rounds head for the turret", rounds.len());
        // A soldier the bot notices takes over from the device.
        let enemy = [Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [2., 0., 12.], heading: 0., alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true , cloaked: false}];
        let world = World { enemies: &enemy, ..empty };
        for tick in 60..90u64 { brain.think(&armed(1000 + tick * 33), &world, &mut roam); }
        assert!(brain.target.is_some_and(|target| !target.device && target.conn == 2));
        // Gone: no device left to shoot.
        let none = |now| Me { hostile_devices: Vec::new(), ..armed(now) };
        for tick in 90..100u64 { brain.think(&none(1000 + tick * 33), &empty, &mut roam); }
        assert!(brain.target.is_none_or(|target| !target.device));
    }

    #[test]
    fn a_strong_bot_shoots_a_much_nearer_turret_before_its_owner_but_a_weak_one_does_not() {
        let navigation = floor();
        let item_type = Id::from_guid("6ACD23B05EDFC6A500033109DC46488C").unwrap();
        let combat = &crate::build::season3().combat.weapons[&item_type];
        let turret = vec![HostileDevice { entity: None, position: [0., 0., 8.], aim: Some([0., 0.4, 8.]), threatening: true }];
        let owner = [Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [1., 0., 30.], heading: 0., alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true , cloaked: false}];
        let world = World { enemies: &owner, allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: Some(&navigation) };
        let target_after = |tier| {
            let mut roam = Roam::new(vec![[0., 0., 40.]], Ledges::default());
            let mut brain = Brain::new(tier, 4);
            let armed = |now| Me { weapon: Some(Held { item: Id { low: 3, high: 1 }, item_type, clip: 30, reserve: 90, capacity: 30, combat, bonus: CombatBonus::default() }),
                hostile_devices: turret.clone(), ..me(now) };
            for tick in 0..45u64 { brain.think(&armed(1000 + tick * 33), &world, &mut roam); }
            brain.target.map(|target| target.device)
        };
        assert_eq!(target_after(super::super::Difficulty::Strong), Some(true));
        assert_eq!(target_after(super::super::Difficulty::Weak), Some(false));
    }

    #[test]
    fn reaction_times_scale_by_difficulty() {
        let navigation = floor();
        let item_type = Id::from_guid("6ACD23B05EDFC6A500033109DC46488C").unwrap();
        let combat = &crate::build::season3().combat.weapons[&item_type];
        let enemy = [Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [0., 0., 20.], heading: 0., alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true , cloaked: false}];
        let world = World { enemies: &enemy, allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: Some(&navigation) };
        let first_shot_ms = |tier| {
            let mut roam = Roam::new(vec![[0., 0., 30.]], Ledges::default());
            let mut brain = Brain::new(tier, 42);
            let armed = |now| Me { weapon: Some(Held { item: Id { low: 3, high: 1 }, item_type, clip: 30, reserve: 90, capacity: 30, combat, bonus: CombatBonus::default() }), ..me(now) };
            (0..90u64).find(|tick| brain.think(&armed(1000 + tick * 33), &world, &mut roam).iter()
                .any(|record| record.actions.iter().any(|action| matches!(action, Action::Weapon(shot) if shot.ammo.kind == record::FIRE))))
                .map(|t| t * 33).expect("bot fires")
        };
        let (strong, medium, weak) = (
            first_shot_ms(super::super::Difficulty::Strong),
            first_shot_ms(super::super::Difficulty::Medium),
            first_shot_ms(super::super::Difficulty::Weak),
        );
        assert!(strong < medium && medium < weak, "expected strong ({strong}ms) < medium ({medium}ms) < weak ({weak}ms)");
    }

    /// `player_weapon_bc_assaultrifle_m4a1_02`.
    const M4A1: Id = Id { low: 0x6ACD23B05EDFC6A5, high: 0x00033109DC46488C };

    #[test]
    fn hip_fire_spread_widens_with_sustained_fire_and_movement() {
        let m4a1 = crate::build::season3().combat.weapons[&M4A1].hip_fire.unwrap();
        assert!((spread_angle(&m4a1, 0., 0.).to_degrees() - 4.1).abs() < 1e-3, "settled");
        assert!((spread_angle(&m4a1, 1., 0.).to_degrees() - 6.8).abs() < 1e-3, "after sustained fire");
        assert!((spread_angle(&m4a1, 0., RUN_SPEED).to_degrees() - (4.1 + (RUN_SPEED - 0.85) / 10. * 8.)).abs() < 1e-3, "running");
    }

    #[test]
    fn a_settled_bot_at_twenty_metres_misses_some_rounds() {
        let (item_type, combat) = (M4A1, &crate::build::season3().combat.weapons[&M4A1]);
        let enemy = [Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [0., 0., 20.], heading: 0., alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true , cloaked: false}];
        let world = World { enemies: &enemy, allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: None };
        let mut brain = Brain::new(super::super::Difficulty::Medium, 9);
        let armed = |now| Me { weapon: Some(Held { item: Id { low: 3, high: 1 }, item_type, clip: 1000, reserve: 0, capacity: 1000, combat, bonus: CombatBonus::default() }), ..me(now) };
        let mut roam = Roam::new(Vec::new(), Ledges::default());
        let (mut hits, mut rounds) = (0, 0);
        for tick in 0..600u64 {
            for record in brain.think(&armed(1000 + tick * 33), &world, &mut roam) {
                for action in &record.actions {
                    let Action::Weapon(shot) = action else { continue };
                    rounds += shot.pellets.len();
                    hits += shot.pellets.iter().filter(|pellet| pellet.hit.is_some()).count();
                }
            }
        }
        let share = hits as f32 / rounds as f32;
        assert!(rounds > 100 && (0.5..1.0).contains(&share), "{hits} of {rounds} rounds hit");
    }

    #[test]
    fn a_dead_bot_sends_its_dying_action_once() {
        let world = World { enemies: &[], allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: None };
        let mut roam = Roam::new(Vec::new(), Ledges::default());
        let mut brain = Brain::new(super::super::Difficulty::Weak, 3);
        assert_eq!(brain.think(&me(1000), &world, &mut roam).len(), 1);
        let dead = Me { alive: false, ..me(1033) };
        let records = brain.think(&dead, &world, &mut roam);
        assert!(matches!(records[0].actions[..], [Action::Locomotion { kind: DYING, .. }]));
        assert!(brain.think(&Me { alive: false, ..me(1066) }, &world, &mut roam).is_empty());
        // The next life starts at its spawn.
        let reborn = Me { incarnation: 2, spawn: Spawn { position: [5., 0., 5.], angle: 1. }, origin: [5., 0., 5.], ..me(1100) };
        assert_eq!(brain.think(&reborn, &world, &mut roam)[0].offset, [0.; 3]);
    }

    #[test]
    fn rays_hit_the_soldier_cylinder_at_the_part_of_their_height() {
        let along = cylinder_hit([0., 1.55, -10.], [0., 0., 1.], [0., 0., 0.], SOLDIER_HEIGHT).unwrap();
        assert!((along - (10. - SOLDIER_RADIUS)).abs() < 1e-4);
        assert!(cylinder_hit([1., 1.55, -10.], [0., 0., 1.], [0., 0., 0.], SOLDIER_HEIGHT).is_none());
        assert!(cylinder_hit([0., 2.5, -10.], [0., 0., 1.], [0., 0., 0.], SOLDIER_HEIGHT).is_none());
        assert_eq!(part_at(1.6), TargetPart::Head);
        assert_eq!(part_at(1.2), TargetPart::UpperBody);
    }

    #[test]
    fn a_crouched_soldier_behind_cover_is_aimed_at_low_and_not_hit_over_it() {
        // A car roof 1.4 m high between the bot and a soldier crouching behind it.
        const SOLID: super::super::super::collision::Blocks = super::super::super::collision::Blocks { sight: true, shots: true };
        let roof = [([[5., 0., -3.], [5., 1.4, -3.], [5., 0., 3.]], SOLID), ([[5., 1.4, -3.], [5., 1.4, 3.], [5., 0., 3.]], SOLID)];
        let collision = Collision::new(roof);
        let crouched = Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [6., 0., 0.], heading: 0., alive: true, crouched: true, shield_part: None, aegis: false, in_sight: true , cloaked: false};
        let world = World { enemies: &[crouched], allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: Some(&collision), navigation: None };
        let eye = [0., EYE_HEIGHT, 0.];
        let target = Target { conn: 2, since: 0, seen_at: 0, in_view_since: 0, position: crouched.position, crouched: true, velocity: [0.; 3], error: [0.; 2],
            error_until: 0, aim_height: HEAD_HEIGHT, shooting: true, ready_at: 0, device: false };
        let brain = Brain::new(super::super::Difficulty::Medium, 1);
        assert!(brain.aim_point(&target)[1] < 1.4, "the crouched head lies below the roof");
        // A round at the standing head height passes over the roof and the crouched soldier.
        let [heading, pitch] = angles(eye, [6., 1.62, 0.]);
        assert!(shoot(eye, heading, pitch, &target, &world).1.is_none());
        let [heading, pitch] = angles(eye, brain.aim_point(&target));
        assert!(shoot(eye, heading, pitch, &target, &world).1.is_none(), "the roof stops the round");
        let standing = Soldier { crouched: false, ..crouched };
        let world = World { enemies: &[standing], ..world };
        let [heading, pitch] = angles(eye, [6., 1.62, 0.]);
        assert_eq!(shoot(eye, heading, pitch, &Target { crouched: false, ..target }, &world).1.map(|hit| hit.part),
            Some(super::super::super::damage_feedback::body_part(TargetPart::Head)), "a standing head shows over the roof");
    }

    #[test]
    fn spawn_barriers_stop_rounds_into_and_out_of_a_spawn_area() {
        let spawn = crate::build::SpawnZone { floor: 0., height: 4., polygon: vec![[-5., -5.], [5., -5.], [5., 5.], [-5., 5.]] };
        let outside = Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [0., 0., 10.], heading: 0., alive: true, crouched: false,
            shield_part: None, aegis: false, in_sight: true , cloaked: false};
        let target = Target { conn: 2, since: 0, seen_at: 0, in_view_since: 0, position: outside.position, crouched: false, velocity: [0.; 3], error: [0.; 2],
            error_until: 0, aim_height: CHEST_HEIGHT, shooting: true, ready_at: 0, device: false };
        let barriers = [spawn];
        let world = World { enemies: &[outside], allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &barriers, cover: &[], collision: None, navigation: None };
        let eye = [0., EYE_HEIGHT, 0.];
        let [heading, pitch] = angles(eye, [0., 1.2, 10.]);
        let (stop, hit) = shoot(eye, heading, pitch, &target, &world);
        assert!(hit.is_none() && (stop[2] - 5.).abs() < 0.01, "the barrier at z = 5 stops the round: {stop:?}");
        let world = World { spawn_barriers: &[], ..world };
        assert!(shoot(eye, heading, pitch, &target, &world).1.is_some(), "without the barrier the round hits");
    }

    #[test]
    fn a_sprinting_bot_decelerates_smoothly_when_stopping() {
        let navigation = floor();
        let mut roam = Roam::new(vec![[0., 0., 40.]], Ledges::default());
        let world = World { enemies: &[], allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: Some(&navigation) };
        let mut brain = Brain::new(super::super::Difficulty::Weak, 7);
        // Sprint up to full speed.
        for tick in 0..40u64 {
            brain.think(&me(1000 + tick * 33), &world, &mut roam);
        }
        assert!(brain.speed > 6.5, "reached sprint speed: {}", brain.speed);
        // Clear the path and roam goals (simulating an abrupt combat pause) and verify it coasts down over several records.
        brain.path.clear();
        let mut empty = Roam::new(Vec::new(), Ledges::default());
        let mut speeds = Vec::new();
        for tick in 40..55u64 {
            let before = brain.position;
            let recs = brain.think(&me(1000 + tick * 33), &world, &mut empty);
            if !recs.is_empty() {
                speeds.push(flat_length(sub(brain.position, before)) / (recs.len() as f32 * RECORD_MS as f32 / 1000.));
            }
        }
        assert!(speeds[0] > 4.0 && *speeds.last().unwrap() < 1.0, "expected smooth deceleration, got {speeds:?}");
    }

    #[test]
    fn a_bot_closes_distance_to_a_spotted_enemy_without_ducking_behind_cover() {
        let navigation = floor();
        let mut roam = Roam::new(vec![[0., 0., 30.]], Ledges::default());
        let enemy = [Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [0., 0., 35.], heading: 0., alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true , cloaked: false}];
        let world = World { enemies: &enemy, allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: Some(&navigation) };
        let mut brain = Brain::new(super::super::Difficulty::Medium, 13);
        let initial_dist = distance([0., 0., 0.], enemy[0].position);
        for tick in 0..150u64 {
            brain.think(&me(1000 + tick * 33), &world, &mut roam);
        }
        let final_dist = distance(brain.position, enemy[0].position);
        assert!(final_dist < initial_dist - 15., "bot should close distance: {initial_dist} -> {final_dist}");
    }

    #[test]
    fn a_strong_bot_slide_cancels_while_sprinting() {
        let navigation = floor();
        let mut roam = Roam::new(vec![[0., 0., 45.], [0., 0., -45.]], Ledges::default());
        let world = World { enemies: &[], allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: Some(&navigation) };
        let mut brain = Brain::new(super::super::Difficulty::Strong, 42);
        let (mut slides, mut jumps, mut max_y, mut slide_start, mut max_slide_dist) = (0, 0, 0f32, None::<[f32; 3]>, 0f32);
        for tick in 0..400u64 {
            for record in brain.think(&me(1000 + tick * 33), &world, &mut roam) {
                max_y = max_y.max(record.offset[1]);
                for action in &record.actions {
                    if let Action::Locomotion { kind: SLIDE_START, .. } = action {
                        slides += 1;
                        slide_start = Some(record.offset);
                    }
                    if let Action::Locomotion { kind: SLIDE_END, .. } = action && let Some(start) = slide_start.take() {
                        max_slide_dist = max_slide_dist.max(flat_length(sub(record.offset, start)));
                    }
                    if let Action::Locomotion { kind: JUMP_START, .. } = action { jumps += 1; }
                }
            }
        }
        assert!(slides > 0 && jumps > 0 && max_y > 0.4, "strong bot should slide-cancel: slides={slides} jumps={jumps} max_y={max_y}");
        assert!(max_slide_dist <= MAX_SLIDE_DISTANCE + 0.15, "slide exceeded game-data max ({MAX_SLIDE_DISTANCE} m): {max_slide_dist}");
    }

    fn rifle(clip: i32) -> Held<'static> {
        let m16 = Id::from_guid("6ACD23B05E44B0A5000813F7AE5F5875").unwrap();
        Held { item: Id { low: 1, high: 1 }, item_type: m16, clip, reserve: 120, capacity: clip,
            combat: &crate::build::season3().combat.weapons[&m16], bonus: CombatBonus::default() }
    }

    #[test]
    fn a_soldier_runs_slower_sideways_and_backwards() {
        assert!((run_speed(0.) - RUN_SPEED).abs() < 1e-3);
        assert!((run_speed(PI / 2.) - STRAFE_SPEED).abs() < 1e-3);
        assert!((run_speed(PI) - BACK_SPEED).abs() < 1e-3);
        assert!(run_speed(0.7) < RUN_SPEED && run_speed(0.7) > STRAFE_SPEED);
    }

    #[test]
    fn a_bot_that_aims_strafes_no_faster_than_a_client_that_aims() {
        let navigation = floor();
        let enemy = [Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [0., 0., 9.], heading: PI, alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true , cloaked: false}];
        let world = World { enemies: &enemy, allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: Some(&navigation) };
        let mut brain = Brain::new(super::super::Difficulty::Strong, 77);
        let mut roam = Roam::new(vec![[0., 0., 25.], [0., 0., -25.]], Ledges::default());
        let (mut fastest, mut aimed_for) = (0f32, 0);
        for tick in 0..900u64 {
            let before = brain.position;
            let mut actor = me(1000 + tick * 32);
            actor.weapon = Some(rifle(1000));
            let records = brain.think(&actor, &world, &mut roam).len();
            aimed_for = if brain.aiming { aimed_for + 1 } else { 0 };
            // The first calls of an aim still slow down from a run or a slide.
            if aimed_for > 6 { fastest = fastest.max(flat_length(sub(brain.position, before)) / (records as f32 * RECORD_MS as f32 / 1000.)); }
        }
        assert!(fastest > STRAFE_SPEED * AIM_SPEED - 0.2 && fastest < STRAFE_SPEED * AIM_SPEED + 0.1, "{fastest} m/s");
    }

    #[test]
    fn a_strafing_bot_aims_worse_up_close() {
        let error = |speed: f32, range: f32| (1..=500u64).map(|seed| {
            let mut brain = Brain::new(super::super::Difficulty::Strong, seed);
            let soldier = Soldier { conn: 2, entity: None, position: [0., 0., range], heading: PI, alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true, cloaked: false };
            brain.engage(soldier, &me(1000));
            (brain.move_dir, brain.speed) = ([1., 0.], speed);
            brain.aim(0.016, 1000, None);
            brain.target.unwrap().error[0].abs()
        }).sum::<f32>();
        assert!(error(3., 5.) > error(0., 5.) * 1.3);
        assert!((error(3., 20.) / error(0., 20.) - 1.).abs() < 0.01, "only at close range");
    }

    #[test]
    fn a_placement_the_bot_did_not_see_is_noticed_by_its_origin() {
        let mut roam = Roam::new(Vec::new(), Ledges::default());
        let world = World { enemies: &[], allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: None };
        let mut brain = Brain::new(super::super::Difficulty::Medium, 3);
        assert!(!brain.missed_placement([5., 0., 0.]), "a bot that never stood anywhere missed nothing");
        brain.think(&me(100), &world, &mut roam);
        assert!(!brain.missed_placement([0.; 3]));
        assert!(brain.missed_placement([30., 0., 0.]));
        let placed = Me { teleported: true, spawn: Spawn { position: [30., 0., 0.], angle: 0. }, origin: [30., 0., 0.], ..me(200) };
        brain.think(&placed, &world, &mut roam);
        assert_eq!(brain.position, [30., 0., 0.]);
        assert!(!brain.missed_placement([30., 0., 0.]));
    }

    #[test]
    fn a_jumping_or_sliding_bot_fires_with_its_weapons_hip_spread() {
        let enemy = [Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [0., 0., 14.], heading: PI, alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true , cloaked: false}];
        let world = World { enemies: &enemy, allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: None };
        let hits = |jump_step, slide_left| (1..=2000u64).filter(|&seed| {
            let mut weapon = rifle(30);
            let mut brain = Brain::new(super::super::Difficulty::Strong, seed);
            brain.engage(enemy[0], &Me { weapon: Some(weapon.clone()), ..me(1000) });
            let target = brain.target.unwrap();
            brain.decided_at = target.seen_at;
            [brain.heading, brain.pitch] = angles(above(brain.position, EYE_HEIGHT), brain.aim_point(&target));
            (brain.aiming, brain.jump_step, brain.slide_left) = (true, jump_step, slide_left);
            brain.handle_weapon(&mut weapon, target.ready_at, 0.016, 0., &world);
            matches!(brain.actions.pop(), Some(Action::Weapon(round)) if round.pellets[0].hit.is_some())
        }).count();
        let (standing, jumping, sliding) = (hits(0, 0), hits(5, 0), hits(0, 5));
        assert!(jumping * 4 < standing * 3 && sliding * 4 < standing * 3, "{standing} standing, {jumping} jumping, {sliding} sliding");
    }

    #[test]
    fn a_strong_bot_slide_cancels_and_jumps_while_shooting() {
        let build = crate::build::season3();
        let item_type = Id::from_guid("6ACD23B05EDFE24700033172753CD00E").unwrap();
        let combat = build.combat.weapons.get(&item_type)
            .unwrap_or_else(|| build.combat.weapons.values().find(|w| w.bullets_per_round == 1 && w.rpm > 600.).unwrap());
        let navigation = floor();
        let mut roam = Roam::new(vec![[0., 0., 25.], [0., 0., -25.]], Ledges::default());
        let enemy = [Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [0., 0., 11.], heading: PI, alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true , cloaked: false}];
        let world = World { enemies: &enemy, allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: Some(&navigation) };
        let mut brain = Brain::new(super::super::Difficulty::Strong, 77);
        let (mut slides, mut jumps, mut shots) = (0, 0, 0);
        for tick in 0..900u64 {
            let mut actor = me(1000 + tick * 33);
            actor.weapon = Some(Held { item: Id { low: 1, high: 1 }, item_type, clip: 30, reserve: 120, capacity: 30, combat, bonus: CombatBonus::default() });
            for record in brain.think(&actor, &world, &mut roam) {
                for action in &record.actions {
                    match action {
                        Action::Locomotion { kind: SLIDE_START, .. } => slides += 1,
                        Action::Locomotion { kind: JUMP_START, .. } => jumps += 1,
                        Action::Weapon(use_) if !use_.pellets.is_empty() => shots += 1,
                        _ => {}
                    }
                }
            }
        }
        assert!(slides > 0 && jumps > 0 && shots > 0, "strong bot should slide-cancel and jump while shooting: slides={slides} jumps={jumps} shots={shots}");
    }

    #[test]
    fn a_bot_stays_on_an_unheld_objective_until_captured() {
        let navigation = floor();
        let obj_spot = [10., 0., 0.];
        let mut roam = Roam::new(vec![[-30., 0., 0.], [30., 0., 0.], [0., 0., 30.]], Ledges::default());
        roam.set_objectives(vec![Objective { spot: obj_spot, held_by: None, captor: None, contested: false }]);
        let world = World { enemies: &[], allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: Some(&navigation) };
        let mut brain = Brain::new(super::super::Difficulty::Strong, 19);
        let alpha = |now| Me { team: Some(Team::Alpha), spawn: Spawn { position: [9.5, 0., 0.], angle: 0. }, origin: [0.; 3], ..me(now) };
        // Standing on the unheld objective for 10 seconds: must stay inside the capture zone.
        for tick in 0..300u64 {
            brain.think(&alpha(1000 + tick * 33), &world, &mut roam);
            assert!(flat_length(sub(brain.position, obj_spot)) <= OBJECTIVE_HOLD_RADIUS,
                "bot stepped off unheld objective to {:?}", brain.position);
        }
        // Once captured by Alpha, the bot leaves to roam.
        roam.set_objectives(vec![Objective { spot: obj_spot, held_by: Some(Team::Alpha), captor: None, contested: false }]);
        for tick in 300..420u64 {
            brain.think(&alpha(1000 + tick * 33), &world, &mut roam);
        }
        assert!(flat_length(sub(brain.position, obj_spot)) > OBJECTIVE_HOLD_RADIUS, "bot should leave once captured");
    }

    #[test]
    fn harder_bots_prioritize_objectives_more_often_than_weak_bots() {
        let navigation = floor();
        let enemy = [Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [-40., 0., -40.], heading: 0., alive: true, crouched: false, shield_part: None, aegis: false, in_sight: false , cloaked: false}];
        let world = World { enemies: &enemy, allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: Some(&navigation) };
        let obj_spot = [40., 0., 40.];
        let count_obj = |tier| {
            let mut hits = 0usize;
            for seed in 1..=100u64 {
                let mut roam = Roam::new(vec![obj_spot, [-40., 0., -40.], [-40., 0., 40.], [40., 0., -40.]], Ledges::default());
                roam.set_objectives(vec![Objective { spot: obj_spot, held_by: None, captor: None, contested: false }]);
                let mut brain = Brain::new(tier, seed * 97);
                brain.think(&me(1000), &world, &mut roam);
                if let Some(goal) = brain.path.last().map(Leg::end) && distance(goal, obj_spot) < 10. {
                    hits += 1;
                }
            }
            hits
        };
        let weak = count_obj(super::super::Difficulty::Weak);
        let strong = count_obj(super::super::Difficulty::Strong);
        assert!(weak > 15 && weak < 70 && strong > weak + 15, "weak={weak}% strong={strong}%");
    }

    #[test]
    fn bot_shots_are_blocked_by_aegis_dome_and_absorbed_by_held_shields() {
        let shield_id = Id { low: 0x1234, high: 0x5678 };
        let eye = [0., EYE_HEIGHT, 0.];
        let target = Target { conn: 2, since: 0, seen_at: 0, in_view_since: 0, position: [0., 0., 10.], crouched: false, velocity: [0.; 3],
            error: [0.; 2], error_until: 0, aim_height: CHEST_HEIGHT, shooting: true, ready_at: 0, device: false };
        let [heading, pitch] = angles(eye, [0., CHEST_HEIGHT, 10.]);
        // Aegis dome blocks shots fired from outside the 3 m radius.
        let aegis_enemy = [Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [0., 0., 10.], heading: PI,
            alive: true, crouched: false, shield_part: None, aegis: true, in_sight: true , cloaked: false}];
        let world = World { enemies: &aegis_enemy, allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: None };
        let (end, hit) = shoot(eye, heading, pitch, &target, &world);
        assert!(hit.is_none(), "Aegis dome should block shots from outside");
        assert!(end[2] < 8.0, "shot should stop on dome surface, got {end:?}");
        // Held shield facing the shooter (heading = PI faces -Z toward [0,0,0]) absorbs frontal hits.
        let shielded = [Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [0., 0., 10.], heading: PI,
            alive: true, crouched: false, shield_part: Some(shield_id), aegis: false, in_sight: true , cloaked: false}];
        let world = World { enemies: &shielded, allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: None };
        let (_, hit) = shoot(eye, heading, pitch, &target, &world);
        assert_eq!(hit.unwrap().part, shield_id, "frontal hit should strike the held shield");
    }

    #[test]
    fn bots_do_not_enter_enemy_spawn_zones() {
        let zone = crate::build::SpawnZone {
            floor: -1.0,
            height: 5.0,
            polygon: vec![[10., -5.], [25., -5.], [25., 5.], [10., 5.]],
        };
        assert!(!in_forbidden(std::slice::from_ref(&zone), [0., 0., 0.], 0.5));
        assert!(in_forbidden(std::slice::from_ref(&zone), [15., 0., 0.], 0.5));
        assert!(segment_enters_forbidden(std::slice::from_ref(&zone), [5., 0., 0.], [15., 0., 0.], 0.5));
        assert!(segment_enters_forbidden(std::slice::from_ref(&zone), [9.8, 0., 0.], [10.1, 0., 0.], 0.));
        // Already inside: allowed to walk back out.
        assert!(!segment_enters_forbidden(std::slice::from_ref(&zone), [15., 0., 0.], [5., 0., 0.], 0.5));
        // Just outside, it may walk along the zone or away from it, and a second zone still stops it from inside the first.
        assert!(!segment_enters_forbidden(std::slice::from_ref(&zone), [9.8, 0., 0.], [9.7, 0., 1.], 0.5));
        // Floor directly above the spawn volume's ceiling: not blocked by the room below.
        assert!(!in_forbidden(std::slice::from_ref(&zone), [15., 4.5, 0.], 0.5));
        assert!(!segment_enters_forbidden(std::slice::from_ref(&zone), [5., 4.5, 0.], [15., 4.5, 0.], 0.5));

        // A bot walking along a path into the forbidden zone stops before entering it.
        let mut brain = Brain::new(super::super::Difficulty::Medium, 11);
        brain.position = [5., 0., 0.];
        brain.path = vec![Leg::Walk([15., 0., 0.])];
        let world = World { enemies: &[], allies: &[], barriers: &[], forbidden_zones: std::slice::from_ref(&zone), spawn_barriers: &[], cover: &[], collision: None, navigation: None };
        for tick in 0..40u64 {
            brain.walk(0.05, tick * 50, 400, &world, 1.0, true, false, false);
        }
        assert!(!zone_contains(&zone, brain.position, 0.0), "bot entered enemy spawn zone: {:?}", brain.position);
    }

    #[test]
    fn bots_deploy_abilities_gadgets_and_ultimates_scaled_by_difficulty() {
        let mag_barrier = Id::from_guid("2736EF8C5E72F0C50003224BF99271FD").unwrap();
        let aegis = Id::from_guid("D68B02A45F6B22DD0002F702AE7FDD86").unwrap();
        let biovida = Id::from_guid("271647AA623A91630002DF77126361F6").unwrap();
        let frag = Id::from_guid("5C421F5C5FCDF4600002D876115C6466").unwrap();
        let enemy = [Soldier { conn: 2, entity: Some(Id { low: 2, high: 1 }), position: [0., 0., 12.], heading: PI, alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true , cloaked: false}];
        let world = World { enemies: &enemy, allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: None };
        let mut roam = Roam::new(Vec::new(), Ledges::default());

        // Count how often Strong vs Weak bots deploy a ready ability over 30 seconds of combat.
        let mut count_throws = |tier, ability_type| {
            let mut total = 0;
            for seed in 1..=12u64 {
                let mut brain = Brain::new(tier, seed * 31);
                for tick in 0..300u64 {
                    let now = 1000 + tick * 100;
                    let m = Me {
                        team: Some(Team::Alpha),
                        health_ratio: 0.5,
                        kit: BotKit { ability: Some((Id { low: 10, high: 1 }, ability_type)), ..BotKit::default() },
                        ..me(now)
                    };
                    let records = brain.think(&m, &world, &mut roam);
                    total += records.iter().flat_map(|r| &r.actions).filter(|a| matches!(a, Action::Throw(_))).count();
                }
            }
            total
        };
        let weak_barriers = count_throws(super::super::Difficulty::Weak, mag_barrier);
        let strong_barriers = count_throws(super::super::Difficulty::Strong, mag_barrier);
        assert!(weak_barriers > 0, "weak bots should still deploy abilities occasionally");
        assert!(strong_barriers > weak_barriers * 2, "strong ({strong_barriers}) should deploy far more often than weak ({weak_barriers})");

        // Hurt Libertad bot pops Biovida Boost.
        let mut medic = Brain::new(super::super::Difficulty::Strong, 42);
        let healed = (0..120u64).any(|tick| {
            let m = Me {
                team: Some(Team::Alpha),
                health_ratio: 0.45,
                kit: BotKit { ability: Some((Id { low: 11, high: 1 }, biovida)), ..BotKit::default() },
                ..me(1000 + tick * 100)
            };
            medic.think(&m, &world, &mut roam).iter().flat_map(|r| &r.actions).any(|a| matches!(a, Action::Throw(_)))
        });
        assert!(healed, "hurt Libertad bot should trigger Biovida Boost");

        // Bot with charged Aegis triggers SkillStart when under fire.
        let mut phantom = Brain::new(super::super::Difficulty::Strong, 17);
        let ulted = (0..120u64).any(|tick| {
            let m = Me {
                team: Some(Team::Alpha),
                health_ratio: 0.60,
                kit: BotKit { ultimate: Some((Id { low: 12, high: 1 }, aegis)), ..BotKit::default() },
                ..me(1000 + tick * 100)
            };
            let _ = phantom.think(&m, &world, &mut roam);
            phantom.take_commands().iter().any(|c| matches!(c, BotCommand::SkillStart { .. }))
        });
        assert!(ulted, "Phantom bot with charged Aegis should activate its ultimate");

        // Bot with Frag grenade throws it at an enemy in range.
        let mut grenadier = Brain::new(super::super::Difficulty::Strong, 99);
        let threw_frag = (0..120u64).any(|tick| {
            let m = Me {
                team: Some(Team::Alpha),
                kit: BotKit { gadget: Some((Id { low: 13, high: 1 }, frag)), ..BotKit::default() },
                ..me(1000 + tick * 100)
            };
            grenadier.think(&m, &world, &mut roam).iter().flat_map(|r| &r.actions).any(|a| matches!(a, Action::Throw(t) if t.fuse_ms > 0))
        });
        assert!(threw_frag, "bot should throw Frag grenade at an enemy in range");
    }

    #[test]
    fn a_flash_shield_bot_flashes_enemies_in_its_cone_and_aims_its_sidearm_otherwise() {
        use super::super::super::skills::flash_shield::{FLASH_SHOOT_LISTENER_NODE, FlashPulse};
        let enemy = [Soldier { conn: 2, entity: Some(Id { low: 2, high: 1 }), position: [0., 0., 10.], heading: PI, alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true , cloaked: false}];
        let world = World { enemies: &enemy, allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: None };
        let instance = Id { low: 40, high: 1 };
        let run = |can_flash: bool| {
            let mut brain = Brain::new(super::super::Difficulty::Medium, 3);
            let mut roam = Roam::new(Vec::new(), Ledges::default());
            (0..60u64).flat_map(|tick| {
                let kit = BotKit { flash_shield: Some(FlashKit { instance, flash: FlashPulse::default(), can_flash }), ..BotKit::default() };
                let _ = brain.think(&Me { team: Some(Team::Alpha), kit, ..me(1000 + tick * 100) }, &world, &mut roam);
                brain.take_commands()
            }).collect::<Vec<_>>()
        };
        let flashing = run(true);
        let flash = flashing.iter().position(|command| matches!(command, BotCommand::NodeFinished { instance: i, node } if *i == instance && *node == FLASH_SHOOT_LISTENER_NODE));
        assert!(flash.is_some(), "a ready flash goes off at an enemy 10 m ahead");
        assert!(!flashing[..flash.unwrap()].iter().any(|command| matches!(command, BotCommand::Aim(true))), "the flash is never aimed");
        let aiming = run(false);
        assert!(aiming.iter().any(|command| matches!(command, BotCommand::Aim(true))), "the 93R fires only aimed");
        assert!(!aiming.iter().any(|command| matches!(command, BotCommand::NodeFinished { .. })));
    }

    #[test]
    fn an_ultra008_bot_asks_its_graph_to_validate_the_enemy_it_sees() {
        let ultra008 = Id::from_guid("2736EF8C643512F500030654DF92D201").unwrap();
        let Some(Mechanic::EquippedTimed(timed)) = content::get().ability(ultra008).unwrap().mechanic else { panic!("an equipped ultimate") };
        let teleport = timed.teleport.expect("Ultra008 teleports");
        let enemy = [Soldier { conn: 2, entity: Some(Id { low: 2, high: 1 }), position: [0., 0., 30.], heading: PI, alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true , cloaked: false}];
        let world = World { enemies: &enemy, allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: None };
        let mut roam = Roam::new(Vec::new(), Ledges::default());
        let mut brain = Brain::new(super::super::Difficulty::Strong, 5);
        let commands: Vec<_> = (0..60u64).flat_map(|tick| {
            let _ = brain.think(&Me { team: Some(Team::Alpha), kit: BotKit { teleport: Some(teleport), ..BotKit::default() }, ..me(1000 + tick * 100) }, &world, &mut roam);
            brain.take_commands()
        }).collect();
        let asks = commands.iter().filter(|command| matches!(command, BotCommand::ValidateTargets { node, entity, .. }
            if *node == teleport.validate_node && *entity == Id { low: 2, high: 1 })).count();
        assert!(asks >= 1, "the bot locks on to the enemy it sees");
        assert!(asks <= 5, "and does not flood the graph: {asks}");
    }

    #[test]
    fn aegis_bot_fires_blaster_when_enemy_is_inside_dome() {
        let aegis = Id::from_guid("D68B02A45F6B22DD0002F702AE7FDD86").unwrap();
        let area = crate::build::season3().area_weapons[&aegis];
        let close_enemy = [Soldier { conn: 2, entity: Some(Id { low: 2, high: 1 }), position: [0., 0., 2.5],
            heading: PI, alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true , cloaked: false}];
        let world = World { enemies: &close_enemy, allies: &[], barriers: &[], forbidden_zones: &[],
            spawn_barriers: &[], cover: &[], collision: None, navigation: None };
        let mut roam = Roam::new(Vec::new(), Ledges::default());
        let mut brain = Brain::new(super::super::Difficulty::Medium, 11);
        let m = Me { team: Some(Team::Alpha), kit: BotKit { area_weapon: Some((aegis, area)), ..BotKit::default() }, ..me(1000) };
        let _ = brain.think(&m, &world, &mut roam);
        let fired = brain.take_commands().iter().any(|c| matches!(c, BotCommand::ContinuousFire { weapon, firing: true, .. } if *weapon == aegis));
        assert!(fired, "Phantom bot with active Aegis should fire its blaster when an enemy is within 4 m");
    }

    #[test]
    fn aegis_bot_does_not_fire_at_enemy_behind_it() {
        let aegis = Id::from_guid("D68B02A45F6B22DD0002F702AE7FDD86").unwrap();
        let area = crate::build::season3().area_weapons[&aegis];
        // Bot faces +Z (heading 0); enemy is behind it at -Z.
        let behind = [Soldier { conn: 2, entity: Some(Id { low: 2, high: 1 }), position: [0., 0., -2.5],
            heading: 0., alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true , cloaked: false}];
        let world = World { enemies: &behind, allies: &[], barriers: &[], forbidden_zones: &[],
            spawn_barriers: &[], cover: &[], collision: None, navigation: None };
        let mut roam = Roam::new(Vec::new(), Ledges::default());
        let mut brain = Brain::new(super::super::Difficulty::Strong, 11);
        let m = Me { team: Some(Team::Alpha), kit: BotKit { area_weapon: Some((aegis, area)), ..BotKit::default() }, ..me(1000) };
        let _ = brain.think(&m, &world, &mut roam);
        let fired = brain.take_commands().iter().any(|c| matches!(c, BotCommand::ContinuousFire { weapon, firing: true, .. } if *weapon == aegis));
        assert!(!fired, "Aegis bot must not fire at an enemy behind it");
    }

    #[test]
    fn bots_ignore_unthreatening_equipment_and_only_shoot_when_threatened() {
        let navigation = floor();
        let item_type = Id::from_guid("6ACD23B05EDFC6A500033109DC46488C").unwrap();
        let combat = &crate::build::season3().combat.weapons[&item_type];
        let empty = World { enemies: &[], allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: Some(&navigation) };

        let targets_device = |tier, device: HostileDevice| {
            let mut roam = Roam::new(vec![[0., 0., 30.]], Ledges::default());
            let mut brain = Brain::new(tier, 9);
            let armed = |now| Me {
                weapon: Some(Held { item: Id { low: 3, high: 1 }, item_type, clip: 30, reserve: 90, capacity: 30, combat, bonus: CombatBonus::default() }),
                hostile_devices: vec![device], ..me(now)
            };
            for tick in 0..30u64 { brain.think(&armed(1000 + tick * 33), &empty, &mut roam); }
            brain.target.is_some_and(|t| t.device)
        };

        let passive_legion = HostileDevice { entity: None, position: [0., 0., 22.], aim: Some([0., 0.5, 22.]), threatening: false };
        assert!(!targets_device(super::super::Difficulty::Weak, passive_legion), "Weak bot ignores passive Legion drone");
        assert!(!targets_device(super::super::Difficulty::Medium, passive_legion), "Medium bot ignores passive Legion drone");
        assert!(!targets_device(super::super::Difficulty::Strong, passive_legion), "Strong bot ignores distant passive Legion drone");

        let pursuing_legion = HostileDevice { entity: None, position: [0., 0., 8.], aim: Some([0., 0.5, 8.]), threatening: true };
        assert!(targets_device(super::super::Difficulty::Weak, pursuing_legion), "Weak bot shoots close pursuing Legion drone");
        assert!(targets_device(super::super::Difficulty::Medium, pursuing_legion), "Medium bot shoots pursuing Legion drone");
    }

    #[test]
    fn killstar_bot_equips_respects_windup_and_cools_down() {
        let killstar = Id::from_guid("E514ACF964F68BC10005E3CDB7AB8853").unwrap();
        let skill_item = Id { low: 12, high: 1 };
        let enemy = [Soldier { conn: 2, entity: Some(Id { low: 2, high: 1 }), position: [0., 0., 12.],
            heading: PI, alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true , cloaked: false}];
        let world = World { enemies: &enemy, allies: &[], barriers: &[], forbidden_zones: &[],
            spawn_barriers: &[], cover: &[], collision: None, navigation: None };
        let mut roam = Roam::new(Vec::new(), Ledges::default());
        // Activating Killstar equips the skill item alongside SkillStart.
        let mut brain = Brain::new(super::super::Difficulty::Strong, 19);
        let mut equipped = false;
        for tick in 0..100u64 {
            let m = Me { team: Some(Team::Alpha), kit: BotKit { ultimate: Some((skill_item, killstar)), ..BotKit::default() }, ..me(1000 + tick * 100) };
            let records = brain.think(&m, &world, &mut roam);
            if records.iter().flat_map(|r| &r.actions).any(|a| matches!(a, Action::Equip { item, .. } if *item == skill_item)) {
                equipped = true;
                break;
            }
        }
        assert!(equipped, "Killstar activation must equip the Killstar weapon so observers see it and its beam");
        // Firing Killstar must report its wind-up before emitting rounds.
        let mut brain = Brain::new(super::super::Difficulty::Strong, 23);
        let sw = SkillWeapon { item: skill_item, item_type: killstar, clip: 9999, reserve: 0, capacity: 9999, reload_ms: 1500, projectile: None, flame: None, health_ammo: true, hitscan: false, interval_ms: 60 };
        let mut first_shot_at = None;
        let mut trigger_at = None;
        let mut saw_windup = false;
        for tick in 0..45u64 {
            let now = 1000 + tick * 33;
            let m = Me { team: Some(Team::Alpha), health_ratio: 1.0,
                kit: BotKit { skill_weapon: Some(sw), blocks_fire: true, holsters_primary: true, ..BotKit::default() }, ..me(now) };
            let records = brain.think(&m, &world, &mut roam);
            if brain.take_commands().iter().any(|cmd| matches!(cmd, BotCommand::Windup { current: (true, true), .. })) {
                trigger_at.get_or_insert(now);
            }
            saw_windup |= records.iter().flat_map(|r| &r.actions).any(|a| matches!(a,
                Action::WeaponWindup { item, elapsed_ms, .. } if *item == skill_item && *elapsed_ms > 0));
            if let Some(shot) = records.iter().flat_map(|r| &r.actions).find_map(|action| match action {
                Action::Weapon(shot) if shot.item == skill_item && !shot.pellets.is_empty() => Some(shot),
                _ => None,
            }) {
                assert_eq!(shot.windup_ms, KILLSTAR_WINDUP_MS as i32);
                first_shot_at = Some(now);
                break;
            }
        }
        let first = first_shot_at.expect("Killstar should fire after wind-up");
        assert!(saw_windup, "observers receive the weapon's wind-up progress");
        assert!(first >= 1000 + KILLSTAR_WINDUP_MS, "Killstar fired at {first} ms before its wind-up finished");
        assert!(trigger_at.is_some_and(|trigger| first - trigger >= KILLSTAR_WINDUP_MS - 33));
        // At low health, the bot pauses Killstar firing to let it cool down instead of slamming into overheat.
        let low_hp = Me { team: Some(Team::Alpha), health_ratio: 0.15,
            kit: BotKit { skill_weapon: Some(sw), blocks_fire: true, holsters_primary: true, ..BotKit::default() }, ..me(first + 100) };
        let records = brain.think(&low_hp, &world, &mut roam);
        assert!(!records.iter().flat_map(|r| &r.actions).any(|a| matches!(a, Action::Weapon(w) if w.item == skill_item && !w.pellets.is_empty())),
            "Killstar bot should pause firing at low health to cool down");
    }

    #[test]
    fn shotgun_bot_holds_fire_at_long_range() {
        let m870 = Id::from_guid("6ACD23B05EDFE3910003318967A52504").unwrap();
        let combat = &crate::build::season3().combat.weapons[&m870];
        assert_eq!(combat.max_range, Some(35.0));
        let far_enemy = [Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [0., 0., 30.],
            heading: 0., alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true , cloaked: false}];
        let world = World { enemies: &far_enemy, allies: &[], barriers: &[], forbidden_zones: &[],
            spawn_barriers: &[], cover: &[], collision: None, navigation: None };
        let mut roam = Roam::new(Vec::new(), Ledges::default());
        let mut brain = Brain::new(super::super::Difficulty::Strong, 7);
        let mut shots = 0;
        for tick in 0..80u64 {
            let m = Me { weapon: Some(Held { item: Id { low: 3, high: 1 }, item_type: m870, clip: 50, reserve: 0, capacity: 50, combat, bonus: CombatBonus::default() }), ..me(1000 + tick * 33) };
            for r in brain.think(&m, &world, &mut roam) {
                shots += r.actions.iter().filter(|a| matches!(a, Action::Weapon(w) if !w.pellets.is_empty())).count();
            }
        }
        assert_eq!(shots, 0, "M870 bot must not try to snipe from 30 m away");
    }

    #[test]
    fn sonar_goggles_bot_fires_hitscan_pistol_and_aims() {
        let build = crate::build::season3();
        let sonar = Id::from_guid("5C421F5C6009992D0002D57F52953835").unwrap();
        let skill_item = Id { low: 88, high: 1 };
        let combat = &build.combat.weapons[&sonar];
        let interval_ms = (60_000. / combat.rpm).ceil() as u64;
        let sw = SkillWeapon { item: skill_item, item_type: sonar, clip: 10, reserve: 40, capacity: 10, reload_ms: 1630, projectile: None, flame: None, health_ammo: false, hitscan: true, interval_ms };
        let enemy = [Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [0., 0., 12.], heading: PI, alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true , cloaked: false}];
        let world = World { enemies: &enemy, allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: None };
        let mut roam = Roam::new(Vec::new(), Ledges::default());
        let mut brain = Brain::new(super::super::Difficulty::Strong, 42);
        let (mut shots, mut aimed) = (0, false);
        for build in crate::build::all() {
            let combat = build.combat.weapons.get(&sonar).expect("Sonar Goggles 5.7 combat entry");
            assert_eq!(combat.damage, [120., 90., 75.], "{} Sonar Goggles damage bands", build.name);
        }
        for tick in 0..40u64 {
            let now = 1000 + tick * 33;
            let m = Me { team: Some(Team::Alpha), kit: BotKit { skill_weapon: Some(sw), blocks_fire: true, holsters_primary: true, sonar_active: true, ..BotKit::default() }, ..me(now) };
            for record in brain.think(&m, &world, &mut roam) {
                for action in &record.actions {
                    if let Action::Weapon(w) = action && w.item == skill_item && !w.pellets.is_empty() {
                        assert_eq!(w.ammo.reserve, 40, "firing Sonar Goggles must preserve reserve ammo");
                        shots += 1;
                    }
                }
            }
            for cmd in brain.take_commands() {
                if matches!(cmd, BotCommand::Aim(true)) { aimed = true; }
            }
        }
        assert!(shots > 0, "Sonar Goggles bot must fire its 5.7 pistol");
        assert!(aimed, "Sonar Goggles bot must report ADS while engaging");
        // Empty clip with reserve triggers reload.
        let empty = SkillWeapon { clip: 0, ..sw };
        let mut reloaded = false;
        for tick in 0..60u64 {
            let now = 3000 + tick * 33;
            let m = Me { team: Some(Team::Alpha), kit: BotKit { skill_weapon: Some(empty), blocks_fire: true, holsters_primary: true, sonar_active: true, ..BotKit::default() }, ..me(now) };
            for record in brain.think(&m, &world, &mut roam) {
                if record.actions.iter().any(|a| matches!(a, Action::Weapon(w) if w.item == skill_item && w.ammo.kind == record::RELOAD && w.ammo.clip == 10 && w.ammo.reserve == 30)) {
                    reloaded = true;
                }
            }
        }
        assert!(reloaded, "Sonar Goggles bot must reload when clip empties with reserve remaining");
    }

    #[test]
    fn m79_bot_emits_skill_round_and_weapon_fire_action() {
        let build = crate::build::season3();
        let m79 = Id::from_guid("D67852696024474E0002D00AF381C1B0").unwrap();
        let skill_item = Id { low: 77, high: 1 };
        let projectile = build.projectile_weapons[&m79];
        let sw = SkillWeapon { item: skill_item, item_type: m79, clip: 2, reserve: 0, capacity: 2, reload_ms: 1500, projectile: Some(projectile), flame: None, health_ammo: false, hitscan: false, interval_ms: projectile.interval_ms };
        let enemy = [Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [0., 0., 12.], heading: PI, alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true , cloaked: false}];
        let world = World { enemies: &enemy, allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: None };
        let mut roam = Roam::new(Vec::new(), Ledges::default());
        let mut brain = Brain::new(super::super::Difficulty::Strong, 19);
        let (mut skill_rounds, mut weapon_actions) = (0, 0);
        for tick in 0..50u64 {
            let now = 1000 + tick * 33;
            let m = Me { team: Some(Team::Alpha), kit: BotKit { skill_weapon: Some(sw), blocks_fire: true, holsters_primary: true, ..BotKit::default() }, ..me(now) };
            for record in brain.think(&m, &world, &mut roam) {
                weapon_actions += record.actions.iter().filter(|a| matches!(a, Action::Weapon(w) if w.item == skill_item && w.ammo.kind == record::FIRE)).count();
            }
            for cmd in brain.take_commands() {
                if matches!(cmd, BotCommand::SkillRound { weapon, .. } if weapon == m79) { skill_rounds += 1; }
            }
        }
        assert!(skill_rounds > 0, "M79 bot must emit SkillRound");
        assert_eq!(weapon_actions, skill_rounds, "M79 bot must emit WeaponUse alongside SkillRound for ammo & observer fire animation");
    }

    #[test]
    fn bot_slides_and_crouches_under_low_ceiling() {
        use super::super::super::collision::{Blocks, Collision};
        // A low ceiling slab at y=1.35 spanning x=-2..2, z=3..7 (standing height 1.8m cannot fit).
        let solid = Blocks { sight: true, shots: true };
        let ceiling = Collision::new(vec![
            ([[-2., 1.35, 3.], [2., 1.35, 3.], [2., 1.35, 7.]], solid),
            ([[-2., 1.35, 3.], [2., 1.35, 7.], [-2., 1.35, 7.]], solid),
        ]);
        let navigation = floor();
        let mut roam = Roam::new(vec![[0., 0., 12.]], Ledges::default());
        let world = World { enemies: &[], allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: Some(&ceiling), navigation: Some(&navigation) };
        let mut brain = Brain::new(super::super::Difficulty::Weak, 5);
        brain.set_move_goal([0., 0., 12.]);
        let (mut saw_slide, mut saw_crouch, mut jumped_under) = (false, false, false);
        for tick in 0..160u64 {
            let now = 1000 + tick * 33;
            for record in brain.think(&me(now), &world, &mut roam) {
                if record.state == SLIDING { saw_slide = true; }
                if record.state == CROUCHED { saw_crouch = true; }
                let z = record.offset[2];
                if (3. ..=7.).contains(&z) && record.actions.iter().any(|a| matches!(a, Action::Locomotion { kind: JUMP_START, .. })) {
                    jumped_under = true;
                }
            }
        }
        assert!(saw_slide || saw_crouch, "bot must slide or crouch under a low ceiling");
        assert!(!jumped_under, "bot must not jump-cancel into a low ceiling");
    }

    #[test]
    fn blitz_shield_blocks_jump_and_slide_until_lowered() {
        let mut brain = Brain::new(super::super::Difficulty::Strong, 13);
        brain.blitz_shield = true;
        brain.start_jump(1000);
        brain.start_slide(1000, true);
        assert!(brain.actions.is_empty());
        assert_eq!((brain.jump_step, brain.slide_left), (0, 0));

        brain.blitz_shield = false;
        brain.start_slide(2000, true);
        assert!(brain.slide_left > 0);
        brain.start_jump(2200);
        assert!(brain.jump_step > 0);
    }

    #[test]
    fn blitz_shield_stow_delays_firing_until_draw_completes() {
        let build = crate::build::season3();
        let m4a1 = Id::from_guid("6ACD23B05EDFC6A500033109DC46488C").unwrap();
        let combat = &build.combat.weapons[&m4a1];
        let enemy = [Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [0., 0., 10.],
            heading: PI, alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true , cloaked: false}];
        let world = World { enemies: &enemy, allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: None };
        let mut roam = Roam::new(vec![[0., 0., 0.]], Default::default());
        let mut brain = Brain::new(super::super::Difficulty::Strong, 13);
        let mut now = 1_000;
        let mut step_brain = |brain: &mut Brain, now: u64, shield: bool| {
            let kit = BotKit { blitz_shield: shield, held_shield: shield, blocks_fire: shield, holsters_primary: shield, ..BotKit::default() };
            let weapon = Some(Held { item: Id { low: 3, high: 1 }, item_type: m4a1, clip: 30, reserve: 120, capacity: 30, combat, bonus: CombatBonus::default() });
            brain.think(&Me { team: Some(Team::Alpha), weapon, kit, ..me(now) }, &world, &mut roam)
        };
        // Raise Blitz Shield and spot the enemy.
        for _ in 0..20 {
            now += 33;
            step_brain(&mut brain, now, true);
        }
        assert!(brain.blitz_shield);
        // Switch away from Blitz Shield at `stowed_at`.
        let stowed_at = now + 33;
        let mut first_shot = None;
        for _ in 0..60 {
            now += 33;
            let records = step_brain(&mut brain, now, false);
            if records.iter().any(|r| r.actions.iter().any(|a| matches!(a, Action::Weapon(w) if !w.pellets.is_empty()))) {
                first_shot = Some(now);
                break;
            }
        }
        let first_shot = first_shot.expect("bot fires once the weapon draw completes");
        assert!(first_shot >= stowed_at + 1_100, "bot fired too early after stowing Blitz Shield: {} ms", first_shot - stowed_at);
    }

    #[test]
    fn bot_exits_slide_via_jump_cancel_even_when_sprint_disabled() {
        let navigation = floor();
        let world = World { enemies: &[], allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: Some(&navigation) };
        let mut brain = Brain::new(super::super::Difficulty::Strong, 13);
        brain.path = vec![Leg::Walk([0., 0., 20.])];
        brain.speed = SPRINT_SPEED;
        brain.start_slide(1000, true);
        brain.actions.clear();
        // Flip can_sprint=false mid-slide (e.g. Sonar Goggles activation or throw): must still emit SLIDE_END + JUMP_START.
        brain.walk(0.016, 1016, 400, &world, 1.0, false, false, false);
        let saw_slide_end = brain.actions.iter().any(|a| matches!(a, Action::Locomotion { kind: SLIDE_END, .. }));
        let saw_jump_start = brain.actions.iter().any(|a| matches!(a, Action::Locomotion { kind: JUMP_START, .. }));
        assert!(saw_slide_end && saw_jump_start, "interrupted slide must exit with SLIDE_END + JUMP_START, got {:?}", brain.actions);
    }

    #[test]
    fn a_marksman_bot_waits_for_its_sight_beyond_point_blank() {
        let mk20 = Id::from_guid("6ACD23B05EDFEACD000331C139446B47").unwrap();
        let combat = &crate::build::season3().combat.weapons[&mk20];
        let navigation = floor();
        // When the bot first fires at a soldier `range` metres off, and whether its sight was up by then.
        let first_round = |range: f32| {
            let enemy = [Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [0., 0., range], heading: PI,
                alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true, cloaked: false }];
            let world = World { enemies: &enemy, allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: Some(&navigation) };
            let mut roam = Roam::new(Vec::new(), Ledges::default());
            let mut brain = Brain::new(super::super::Difficulty::Strong, 7);
            brain.control_mode = ControlMode::Hold;
            let mut aimed_at = None;
            for tick in 0..80u64 {
                let m = Me { weapon: Some(Held { item: Id { low: 3, high: 1 }, item_type: mk20, clip: 10, reserve: 90, capacity: 10, combat, bonus: CombatBonus::default() }), ..me(1000 + tick * 33) };
                let records = brain.think(&m, &world, &mut roam);
                if brain.take_commands().iter().any(|command| matches!(command, BotCommand::Aim(true))) { aimed_at.get_or_insert(m.now); }
                let fired = records.iter().find(|record| record.actions.iter().any(|action| matches!(action, Action::Weapon(w) if w.ammo.kind == record::FIRE)));
                if let Some(record) = fired { return (record.clock, aimed_at); }
            }
            panic!("the bot never fired at {range} m");
        };
        let (near, near_aim) = first_round(4.);
        assert_eq!(near_aim, None, "a marksman rifle fires from the hip at point blank");
        let (far, far_aim) = first_round(15.);
        let far_aim = far_aim.expect("the bot raises its sight at 15 m");
        assert!(far + 33 >= far_aim + MARKSMAN_ADS_MS && far > near, "fired at {far}, sight up at {far_aim}");
    }

    #[test]
    fn shotgun_blasts_land_off_centre_and_rarely_kill_outright_at_mid_range() {
        let m870 = Id::from_guid("6ACD23B05EDFE3910003318967A52504").unwrap();
        let combat = &crate::build::season3().combat.weapons[&m870];
        let enemy = Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [0., 0., 9.], heading: PI,
            alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true, cloaked: false };
        let world = World { enemies: &[enemy], allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: None };
        let (mut kills, mut hits, mut rounds) = (0, 0, 0);
        for seed in 1..=256 {
            let mut weapon = Held { item: Id { low: 3, high: 1 }, item_type: m870, clip: 8, reserve: 32, capacity: 8, combat, bonus: CombatBonus::default() };
            let mut brain = Brain::new(super::super::Difficulty::Strong, seed);
            brain.engage(enemy, &Me { weapon: Some(weapon.clone()), ..tests::me(1000) });
            let target = brain.target.unwrap();
            brain.decided_at = target.seen_at;
            // Aimed dead on the body with a settled sight: only the blast itself can miss.
            [brain.heading, brain.pitch] = angles(above(brain.position, EYE_HEIGHT), brain.aim_point(&target));
            brain.shotgun_aim_since = Some(0);
            brain.handle_weapon(&mut weapon, target.ready_at, 0.016, 0., &world);
            let Some(Action::Weapon(round)) = brain.actions.pop() else { panic!("expected a blast"); };
            let landed = round.pellets.iter().filter(|pellet| pellet.hit.is_some()).count();
            rounds += 1;
            hits += landed;
            kills += usize::from(landed as f32 * combat.damage[0] >= 100.);
        }
        assert!(hits > rounds && kills * 5 < rounds, "{hits} pellets hit, {kills} of {rounds} blasts would kill");
    }

    #[test]
    fn shotgun_bot_ads_before_midrange_shots_and_emits_aim() {
        let build = crate::build::season3();
        let m870 = Id::from_guid("6ACD23B05EDFE3910003318967A52504").unwrap();
        let combat = &build.combat.weapons[&m870];
        let navigation = floor();
        let mut roam = Roam::new(Vec::new(), Ledges::default());
        let enemy = [Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [0., 0., 10.], heading: PI, alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true , cloaked: false}];
        let world = World { enemies: &enemy, allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: Some(&navigation) };
        let mut brain = Brain::new(super::super::Difficulty::Strong, 7);
        let (mut aimed, mut shots) = (false, 0);
        for tick in 0..80u64 {
            let now = 1000 + tick * 33;
            let m = Me { weapon: Some(Held { item: Id { low: 3, high: 1 }, item_type: m870, clip: 8, reserve: 32, capacity: 8, combat, bonus: CombatBonus::default() }), ..me(now) };
            for record in brain.think(&m, &world, &mut roam) {
                shots += record.actions.iter().filter(|a| matches!(a, Action::Weapon(w) if !w.pellets.is_empty())).count();
            }
            for cmd in brain.take_commands() {
                if matches!(cmd, BotCommand::Aim(true)) { aimed = true; }
            }
        }
        assert!(aimed, "shotgun bot must emit Aim(true) at 10 m");
        assert!(shots > 0, "shotgun bot must fire after ADS settle at 10 m");
    }

    #[test]
    fn cloaked_enemy_is_invisible_to_weak_bots_and_delayed_ping_only_for_strong_bots() {
        let navigation = floor();
        let mut roam = Roam::new(Vec::new(), Ledges::default());
        let cloaked = [Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [0., 0., 10.], heading: PI,
            alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true, cloaked: true }];
        let world = World { enemies: &cloaked, allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: Some(&navigation) };

        let mut weak = Brain::new(super::super::Difficulty::Weak, 1);
        for tick in 0..90u64 {
            weak.think(&me(1000 + tick * 33), &world, &mut roam);
        }
        assert!(weak.target.is_none(), "Weak bots must never see or target a cloaked Echelon player");

        let mut strong = Brain::new(super::super::Difficulty::Strong, 1);
        // Before the 650 ms shimmer-spot delay, Strong must not have acquired the cloaked player yet.
        for tick in 0..15u64 {
            strong.think(&me(1000 + tick * 33), &world, &mut roam);
        }
        assert!(strong.target.is_none(), "Strong bots must not immediately acquire a cloaked player");
        // After the shimmer delay, Strong receives a delayed ping at the cloaked player's position.
        for tick in 15..35u64 {
            strong.think(&me(1000 + tick * 33), &world, &mut roam);
        }
        let target = strong.target.expect("Strong bots should receive a delayed shimmer ping");
        assert_eq!(target.position, [0., 0., 10.]);
        // Moving the cloaked player between pings must NOT immediately update Strong's tracked position.
        let moved = [Soldier { position: [5., 0., 10.], ..cloaked[0] }];
        let moved_world = World { enemies: &moved, ..world };
        strong.think(&me(1000 + 36 * 33), &moved_world, &mut roam);
        assert_eq!(strong.target.unwrap().position, [0., 0., 10.], "between pings Strong must hold stale ping position");
    }

    #[test]
    fn shotgun_bot_holds_fire_beyond_close_range_cap() {
        let build = crate::build::season3();
        let db = Id::from_guid("6ACD23B05FA87974000341C5CB55E892").unwrap(); // Double-Barrel (ranges[0] = 15m, capped at 12m)
        let combat = &build.combat.weapons[&db];
        let navigation = floor();
        let mut roam = Roam::new(Vec::new(), Ledges::default());
        let far = [Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [0., 0., 14.], heading: PI,
            alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true, cloaked: false }];
        let world = World { enemies: &far, allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: Some(&navigation) };
        let mut brain = Brain::new(super::super::Difficulty::Strong, 3);
        brain.control_mode = ControlMode::Hold;
        let mut shots = 0;
        for tick in 0..80u64 {
            let now = 1000 + tick * 33;
            let m = Me { weapon: Some(Held { item: Id { low: 3, high: 1 }, item_type: db, clip: 2, reserve: 32, capacity: 2, combat, bonus: CombatBonus::default() }), ..me(now) };
            for record in brain.think(&m, &world, &mut roam) {
                shots += record.actions.iter().filter(|a| matches!(a, Action::Weapon(w) if !w.pellets.is_empty())).count();
            }
        }
        assert_eq!(shots, 0, "shotgun bot must not snipe at 14 m");
    }
}

#[cfg(test)]
mod arena_tests {
    use super::*;
    use super::super::super::{collision, navigation};

    /// Arena's navigation and collision from the installed data packs.
    fn arena() -> (&'static crate::build::MatchMap, &'static Navigation, &'static Collision) {
        static LOADED: std::sync::Once = std::sync::Once::new();
        LOADED.call_once(|| {
            let data = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
            navigation::load(&data).unwrap();
            collision::load(&data).unwrap();
        });
        let build = crate::build::season3();
        let map = build.matchmaking.maps.iter().find(|map| map.key == "arena").unwrap();
        (map, navigation::for_map(build, map).unwrap(), collision::for_map(build, map, 0).unwrap())
    }

    #[test]
    #[ignore = "requires the installed data packs"]
    fn national_zoo_escort_has_flanks_from_its_opening_spawns() {
        arena(); // Load the shared navigation and collision packs.
        let build = crate::build::season3();
        let map = build.matchmaking.maps.iter().find(|map| map.key == "national-zoo").unwrap();
        let navigation = navigation::for_map(build, map).unwrap();
        let collision = collision::for_map(build, map, 0).unwrap();
        let loading = map.loading.as_ref().unwrap();
        let spawns = &loading.spawns["escort"];
        let objective = loading.escort.as_ref().unwrap().path[0];
        let seeds: Vec<_> = loading.respawns["escort"].iter().flatten().map(|spawn| spawn.position).collect();
        let ledges = navigation.ledges(|from, to| collision.obstacle(from, to).is_none());
        let mut roam = Roam::new(navigation.spread(&seeds, ROAM_SPACING, &ledges), ledges);
        for (side, team) in [Team::Alpha, Team::Bravo].into_iter().enumerate() {
            for (slot, spawn) in spawns[side].iter().enumerate() {
                let me = Me { conn: 1 + side * 16 + slot, team: Some(team), now: 1000, alive: true,
                    active: true, incarnation: 1, teleported: false, spawn: *spawn, origin: spawn.position, weapon: None,
                    attackers: Vec::new(), health_ratio: 1., kit: BotKit::default(), hurt_allies: Vec::new(), hostile_devices: Vec::new() };
                let mut brain = Brain::new(super::super::Difficulty::Strong, slot as u64 + 1);
                brain.route_to_objective(&me, &mut roam, navigation, spawn.position, objective, objective);
            }
            assert!(roam.approaches.values().any(|claim| claim.team == team && claim.staging.is_none()));
            assert!(roam.approaches.values().any(|claim| claim.team == team && claim.staging.is_some()),
                "team {team:?} could not reach a side approach");
        }
    }

    #[test]
    #[ignore = "requires the installed data packs"]
    fn bots_roam_arena_from_every_spawn() {
        let (map, navigation, collision) = arena();
        let loading = map.loading.as_ref().unwrap();
        let seeds: Vec<[f32; 3]> = loading.respawns["tdm"].iter().flatten().map(|spawn| spawn.position).collect();
        let ledges = navigation.ledges(|from, to| collision.obstacle(from, to).is_none());
        let mut roam = Roam::new(navigation.spread(&seeds, ROAM_SPACING, &ledges), ledges);
        println!("{} roam goals", roam.points.len());
        let world = World { enemies: &[], allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: Some(navigation) };
        let (mut mantles, mut highest) = (0, 0f32);
        for (team, spawns) in loading.spawns["tdm"].iter().enumerate() {
            for (slot, &spawn) in spawns.iter().enumerate() {
                let mut brain = Brain::new(super::super::Difficulty::Medium, 11 + slot as u64);
                let me = |now| Me { conn: team * 100 + slot, team: None, now, alive: true, active: true, incarnation: 1, teleported: false, spawn, origin: spawn.position, weapon: None,
                    attackers: Vec::new(), health_ratio: 1., kit: BotKit::default(), hurt_allies: Vec::new(), hostile_devices: Vec::new() };
                let mut travelled = 0.;
                let mut last = spawn.position;
                for tick in 0..1800u64 {
                    for record in brain.think(&me(tick * 33), &world, &mut roam) {
                        let at = std::array::from_fn(|axis| spawn.position[axis] + record.offset[axis]);
                        travelled += distance(at, last);
                        assert!(flat_length(sub(at, last)) <= SPRINT_SPEED * RECORD_MS as f32 / 1000. + 0.05, "{last:?} -> {at:?}");
                        last = at;
                        mantles += record.actions.iter().filter(|action| matches!(action, Action::Navigation { mantle: Some(_), .. })).count();
                        highest = highest.max(at[1] - spawn.position[1]);
                    }
                }
                assert!(travelled > 150., "team {team} slot {slot} moved only {travelled} m in a minute");
            }
        }
        println!("{mantles} mantles, highest {highest} m above a spawn");
        assert!(mantles > 0, "bots climb onto high ground");
    }


    /// Both teams' bots for a minute at once, each seeing the other team's bots that map collision leaves in
    /// sight when `fight`; returns how far apart teammates stand on average.
    fn simulate_arena(fight: bool) -> f32 {
        let (map, navigation, collision) = arena();
        let loading = map.loading.as_ref().unwrap();
        let seeds: Vec<[f32; 3]> = loading.respawns["tdm"].iter().flatten().map(|spawn| spawn.position).collect();
        let ledges = navigation.ledges(|from, to| collision.obstacle(from, to).is_none());
        let mut roam = Roam::new(navigation.spread(&seeds, ROAM_SPACING, &ledges), ledges);
        let mut bots: Vec<_> = loading.spawns["tdm"].iter().enumerate().flat_map(|(team, spawns)| spawns.iter().enumerate()
            .map(move |(slot, &spawn)| (team, team * 100 + slot, spawn, Brain::new(super::super::Difficulty::Medium, 11 + slot as u64),
                // Spawns lie a little above the ground the bots walk on.
                navigation.snap(spawn.position).unwrap(), false)))
            .collect();
        let (mut spacing, mut samples) = (0., 0);
        for tick in 1..1800u64 {
            let soldiers: Vec<_> = bots.iter().map(|&(team, conn, _, _, at, _)| (team, Soldier { conn, entity: Some(Id { low: conn as u64, high: 1 }),
                position: at, heading: 0., alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true , cloaked: false})).collect();
            for (team, conn, spawn, brain, at, traversing) in &mut bots {
                let enemies: Vec<Soldier> = soldiers.iter().filter(|(other, _)| fight && other != team)
                    .map(|&(_, soldier)| Soldier { in_sight: collision.obstacle(above(*at, EYE_HEIGHT), above(soldier.position, EYE_HEIGHT)).is_none(), ..soldier })
                    .collect();
                let allies: Vec<[f32; 3]> = soldiers.iter().filter(|(other, soldier)| other == team && soldier.conn != *conn)
                    .map(|(_, soldier)| soldier.position).collect();
                let world = World { enemies: &enemies, allies: &allies, barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: Some(navigation) };
                let me = Me { conn: *conn, team: None, now: tick * 33, alive: true, active: true, incarnation: 1, teleported: false, spawn: *spawn, origin: spawn.position,
                    weapon: None, attackers: Vec::new(), health_ratio: 1., kit: BotKit::default(), hurt_allies: Vec::new(), hostile_devices: Vec::new() };
                for record in brain.think(&me, &world, &mut roam) {
                    let next: [f32; 3] = std::array::from_fn(|axis| spawn.position[axis] + record.offset[axis]);
                    for action in &record.actions {
                        if let Action::Navigation { mantle, .. } = action { *traversing = mantle.is_some(); }
                    }
                    // Only a mantle or a drop changes height faster than a staircase; a new route may start a small step away.
                    assert!(*traversing || !brain.traverse.is_empty() || (next[1] - at[1]).abs() <= flat_length(sub(next, *at)) + 0.2,
                        "bot {conn} jumped from {at:?} to {next:?}");
                    *at = next;
                }
            }
            if tick >= 300 && tick % 30 == 0 {
                for &(team, conn, _, _, at, _) in &bots {
                    spacing += bots.iter().filter(|other| other.0 == team && other.1 != conn).map(|other| distance(other.4, at)).fold(f32::INFINITY, f32::min);
                    samples += 1;
                }
            }
        }
        spacing / samples as f32
    }

    #[test]
    #[ignore = "requires the installed data packs"]
    fn roaming_bots_spread_over_arena_and_fighting_bots_stay_on_the_ground() {
        let roaming = simulate_arena(false);
        // Immortal bots fight on in the middle of the map; this run checks their movement.
        let fighting = simulate_arena(true);
        println!("teammates {roaming} m apart roaming, {fighting} m fighting");
        assert!(roaming > 14., "roaming teammates move in groups: {roaming} m apart");
    }

    /// Maps with many ledges, where routes often end on a portal or a ledge edge.
    #[test]
    #[ignore = "requires the installed data packs"]
    fn bots_mantle_and_drop_only_at_their_ledges() {
        arena();
        let build = crate::build::season3();
        for (key, mode) in [("arena", "tdm"), ("el-barrio", "tdm"), ("mayday", "tdm"), ("brooklyn", "tdm"),
            ("echelon-hq", "tdm"), ("killstar-temple", "tdm"), ("rockefeller-center", "tdm"), ("national-zoo", "escort")] {
            let map = build.matchmaking.maps.iter().find(|map| map.key == key).unwrap();
            let (navigation, collision) = (navigation::for_map(build, map).unwrap(), collision::for_map(build, map, 0).unwrap());
            let spawns = &map.loading.as_ref().unwrap().spawns[mode];
            let seeds: Vec<[f32; 3]> = spawns.iter().flatten().map(|spawn| spawn.position).collect();
            let ledges = navigation.ledges(|from, to| collision.obstacle(from, to).is_none());
            let mut roam = Roam::new(navigation.spread(&seeds, ROAM_SPACING, &ledges), ledges);
            let world = World { enemies: &[], allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: Some(navigation) };
            let mut mantles = 0;
            for (team, spawns) in spawns.iter().enumerate() {
                for (slot, &spawn) in spawns.iter().enumerate() {
                    let mut brain = Brain::new(super::super::Difficulty::Medium, 11 + slot as u64);
                    let me = |now| Me { conn: team * 100 + slot, team: None, now, alive: true, active: true, incarnation: 1, teleported: false, spawn, origin: spawn.position,
                        weapon: None, attackers: Vec::new(), health_ratio: 1., kit: BotKit::default(), hurt_allies: Vec::new(), hostile_devices: Vec::new() };
                    let mut last = spawn.position;
                    for tick in 0..1800u64 {
                        for record in brain.think(&me(tick * 33), &world, &mut roam) {
                            let at = std::array::from_fn(|axis| spawn.position[axis] + record.offset[axis]);
                            // Sprinting and a mantle's rise move well under these per record; a 4 m fall and a curb come closest.
                            assert!(flat_length(sub(at, last)) < 0.2 && (at[1] - last[1]).abs() < 0.5, "{key}: bot jumped from {last:?} to {at:?}");
                            if brain.traverse.is_empty() && brain.jump_step == 0 {
                                let snapped = navigation.snap(at).unwrap_or_else(|| panic!("{key}: bot off navmesh at {at:?}"));
                                assert!(distance(at, snapped) < 0.35, "{key}: bot {at:?} drifted {:.2}m from navmesh {snapped:?}", distance(at, snapped));
                            }
                            for action in &record.actions {
                                if let Action::Navigation { mantle: Some(mantle), .. } = action {
                                    mantles += 1;
                                    let foot = lerp(mantle.foot[0], mantle.foot[1], 0.5);
                                    assert!(distance(mantle.position, foot) < 1., "{key}: mantle from {:?}, {foot:?} at its foot", mantle.position);
                                }
                            }
                            last = at;
                        }
                    }
                }
            }
            assert!(mantles > 0, "{key}: bots climb");
        }
    }

    /// Mantles players made in Arena: the foot and top edge centres their clients sent.
    const LOGGED_MANTLES: [([f32; 3], [f32; 3]); 6] = [
        ([-1806.31, -6.39, 765.92], [-1805.09, -4.46, 765.95]),
        ([-1803.73, -4.43, 766.63], [-1802.93, -2.34, 766.63]),
        ([-1785.22, -6.39, 766.85], [-1786.44, -4.5, 766.83]),
        ([-1793.73, -2.34, 768.85], [-1793.73, -1.08, 768.05]),
        ([-1804.09, -6.39, 760.4], [-1804.28, -5.13, 759.2]),
        ([-1770.22, -6.43, 772.71], [-1770.22, -5.13, 773.51])];

    #[test]
    #[ignore = "requires the installed data packs"]
    fn every_logged_arena_mantle_has_a_ledge_and_bots_climb_to_the_high_walkway() {
        let (map, navigation, collision) = arena();
        let ledges = navigation.ledges(|from, to| collision.obstacle(from, to).is_none());
        let off = |p: [f32; 3], [a, b]: [[f32; 3]; 2]| {
            let ab = sub(b, a);
            let t = (sub(p, a).iter().zip(ab).map(|(x, y)| x * y).sum::<f32>() / ab.iter().map(|v| v * v).sum::<f32>().max(1e-9)).clamp(0., 1.);
            distance(p, lerp(a, b, t))
        };
        // Clients stand and grip about 0.4 m beyond the navigation's edges.
        for (foot, top) in LOGGED_MANTLES {
            let nearest = ledges.list.iter().map(|ledge| off(foot, ledge.foot) + off(top, ledge.top)).fold(f32::INFINITY, f32::min);
            assert!(nearest < 1.2, "no ledge for the mantle at {foot:?}: {nearest}");
        }
        let spawn = map.loading.as_ref().unwrap().respawns["tdm"][0][0].position;
        let legs = navigation.route_over(&ledges, spawn, [-1793.64, -1.08, 767.8]);
        assert!(distance(legs.last().unwrap().end(), [-1793.64, -1.08, 767.8]) < 0.1);
    }

    #[test]
    fn burst_weapon_fires_three_round_bursts_with_authored_delay_not_full_auto() {
        let m16 = Id::from_guid("6ACD23B05E44B0A5000813F7AE5F5875").unwrap();
        let combat = &crate::build::season3().combat.weapons[&m16];
        assert_eq!(combat.rounds_per_burst, 3);
        assert_eq!(combat.burst_rpm, 1000.);
        assert_eq!(combat.rpm, 275.);

        let mut brain = Brain::new(super::super::Difficulty::Strong, 7);
        let mut roam = Roam::new(Vec::new(), Ledges::default());
        let enemy = Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [0., 0., 12.], heading: PI, alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true , cloaked: false};
        let world = World { enemies: &[enemy], allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: None };
        let mut shot_times = Vec::new();
        let mut clip = 30;
        for tick in 0..80u64 {
            let now = 1000 + tick * 33;
            let m = Me {
                weapon: Some(Held { item: Id { low: 3, high: 1 }, item_type: m16, clip, reserve: 90, capacity: 30, combat, bonus: CombatBonus::default() }),
                ..tests::me(now)
            };
            for record in brain.think(&m, &world, &mut roam) {
                for action in record.actions {
                    if let Action::Weapon(w) = action && w.ammo.kind == record::FIRE {
                        shot_times.push(record.clock);
                        clip = w.ammo.clip;
                    }
                }
            }
            if shot_times.len() >= 6 { break; }
        }
        assert!(shot_times.len() >= 6, "expected at least two 3-round bursts, got {shot_times:?}");
        let gap1 = shot_times[1] - shot_times[0];
        let gap2 = shot_times[2] - shot_times[1];
        let burst_pause = shot_times[3] - shot_times[2];
        let gap4 = shot_times[4] - shot_times[3];
        assert!(gap1 <= 96 && gap2 <= 96 && gap4 <= 96, "intra-burst gaps should match ~60ms (1000 RPM): {shot_times:?}");
        assert!(burst_pause >= 200, "post-burst pause should match ~218ms (275 RPM), not full-auto: {shot_times:?}");
    }

    #[test]
    fn marksman_bots_miss_more_land_fewer_headshots_and_fire_slower_than_the_weapon() {
        let mk20 = Id::from_guid("6ACD23B05EDFEACD000331C139446B47").unwrap();
        let m16 = Id::from_guid("6ACD23B05E44B0A5000813F7AE5F5875").unwrap();
        let combat = &crate::build::season3().combat.weapons[&mk20];
        assert!(is_marksman(mk20) && !is_marksman(m16));
        let enemy = Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [0., 0., 20.], heading: PI,
            alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true , cloaked: false};
        let world = World { enemies: &[enemy], allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[],
            collision: None, navigation: None };
        let sample = |item_type, cadence: f32| {
            let interval = (60_000. / (combat.rpm * cadence)).ceil() as u64;
            let mut hits = 0;
            let mut heads = 0;
            let head_part = super::super::super::damage_feedback::body_part(part_at(HEAD_HEIGHT));
            // Hold the ballistics constant to measure the effect of the bot's weapon-group aim policy.
            for seed in 1..=4096 {
                let mut weapon = Held { item: Id { low: 3, high: 1 }, item_type, clip: 10, reserve: 90, capacity: 10,
                    combat, bonus: CombatBonus::default() };
                let mut brain = Brain::new(super::super::Difficulty::Strong, seed);
                brain.engage(enemy, &Me { weapon: Some(weapon.clone()), ..tests::me(1000) });
                let target = brain.target.unwrap();
                brain.decided_at = target.seen_at;
                [brain.heading, brain.pitch] = angles(above(brain.position, EYE_HEIGHT), brain.aim_point(&target));
                (brain.aiming, brain.marksman_aim_since) = (true, Some(0));
                for clock in [target.ready_at, target.ready_at + interval] {
                    brain.handle_weapon(&mut weapon, clock, 0.016, 0., &world);
                    let Some(Action::Weapon(round)) = brain.actions.pop() else { panic!("expected a round at {clock}"); };
                    assert_eq!(brain.next_round, clock + interval);
                    if let Some(hit) = round.pellets[0].hit {
                        hits += 1;
                        heads += usize::from(hit.part == head_part);
                    }
                }
            }
            (hits, heads)
        };
        let (baseline_hits, baseline_heads) = sample(m16, 1.);
        let (marksman_hits, marksman_heads) = sample(mk20, MARKSMAN_CADENCE[super::super::Difficulty::Strong as usize]);
        assert!(marksman_hits > 0 && marksman_hits * 4 < baseline_hits * 3, "hits {marksman_hits}/{baseline_hits}");
        assert!(marksman_heads < baseline_heads, "headshots {marksman_heads}/{baseline_heads}");
    }

    #[test]
    fn sniper_bot_does_not_shoot_while_running_and_scopes_in_before_firing() {
        let tac50 = Id::from_guid("6ACD23B05EE02ED30003EAB4FBB06551").unwrap();
        let combat = &crate::build::season3().combat.weapons[&tac50];
        assert!(is_sniper(combat));

        let mut brain = Brain::new(super::super::Difficulty::Strong, 19);
        let mut roam = Roam::new(Vec::new(), Ledges::default());
        let enemy = Soldier { conn: 2, entity: Some(Id { low: 9, high: 1 }), position: [0., 0., 22.], heading: PI, alive: true, crouched: false, shield_part: None, aegis: false, in_sight: true , cloaked: false};
        let world = World { enemies: &[enemy], allies: &[], barriers: &[], forbidden_zones: &[], spawn_barriers: &[], cover: &[], collision: None, navigation: None };
        // Start running at full speed before seeing the enemy.
        brain.speed = RUN_SPEED;
        let mut saw_aim = false;
        let mut first_shot = None;
        for tick in 0..80u64 {
            let now = 1000 + tick * 33;
            let m = Me {
                weapon: Some(Held { item: Id { low: 4, high: 1 }, item_type: tac50, clip: 5, reserve: 20, capacity: 5, combat, bonus: CombatBonus::default() }),
                ..tests::me(now)
            };
            let records = brain.think(&m, &world, &mut roam);
            for cmd in brain.take_commands() {
                if matches!(cmd, BotCommand::Aim(true)) { saw_aim = true; }
            }
            for record in records {
                for action in record.actions {
                    if let Action::Weapon(w) = action && w.ammo.kind == record::FIRE {
                        assert!(brain.speed <= SNIPER_ADS_SPEED + 0.4, "sniper fired while moving at {} m/s", brain.speed);
                        assert!(saw_aim, "sniper fired without ADS");
                        first_shot.get_or_insert(record.clock);
                    }
                }
            }
            if first_shot.is_some() { break; }
        }
        assert!(first_shot.is_some(), "sniper should fire once slowed and scoped in");
        assert!(first_shot.unwrap() >= 1000 + SNIPER_ADS_MS, "sniper fired before ADS settle time: {first_shot:?}");
    }
}
