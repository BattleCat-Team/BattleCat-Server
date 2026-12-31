//! The Practice Zone's two timed runs, as `scr_trainingfield_MovementZone` and `scr_trainingfield_ShootingRangeMiniGame`
//! ran them: the Assault Course and the Firing Range's challenge. The clients leave their logic to the server.
use crate::{build::Build, content::{PracticeVolume}, wire::{Id, IdTable, Writer}};

use super::{data_storage::{self, Item, Value}, events, match_info::{self, PracticeNotice, PracticePlace}, object_state,
    practice_targets::Targets, skills, world::LOCAL_PLAYER, zone_control};

const fn id(low: u64, high: u64) -> Id { Id { low, high } }

const TICK_SOUND: Id = id(0x4790_DDDE_0004_89AD, 0x4FEB_667E_BF4F_9084);
const LAST_TICK_SOUND: Id = id(0x4CF9_38C0_5EA9_CF6E, 0xF2DC_2F65_69AA_E59F);
const COUNTDOWN_SECONDS: u32 = 3;
const SECOND_MS: u64 = 1000;
/// `player_lockmovement_shootingrange`: holds the player in place for some seconds, without weapons if its flag is set.
const LOCK_SCRIPT: Id = id(0x93D8_B0CA_60D0_A662, 0x0011_6F0F_19D4_5401);

/// Counts 3, 2, 1, 0 with a sound for each.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Countdown {
    next: u64,
    left: u32,
}

impl Countdown {
    fn start(now: u64) -> Self { Self { next: now + SECOND_MS, left: COUNTDOWN_SECONDS } }

    /// Whether a second has passed.
    fn passes(&mut self, now: u64) -> bool {
        if self.left == 0 || now < self.next { return false; }
        self.left -= 1;
        self.next += SECOND_MS;
        true
    }

    fn sound(self) -> Id { if self.left == 0 { LAST_TICK_SOUND } else { TICK_SOUND } }
}

fn play(build: &Build, ids: &mut IdTable, sounds: &[Id]) -> Vec<u8> {
    let mut frames = events::announce(build, ids, sounds);
    for &sound in sounds { frames.extend(events::agent_audio(build, LOCAL_PLAYER, sound, ids)); }
    frames
}

fn lock(build: &Build, ids: &mut IdTable, instance: Id, seconds: u32) -> Vec<u8> {
    let argument = |type_name: &str, text: String| skills::Argument { type_name: type_name.to_owned(), text };
    let mut frames = events::announce(build, ids, &[LOCK_SCRIPT, instance]);
    frames.extend(skills::StartRequest { actor: LOCAL_PLAYER, scripts: [LOCK_SCRIPT, Id::NULL, Id::NULL], instance,
        arguments: vec![argument("float", seconds.to_string()), argument("bool", "true".to_owned())], flags: 0,
        reused_instance: false }.message(ids, build));
    frames
}

/// Interaction states of props, and whether each takes interactions.
fn interactions(build: &Build, ids: &IdTable, props: &[Id], state: i32, enabled: bool) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    zone_control::write_prop_states(&mut w, props, state, enabled);
    w.into_message(build.events.object_state)
}

/// The Assault Course's volumes. The clients' map no longer has all of them.
const COURSE_ENTRY: PracticeVolume = PracticeVolume::Box { center: [-695.0038, 28.6455, 246.1055], size: [69.079, 8.2057, 55.2113] };
const COURSE_START: PracticeVolume = PracticeVolume::Box { center: [-722.8003, 25.7761, 263.1087], size: [2.0755, 2.4667, 3.0127] };
const COURSE_END: PracticeVolume = PracticeVolume::Box { center: [-726.983, 28.1505, 254.5263], size: [5.9297, 7.2156, 1.3003] };
/// Behind the start: whoever goes back there gives up.
const COURSE_FAIL: PracticeVolume = PracticeVolume::Box { center: [-727.4875, 28.1505, 263.5652], size: [4.9199, 7.2156, 16.6628] };
/// Keeps the player in the start until the countdown is over.
const GATE: Id = id(0x93D8_B0CA_6185_43BA, 0x000A_E222_B7EA_8125);
pub const COURSE_TARGETS: [Id; 18] = [
    id(0x93D8_B0CA_6185_41DC, 0x000A_D3D5_96B5_7C34), id(0x93D8_B0CA_6185_41DC, 0x000A_D3D7_9F8A_A84C),
    id(0x6DA7_9C2F_61A9_E9FB, 0x0007_E1B2_02F2_E107), id(0x93D8_B0CA_6185_41DC, 0x000A_D3DE_AA60_1B00),
    id(0x93D8_B0CA_6185_41DC, 0x000A_D3E1_7311_0FC4), id(0x93D8_B0CA_6185_41DC, 0x000A_D3E3_F8A9_5FA9),
    id(0x6DA7_9C2F_61A9_EA54, 0x0007_E4C2_ABEA_3A2D), id(0x93D8_B0CA_6185_41DC, 0x000A_D3CE_4C82_DB57),
    id(0x93D8_B0CA_6185_41DC, 0x000A_D3CF_A9C6_A51E), id(0x93D8_B0CA_6185_41DC, 0x000A_D3D1_C41B_F2D7),
    id(0x93D8_B0CA_6185_41DC, 0x000A_D3D0_9862_F4BC), id(0x93D8_B0CA_6185_41DC, 0x000A_D3C7_3313_B238),
    id(0x6DA7_9C2F_61A9_EB04, 0x0007_FE27_0539_A9E9), id(0x6DA7_9C2F_61A9_EB04, 0x0007_FE28_2427_0160),
    id(0x6DA7_9C2F_61A9_EB3F, 0x0007_FFFD_43DA_E6D1), id(0x93D8_B0CA_6185_41DC, 0x000A_D3C3_36EA_948E),
    id(0x93D8_B0CA_6185_41DC, 0x000A_D3C4_453F_1E83), id(0x93D8_B0CA_6185_41DC, 0x000A_D3CA_C6FD_469A),
];
/// The middle of each target's disc, where the clients' map has it.
const TARGET_CENTRES: [[f32; 3]; COURSE_TARGETS.len()] = [
    [-710.750, 26.319, 260.317], [-713.286, 26.224, 268.826], [-695.382, 26.322, 268.109],
    [-698.196, 25.999, 258.777], [-698.061, 26.615, 258.399], [-678.862, 26.655, 262.853],
    [-678.862, 26.655, 263.709], [-679.255, 26.371, 245.723], [-678.302, 26.375, 244.567],
    [-684.878, 30.088, 236.414], [-680.228, 30.252, 234.462], [-697.724, 26.520, 235.534],
    [-710.496, 30.145, 245.814], [-710.496, 30.145, 245.104], [-727.139, 28.717, 230.532],
    [-722.303, 28.515, 244.821], [-728.754, 27.657, 253.373], [-725.323, 28.189, 243.141],
];
/// The size of that disc.
pub const TARGET_RADIUS: f32 = 0.22;
/// Where a prop's disc is, if it is a course target.
pub fn target_centre(prop: Id) -> Option<[f32; 3]> {
    COURSE_TARGETS.iter().position(|&target| target == prop).map(|index| TARGET_CENTRES[index])
}

/// Outside a run a target stands up again after this long.
const TARGET_RETURN_MS: u64 = 2000;
/// `ShootingRange_PenaltyPerTargetMovementZone`, which the HUD adds to the time.
const PENALTY_SECONDS: usize = 3;
const COURSE_START_SOUND: Id = id(0x4F6B_0196_2A67_7599, 0xF5FC_AE39_81C4_F285);
const COURSE_END_SOUND: Id = id(0x4E74_E1F9_64DB_4CDC, 0xF4D9_3B24_179A_09A2);
const COURSE_FAIL_SOUNDS: [Id; 2] = [id(0x44E0_FD97_5693_DD67, 0x04CF_2524_D956_4F89), id(0x4DA1_00EC_1FCC_7B67, 0x9A3B_86E8_F68A_4F8A)];
/// The course's music, which had a script of its own: the start sound begins the first track, and each section of the course, reached in
/// this order, changes to the next one: The Division, Rainbow Six, Far Cry New Dawn and Splinter Cell. The game dropped the
/// third from its sound banks and our client puts it back; without it Rainbow Six plays on.
const COURSE_TRACKS: [(PracticeVolume, Id); 4] = [
    (PracticeVolume::Box { center: [-705.2596, 27.1646, 268.7433], size: [3.9212, 3.6454, 6.0562] },
        id(0x4830_88A7_087A_E0CD, 0x8264_4E6B_B4E2_41B7)),
    (PracticeVolume::Box { center: [-681.9927, 27.0127, 253.5651], size: [2.7214, 4.3833, 0.5323] },
        id(0x40DC_DF9C_6E3C_60BB, 0x6F15_3AB9_BF62_C180)),
    (PracticeVolume::Box { center: [-686.9462, 30.4255, 238.4145], size: [2.4086, 3.0072, 2.7449] },
        id(0x4547_5A0F_7FB8_4452, 0xF188_1594_A1BF_C9BB)),
    (PracticeVolume::Box { center: [-716.3347, 28.8662, 229.5101], size: [2.8969, 3.0072, 2.053] },
        id(0x4375_3A00_1382_C9FD, 0x4BA3_8F9E_C8A7_37AE)),
];
/// In front of the start. Coming here starts the course's music, muted: the sounds above only choose its track.
const COURSE_MUSIC: PracticeVolume = PracticeVolume::Box { center: [-726.929, 26.036, 263.1], size: [3.8648, 1.9113, 4.5483] };
const COURSE_MUSIC_SOUND: Id = COURSE_FAIL_SOUNDS[1];
/// The player's body, from the feet up.
const BODY_RADIUS: f32 = 0.4;
const BODY_HEIGHT: f32 = 1.8;

/// Whether any of the body of a player who stands at `at` is in a box. The music's volumes hang above the ground, and one
/// is so thin that a fast player's feet would pass it between two ticks.
fn touches(volume: &PracticeVolume, at: [f32; 3]) -> bool {
    let PracticeVolume::Box { center, size } = volume else { return volume.contains(at) };
    let body = PracticeVolume::Box { center: [center[0], center[1] - BODY_HEIGHT / 2., center[2]],
        size: [size[0] + 2. * BODY_RADIUS, size[1] + BODY_HEIGHT, size[2] + 2. * BODY_RADIUS] };
    body.contains(at)
}
/// The lock's instances, one per run; the challenge's follow.
const FIRST_LOCK: u64 = 0x1_3000;
const LOCKS: u64 = 0x800;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
enum Run {
    #[default]
    Free,
    Countdown(Countdown),
    Running { since: u64 },
}

#[derive(Debug, Clone, PartialEq)]
pub struct AssaultCourse {
    owner: Id,
    zone: PracticeVolume,
    run: Run,
    inside: bool,
    in_entry: bool,
    in_start: bool,
    at_music: bool,
    /// Whether the music has been started, muted or not.
    music: bool,
    /// How many of the course's track changes this run has heard.
    tracks: usize,
    /// When the HUD stops showing the countdown's end.
    countdown_shown_until: Option<u64>,
    failed: bool,
    seconds: f32,
    best: f32,
    /// Targets shot, and when each stands up again outside a run.
    down: [Option<u64>; COURSE_TARGETS.len()],
    killed: usize,
    penalty: usize,
    runs: u64,
}

impl AssaultCourse {
    pub fn new(owner: Id, zone: PracticeVolume) -> Self {
        // The script's first best time is 1800 s.
        Self { owner, zone, run: Run::Free, inside: false, in_entry: false, in_start: false, at_music: false, music: false, tracks: 0, countdown_shown_until: None, failed: false,
            seconds: 0., best: 1800., down: [None; COURSE_TARGETS.len()], killed: 0, penalty: 0, runs: 0 }
    }

    pub fn initialize(&mut self, build: &Build, ids: &mut IdTable) -> Vec<u8> {
        *self = Self { runs: self.runs, ..Self::new(self.owner, self.zone.clone()) };
        let mut frames = events::announce(build, ids, &COURSE_TARGETS);
        frames.extend(events::announce(build, ids, &[self.owner, GATE]));
        frames.extend(self.restart(build, ids));
        frames.extend(self.show(build, ids));
        frames
    }

    pub fn state(&self) -> serde_json::Value {
        serde_json::json!({"run": format!("{:?}", self.run), "inside": self.inside, "killed": self.killed, "penalty": self.penalty,
            "seconds": self.seconds, "best": self.best, "failed": self.failed,
            "down": (0..self.down.len()).filter(|&target| self.down[target].is_some()).collect::<Vec<_>>()})
    }

    fn show(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let left = match self.run { Run::Countdown(countdown) => countdown.left, _ => 0 };
        let fields = [
            ("myIsPlayerInsideZone", Value::Bool(self.inside)),
            ("myIsStartingCountdownRun", Value::Bool(matches!(self.run, Run::Countdown(_)) || self.countdown_shown_until.is_some())),
            ("myIsChallengeRun", Value::Bool(matches!(self.run, Run::Running { .. }))),
            ("myTutorialCrouch", Value::Bool(true)),
            ("myCountdownTime", Value::Float(left as f32)),
            ("myIsFailingChallengeMZ", Value::Bool(self.failed)),
            ("myTimer", Value::Float(self.seconds)),
            ("myBestTimer", Value::Float(self.best)),
            ("myTargetsKilled", Value::Int(self.killed as i32)),
            ("myTargetsCount", Value::Int(COURSE_TARGETS.len() as i32)),
            ("myPenaltyTime", Value::Int(self.penalty as i32)),
        ];
        data_storage::update(build, self.owner, &[Item { kind: 0, fields: &fields }], ids)
    }

    /// Closes the gate and stands all targets up.
    fn restart(&mut self, build: &Build, ids: &IdTable) -> Vec<u8> {
        self.run = Run::Free;
        let mut frames = interactions(build, ids, &[GATE], 0, false);
        frames.extend(self.stand_all(build, ids));
        frames
    }

    fn stand_all(&mut self, build: &Build, ids: &IdTable) -> Vec<u8> {
        self.down = [None; COURSE_TARGETS.len()];
        stand(build, ids, &COURSE_TARGETS)
    }

    pub fn tick(&mut self, build: &Build, ids: &mut IdTable, now: u64, at: [f32; 3]) -> Vec<u8> {
        let before = self.clone();
        let mut frames = Vec::new();
        self.inside = self.zone.contains(at);
        let entered = |inside: bool, was: &mut bool| inside && !std::mem::replace(was, inside);
        if entered(COURSE_ENTRY.contains(at), &mut self.in_entry) {
            frames.extend(match_info::practice_notification(build, ids, PracticeNotice::Reminder, PracticePlace::AssaultCourse));
        }
        self.in_entry = COURSE_ENTRY.contains(at);
        let steps_in = entered(COURSE_START.contains(at), &mut self.in_start);
        self.in_start = COURSE_START.contains(at);
        // The first of these sounds stops what plays already, so that the music never plays twice.
        let at_music = touches(&COURSE_MUSIC, at);
        if entered(at_music, &mut self.at_music) && !matches!(self.run, Run::Running { .. }) {
            self.music = true;
            frames.extend(play(build, ids, &COURSE_FAIL_SOUNDS));
        }
        self.at_music = at_music;
        if self.countdown_shown_until.is_some_and(|until| now >= until) { self.countdown_shown_until = None; }
        match &mut self.run {
            Run::Free => {
                if steps_in { frames.extend(self.count_down(build, ids, now)); }
                let back: Vec<Id> = COURSE_TARGETS.iter().zip(&mut self.down)
                    .filter_map(|(&target, down)| down.take_if(|at| now >= *at).map(|_| target)).collect();
                frames.extend(stand(build, ids, &back));
            }
            Run::Countdown(countdown) => {
                if countdown.passes(now) {
                    let countdown = *countdown;
                    frames.extend(play(build, ids, &[countdown.sound()]));
                    if countdown.left == 0 { frames.extend(self.start(build, ids, now)); }
                }
            }
            Run::Running { since } => {
                if COURSE_END.contains(at) {
                    self.seconds = now.saturating_sub(*since) as f32 / 1000.;
                    self.best = self.best.min(self.seconds);
                    self.penalty = (COURSE_TARGETS.len() - self.killed) * PENALTY_SECONDS;
                    self.music = false;
                    frames.extend(play(build, ids, &[COURSE_END_SOUND]));
                    frames.extend(match_info::practice_notification(build, ids, PracticeNotice::Completed, PracticePlace::AssaultCourse));
                    frames.extend(self.restart(build, ids));
                } else if !self.inside || COURSE_FAIL.contains(at) {
                    (self.killed, self.failed) = (0, true);
                    self.music = true;
                    frames.extend(play(build, ids, &COURSE_FAIL_SOUNDS));
                    frames.extend(match_info::practice_notification(build, ids, PracticeNotice::Abandoned, PracticePlace::AssaultCourse));
                    frames.extend(self.restart(build, ids));
                } else if let Some(&(_, track)) = COURSE_TRACKS.get(self.tracks).filter(|(section, _)| touches(section, at)) {
                    self.tracks += 1;
                    frames.extend(play(build, ids, &[track]));
                }
            }
        }
        if *self != before { frames.extend(self.show(build, ids)); }
        frames
    }

    fn count_down(&mut self, build: &Build, ids: &mut IdTable, now: u64) -> Vec<u8> {
        self.run = Run::Countdown(Countdown::start(now));
        (self.failed, self.penalty, self.killed) = (false, 0, 0);
        self.runs += 1;
        let mut frames = self.stand_all(build, ids);
        frames.extend(lock(build, ids, Id { low: FIRST_LOCK + self.runs % LOCKS, ..LOCAL_PLAYER }, COUNTDOWN_SECONDS));
        frames.extend(play(build, ids, &[TICK_SOUND]));
        frames
    }

    fn start(&mut self, build: &Build, ids: &mut IdTable, now: u64) -> Vec<u8> {
        self.run = Run::Running { since: now };
        self.countdown_shown_until = Some(now + SECOND_MS);
        self.tracks = 0;
        let mut frames = self.stand_all(build, ids);
        frames.extend(interactions(build, ids, &[GATE], 1, false));
        if !std::mem::replace(&mut self.music, true) { frames.extend(play(build, ids, &[COURSE_MUSIC_SOUND])); }
        frames.extend(play(build, ids, &[COURSE_START_SOUND]));
        frames.extend(match_info::practice_notification(build, ids, PracticeNotice::Started, PracticePlace::AssaultCourse));
        frames
    }

    /// A hit of the player's on a prop: a standing target falls.
    pub fn hit(&mut self, build: &Build, ids: &IdTable, prop: Id, now: u64) -> Vec<u8> {
        let Some(target) = COURSE_TARGETS.iter().position(|&target| target == prop) else { return Vec::new() };
        if self.down[target].is_some() { return Vec::new(); }
        self.down[target] = Some(now + TARGET_RETURN_MS);
        let mut frames = interactions(build, ids, &[prop], 1, true);
        if matches!(self.run, Run::Running { .. }) {
            self.killed += 1;
            frames.extend(self.show(build, ids));
        }
        frames
    }

    /// The player's blast, fire or other damage that no client reports as a hit: every target falls whose centre is `struck`.
    pub fn strike(&mut self, build: &Build, ids: &IdTable, now: u64, struck: impl Fn([f32; 3]) -> bool) -> Vec<u8> {
        COURSE_TARGETS.iter().zip(TARGET_CENTRES).filter(|&(_, centre)| struck(centre))
            .flat_map(|(&target, _)| self.hit(build, ids, target, now)).collect()
    }
}

/// Stands course targets up, whole again.
fn stand(build: &Build, ids: &IdTable, targets: &[Id]) -> Vec<u8> {
    if targets.is_empty() { return Vec::new(); }
    let mut frames = object_state::prop_inputs(build, targets, &[], ids);
    frames.extend(interactions(build, ids, targets, 0, true));
    frames
}

/// The invisible prop at the Firing Range that takes the scoreboard key of players within 50 metres, once it is enabled.
pub const CHALLENGE_SWITCH: Id = id(0x93D8_B0CA_6185_411A, 0x000A_AE6A_9C1F_9382);
const RANGE_ENTRY: PracticeVolume = PracticeVolume::Box { center: [-776.8663, 28.1906, 265.917], size: [11.9785, 6.7644, 33.578] };
/// `ShootingRange_TargetMiniGameCount`.
const CHALLENGE_TARGETS: i32 = 10;
/// The lock outlasts the countdown by the second that the HUD shows its end.
const CHALLENGE_LOCK_SECONDS: u32 = COUNTDOWN_SECONDS + 1;
const CHALLENGE_START_SOUNDS: [Id; 2] = [id(0x478A_CDB0_A300_F653, 0x7FE9_57BF_9BAE_A3BD), id(0x490C_2FF8_71CA_9F97, 0x6382_F1B9_393F_D2B4)];
const CHALLENGE_END_SOUNDS: [Id; 2] = [id(0x4211_6DC9_9D2B_7293, 0x2092_B9A2_6006_1F94), id(0x489D_77B7_E7EB_2BBE, 0x87FE_95F2_7044_8FA0)];
const CHALLENGE_FAIL_SOUNDS: [Id; 2] = [id(0x4629_6840_954E_2951, 0xB68C_9F87_3D19_7495), id(0x49A8_E454_6345_12B6, 0xBA11_75CE_865B_39BE)];

#[derive(Debug, Clone, PartialEq)]
pub struct RangeChallenge {
    owner: Id,
    zone: PracticeVolume,
    run: Run,
    inside: bool,
    in_entry: bool,
    /// After a run the switch and the targets come back at this time.
    rests_until: Option<u64>,
    failed: bool,
    seconds: f32,
    best: Option<f32>,
    remaining: i32,
    runs: u64,
}

impl RangeChallenge {
    pub fn new(owner: Id, zone: PracticeVolume) -> Self {
        Self { owner, zone, run: Run::Free, inside: false, in_entry: false, rests_until: None, failed: false, seconds: 0., best: None,
            remaining: 0, runs: 0 }
    }

    pub fn initialize(&mut self, build: &Build, ids: &mut IdTable) -> Vec<u8> {
        *self = Self { runs: self.runs, ..Self::new(self.owner, self.zone.clone()) };
        let mut frames = events::announce(build, ids, &[self.owner, CHALLENGE_SWITCH]);
        frames.extend(self.show(build, ids));
        frames
    }

    pub fn state(&self) -> serde_json::Value {
        serde_json::json!({"run": format!("{:?}", self.run), "inside": self.inside, "remaining": self.remaining,
            "seconds": self.seconds, "best": self.best, "failed": self.failed})
    }

    fn show(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let left = match self.run { Run::Countdown(countdown) => countdown.left, _ => 0 };
        let fields = [
            ("myIsStartingCountdownRun", Value::Bool(matches!(self.run, Run::Countdown(_)))),
            ("myIsMiniGameRun", Value::Bool(matches!(self.run, Run::Running { .. }))),
            ("myIsFailingChallengeFR", Value::Bool(self.failed)),
            ("myMiniGameScore", Value::Float(self.seconds)),
            ("myMiniGameHighScore", Value::Float(self.best.unwrap_or(0.))),
            // The client spells it this way.
            ("myStartCoundownGameTimer", Value::Float(left as f32)),
            ("myIsPlayerInsideZone", Value::Bool(self.inside)),
            ("myTargetsRemaining", Value::Int(self.remaining)),
            ("myButtonAction", Value::Text("UIScoreboardInGame")),
            ("myActionLabel", Value::Text("Start Challenge")),
        ];
        data_storage::update(build, self.owner, &[Item { kind: 3, fields: &fields }], ids)
    }

    fn ready(&self) -> bool { self.inside && self.run == Run::Free && self.rests_until.is_none() }

    fn switch(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let mut w = Writer::with_ids(ids);
        zone_control::write_components(&mut w, &[(CHALLENGE_SWITCH, 0, self.ready())]);
        w.into_message(build.events.object_state)
    }

    /// The player's use of the switch.
    pub fn press(&mut self, build: &Build, ids: &mut IdTable, targets: &mut Targets, now: u64, clock: i64) -> Vec<u8> {
        if !self.ready() { return Vec::new(); }
        self.run = Run::Countdown(Countdown::start(now));
        self.failed = false;
        self.runs += 1;
        let mut frames = self.switch(build, ids);
        frames.extend(targets.hold_silhouettes(build, ids, clock));
        frames.extend(match_info::practice_notification(build, ids, PracticeNotice::Started, PracticePlace::RangeChallenge));
        frames.extend(lock(build, ids, self.lock_instance(), CHALLENGE_LOCK_SECONDS));
        frames.extend(play(build, ids, &[TICK_SOUND]));
        frames.extend(self.show(build, ids));
        frames
    }

    fn lock_instance(&self) -> Id { Id { low: FIRST_LOCK + LOCKS + self.runs % LOCKS, ..LOCAL_PLAYER } }

    pub fn tick(&mut self, build: &Build, ids: &mut IdTable, targets: &mut Targets, now: u64, clock: i64, at: [f32; 3]) -> Vec<u8> {
        let before = self.clone();
        let mut frames = Vec::new();
        self.inside = self.zone.contains(at);
        let in_entry = RANGE_ENTRY.contains(at);
        if in_entry && !self.in_entry {
            frames.extend(match_info::practice_notification(build, ids, PracticeNotice::Started, PracticePlace::FiringRange));
        }
        self.in_entry = in_entry;
        if self.rests_until.is_some_and(|until| now >= until) {
            self.rests_until = None;
            self.remaining = 0;
            frames.extend(targets.release_silhouettes(build, ids, clock));
        }
        let felled = targets.take_silhouettes_felled();
        if self.run != Run::Free && !self.inside {
            if matches!(self.run, Run::Countdown(_)) { frames.extend(skills::stop(build, LOCAL_PLAYER, self.lock_instance(), ids)); }
            (self.run, self.failed, self.rests_until) = (Run::Free, true, Some(now + SECOND_MS));
            frames.extend(play(build, ids, &CHALLENGE_FAIL_SOUNDS));
            frames.extend(match_info::practice_notification(build, ids, PracticeNotice::Abandoned, PracticePlace::RangeChallenge));
        }
        match &mut self.run {
            Run::Countdown(countdown) if countdown.left > 0 => {
                if countdown.passes(now) {
                    let countdown = *countdown;
                    frames.extend(play(build, ids, &[countdown.sound()]));
                    if countdown.left == 0 { frames.extend(play(build, ids, &CHALLENGE_START_SOUNDS)); }
                }
            }
            // The end of the countdown shows for a second.
            Run::Countdown(countdown) if now >= countdown.next => {
                self.run = Run::Running { since: now };
                self.remaining = CHALLENGE_TARGETS;
                frames.extend(targets.stand_random_silhouette(build, ids, clock));
            }
            &mut Run::Running { since } if felled > 0 => {
                self.remaining = (self.remaining - felled as i32).max(0);
                if self.remaining > 0 {
                    frames.extend(targets.stand_random_silhouette(build, ids, clock));
                } else {
                    self.seconds = now.saturating_sub(since) as f32 / 1000.;
                    self.best = Some(self.best.map_or(self.seconds, |best| best.min(self.seconds)));
                    (self.run, self.rests_until) = (Run::Free, Some(now + SECOND_MS));
                    frames.extend(play(build, ids, &CHALLENGE_END_SOUNDS));
                    frames.extend(match_info::practice_notification(build, ids, PracticeNotice::Completed, PracticePlace::RangeChallenge));
                }
            }
            _ => {}
        }
        if self.ready() != before.ready() { frames.extend(self.switch(build, ids)); }
        if *self != before { frames.extend(self.show(build, ids)); }
        frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::practice_stations::Stations;
    use crate::{build::{season2, season3}, content, wire::{FrameReader, Message}};

    const START: [f32; 3] = [-722.8, 25., 263.1];
    const ON_COURSE: [f32; 3] = [-700., 25., 250.];
    const END: [f32; 3] = [-727., 25., 254.5];
    const AT_RANGE: [f32; 3] = [-778., 24.5, 259.5];

    struct Player {
        build: &'static Build,
        stations: Stations,
        ids: IdTable,
        now: u64,
    }

    impl Player {
        fn new(build: &'static Build) -> Self {
            let mut player = Self { build, stations: Stations::default(), ids: IdTable::default(), now: 0 };
            player.ids.add(&[Id::NULL, LOCAL_PLAYER]);
            player.stations.initialize(build, &mut player.ids, content::get().practice_zone.spawn.position);
            player
        }

        /// Stands at a place for some time, in world ticks.
        fn stay(&mut self, at: [f32; 3], ms: u64) -> Vec<u8> {
            let until = self.now + ms;
            let mut frames = Vec::new();
            while self.now < until {
                self.now += 50;
                frames.extend(self.stations.tick(self.build, &mut self.ids, self.now, self.now as i64, at));
            }
            frames
        }

        fn shoot(&mut self, target: usize) { self.stations.hit(self.build, &self.ids, COURSE_TARGETS[target], self.now); }

        fn press(&mut self) -> Vec<u8> {
            self.stations.interact(self.build, &mut self.ids, CHALLENGE_SWITCH, self.now, self.now as i64)
        }

        fn course(&self) -> &AssaultCourse { self.stations.course.as_ref().unwrap() }
        fn challenge(&self) -> &RangeChallenge { self.stations.challenge.as_ref().unwrap() }
    }

    fn contains(frames: &[u8], part: &[u8]) -> bool { frames.windows(part.len()).any(|window| window == part) }

    fn notices(build: &Build, frames: &[u8]) -> usize {
        let mut stream = FrameReader::default();
        stream.push(frames);
        let mut count = 0;
        while let Some(frame) = stream.next_frame().unwrap() {
            if Some(Message::parse(&frame).unwrap().opcode) == build.events.game_mode_notification { count += 1; }
        }
        count
    }

    #[test]
    fn a_course_run_counts_down_and_charges_for_the_targets_left() {
        for build in [season2(), season3()] {
            let mut player = Player::new(build);
            assert!(player.stay(ON_COURSE, 100).len() > 1);
            assert!(player.stay(ON_COURSE, 1000).is_empty(), "nothing changes");
            player.stay(START, 2900);
            assert!(matches!(player.course().run, Run::Countdown(Countdown { left: 1, .. })));
            player.shoot(0);
            player.stay(START, 200);
            assert!(matches!(player.course().run, Run::Running { .. }));
            assert_eq!((player.course().killed, player.course().down[0]), (0, None), "shots before the start do not count");
            for target in [0, 1, 1, 2] { player.shoot(target); }
            player.stay(ON_COURSE, 5000);
            assert!(player.course().down[2].is_some(), "in a run a target stays down");
            assert_eq!(player.course().killed, 3);
            let frames = player.stay(END, 50);
            assert_eq!(notices(build, &frames), usize::from(build.events.game_mode_notification.is_some()));
            let course = player.course();
            assert_eq!((course.run, course.killed, course.penalty, course.failed), (Run::Free, 3, 45, false));
            assert!((5. ..5.3).contains(&course.seconds) && course.best == course.seconds);
            assert_eq!(course.down, [None; 18]);
        }
    }

    #[test]
    fn each_section_of_the_course_changes_the_music_once() {
        let sections = [[-705.3, 25., 268.7], [-682., 25.9, 252.9], [-687., 29., 238.4], [-716.3, 27.5, 229.5]];
        for build in [season2(), season3()] {
            let mut player = Player::new(build);
            let sounds = |frames: &[u8], player: &Player| {
                let mut ids = player.ids.clone();
                events::announce(build, &mut ids, &COURSE_TRACKS.map(|(_, track)| track));
                events::announce(build, &mut ids, &[COURSE_MUSIC_SOUND]);
                COURSE_TRACKS.iter().map(|&(_, track)| track).chain([COURSE_MUSIC_SOUND])
                    .filter(|&sound| contains(frames, &events::agent_audio(build, LOCAL_PLAYER, sound, &mut ids))).collect::<Vec<_>>()
            };
            let frames = player.stay(sections[0], 50);
            assert!(sounds(&frames, &player).is_empty(), "no music without a run");
            let frames = player.stay([-727., 25., 263.1], 500);
            assert_eq!(sounds(&frames, &player), [COURSE_MUSIC_SOUND], "it starts in front of the course");
            let frames = player.stay(START, 3100);
            assert!(sounds(&frames, &player).is_empty(), "and only once");
            assert!(matches!(player.course().run, Run::Running { .. }));
            let frames = player.stay(sections[1], 50);
            assert!(sounds(&frames, &player).is_empty(), "the sections come in order");
            for (section, (_, track)) in sections.into_iter().zip(COURSE_TRACKS) {
                let frames = player.stay(section, 500);
                assert_eq!(sounds(&frames, &player), [track]);
                player.stay(ON_COURSE, 50);
                let frames = player.stay(section, 50);
                assert!(sounds(&frames, &player).is_empty(), "each track starts once");
            }
            player.stay(END, 50);
            let frames = player.stay([-727., 25., 263.1], 500);
            assert_eq!(sounds(&frames, &player), [COURSE_MUSIC_SOUND]);
            player.stay(START, 3100);
            assert_eq!(player.course().tracks, 0, "the next run starts over");
            player.stay(END, 50);
            let frames = player.stay(START, 3100);
            assert_eq!(sounds(&frames, &player), [COURSE_MUSIC_SOUND], "whoever comes to the start another way hears it too");
        }
    }

    #[test]
    fn going_back_or_leaving_fails_the_course() {
        for place in [[-727.5, 25., 262.], [-750., 25., 290.]] {
            let mut player = Player::new(season3());
            player.stay(START, 3100);
            player.shoot(4);
            player.stay(place, 50);
            assert_eq!((player.course().run, player.course().failed, player.course().killed), (Run::Free, true, 0));
            assert_eq!(player.course().best, 1800.);
            player.stay(START, 50);
            assert!(matches!(player.course().run, Run::Countdown(_)) && !player.course().failed, "the start works again");
        }
    }

    #[test]
    fn course_targets_come_back_outside_a_run() {
        let mut player = Player::new(season3());
        player.stay(ON_COURSE, 50);
        player.shoot(7);
        player.stay(ON_COURSE, 1950);
        assert!(player.course().down[7].is_some());
        assert!(!player.stay(ON_COURSE, 50).is_empty());
        assert_eq!((player.course().down[7], player.course().killed), (None, 0));
    }

    #[test]
    fn the_range_challenge_shows_ten_targets_one_after_the_other() {
        for build in [season2(), season3()] {
            let mut player = Player::new(build);
            assert!(player.press().is_empty(), "too far away");
            player.stay(AT_RANGE, 50);
            assert!(!player.press().is_empty());
            assert!(player.press().is_empty(), "the client may report one press twice");
            assert!(player.stations.targets.standing_silhouettes().is_empty());
            player.stay(AT_RANGE, 3900);
            assert!(matches!(player.challenge().run, Run::Countdown(_)));
            player.stay(AT_RANGE, 150);
            let mut last = None;
            for remaining in (0..10).rev() {
                let standing = player.stations.targets.standing_silhouettes();
                assert!(standing.len() == 1 && last != Some(standing[0]));
                last = Some(standing[0]);
                player.stations.targets.fell(standing[0]);
                player.stay(AT_RANGE, 50);
                assert_eq!(player.challenge().remaining, remaining);
            }
            assert_eq!(player.challenge().run, Run::Free);
            assert!(player.challenge().best.is_some_and(|best| (0.4..=0.6).contains(&best)));
            assert!(player.press().is_empty(), "the switch rests");
            player.stay(AT_RANGE, 1000);
            assert_eq!(player.stations.targets.standing_silhouettes().len(), 11);
            assert!(!player.press().is_empty());
        }
    }

    #[test]
    fn leaving_the_range_fails_its_challenge() {
        for wait in [1000, 5000] {
            let mut player = Player::new(season3());
            player.stay(AT_RANGE, 50);
            player.press();
            player.stay(AT_RANGE, wait);
            player.stay(ON_COURSE, 50);
            assert_eq!((player.challenge().run, player.challenge().failed, player.challenge().best), (Run::Free, true, None));
            player.stay(ON_COURSE, 1000);
            assert_eq!((player.stations.targets.standing_silhouettes().len(), player.challenge().remaining), (11, 0));
        }
    }
}
