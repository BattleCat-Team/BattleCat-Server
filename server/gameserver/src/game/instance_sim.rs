//! Headless match simulator: runs full bot-only matches on a virtual clock to measure
//! tick cost, mantle frequency, kill-volume deaths, implausible moves, and objective pacing.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

static PROF_SIGHT_NS: AtomicU64 = AtomicU64::new(0);
static PROF_THINK_NS: AtomicU64 = AtomicU64::new(0);
static PROF_HANDLE_NS: AtomicU64 = AtomicU64::new(0);

/// Splits one bot's tick into its sight checks, the rest of its thinking and the handling of its input.
pub(super) struct BotTiming {
    started: Instant,
    sight: Cell<Duration>,
    thought: Duration,
}

impl BotTiming {
    pub fn start() -> Self {
        Self { started: Instant::now(), sight: Cell::new(Duration::ZERO), thought: Duration::ZERO }
    }

    pub fn sight(&self, check: impl FnOnce() -> bool) -> bool {
        let started = Instant::now();
        let visible = check();
        self.sight.set(self.sight.get() + started.elapsed());
        visible
    }

    pub fn thought(&mut self) {
        self.thought = self.started.elapsed();
    }

    pub fn handled(self) {
        let nanos = |duration: Duration| duration.as_nanos() as u64;
        let sight = self.sight.get();
        PROF_SIGHT_NS.fetch_add(nanos(sight), Ordering::Relaxed);
        PROF_THINK_NS.fetch_add(nanos(self.thought.saturating_sub(sight)), Ordering::Relaxed);
        PROF_HANDLE_NS.fetch_add(nanos(self.started.elapsed() - self.thought), Ordering::Relaxed);
    }
}

use anyhow::{Context, bail, ensure};
use serde_json::Value;

use super::{Instance, Instances, Member, Seat, Status, distance};
use crate::build;
use crate::eventlog::EventLog;
use crate::game::bots::{Difficulty, Preset};
use crate::game::escort::Escort;
use crate::game::match_info::GameModeState;
use crate::game::match_world::{Placement, Plan};
use crate::game::plausibility::HitChecks;
use crate::game::team::Team;
use crate::game::time;
use crate::game::world::WorldKind;
use crate::wire::Id;

const SIM_USAGE: &str = "usage: battlecat-gameserver simulate <map> <mode> [--build <name>] [--difficulty weak|medium|strong|random] [--matches <n>] [--capacity <n>] [--max-minutes <n>] [--log-dir <dir>] [--record <dir>]";
const TICK_STEP: Duration = Duration::from_millis(33);

/// Grouping metric for Escort: a bot this far from the payload travels; a teammate this close travels with it.
const CLUMP_AWAY: f32 = 15.;
const CLUMP_RADIUS: f32 = 5.;
/// Soldiers this close to the payload play it.
const NEAR_PAYLOAD: f32 = 20.;
/// Grouping metric for every mode: a living bot with at least two living teammates this close moves in a group of three or more.
const GROUP_RADIUS: f32 = 10.;
/// Teammates this close, on the ground plane, stand inside each other.
const OVERLAP_RADIUS: f32 = 0.8;
/// Soldiers this close to the payload's centre, on the ground plane, stand inside its body.
const INSIDE_PAYLOAD: f32 = 0.95;

#[derive(Debug, Clone)]
pub struct SimConfig {
    pub build: String,
    pub map: String,
    pub mode: String,
    pub difficulty: Preset,
    pub matches: usize,
    pub capacity: usize,
    pub max_minutes: u64,
    pub log_dir: Option<PathBuf>,
    /// Records the matches there for the replay viewer.
    pub record: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct EscortRoundReport {
    pub round: i32,
    pub attacker: Team,
    pub distance: f32,
    pub checkpoints: Vec<(usize, f64)>,
    pub defender_dists_at_open: Vec<f32>,
}

#[derive(Debug, Clone, Default)]
pub struct MatchReport {
    pub scores: [i32; 2],
    pub winners: Vec<Team>,
    pub team_kills: [i32; 2],
    pub team_deaths: [i32; 2],
    /// Kills and deaths of the Weak, Medium and Strong bots.
    pub tiers: [[i32; 2]; 3],
    pub in_game_secs: f64,
    pub total_mantles: u64,
    pub mantles_per_bot_min: f64,
    /// Per team: how often its bots waited for company, fell back to cover and joined a push from another side.
    pub tactics: [[u32; 3]; 2],
    pub kill_volumes: Vec<([f32; 3], f64)>,
    pub implausible_moves: u64,
    pub escort_rounds: Vec<EscortRoundReport>,
    pub zone_control_captures: Vec<(i32, usize, f64)>,
    pub domination_captures: Vec<(usize, Team, f64)>,
    /// Half-second samples of living bots more than `CLUMP_AWAY` from the payload, and how many of them had a living
    /// teammate within `CLUMP_RADIUS` that was also away from it: bots travelling in a clump.
    pub travel_samples: u64,
    /// Half-second samples of living bots.
    pub alive_samples: u64,
    pub clumped_samples: u64,
    /// Half-second samples of living bots in any mode, and how many of them had two living teammates within `GROUP_RADIUS`.
    pub group_samples: u64,
    pub grouped_samples: u64,
    /// Times a living soldier stood inside an unreached checkpoint's closed doorway (each entry counted once).
    pub closed_door_entries: u64,
    /// `bot-stuck` reports by reason, and the share of living bot time spent within a metre for over eight seconds.
    pub stuck: std::collections::BTreeMap<String, u32>,
    pub still_samples: u64,
    /// Escort: half-second samples after the first 20 s of a round, and the living attackers and defenders they found
    /// within `NEAR_PAYLOAD` of the payload.
    pub payload_samples: u64,
    pub near_payload: [u64; 2],
    pub uncontested_samples: u64,
    /// Living bot samples with a teammate within `OVERLAP_RADIUS`, in any mode.
    pub overlap_samples: u64,
    /// Escort, over `payload_samples`: soldiers inside the payload's body, the attackers and defenders who count as at
    /// the payload, and the samples in which it was pushed, contested and left alone.
    pub inside_payload: u64,
    pub at_payload: [u64; 2],
    pub payload_states: [u64; 3],
    pub tick_mean_us: f64,
    pub tick_p95_us: f64,
    pub tick_max_us: f64,
    pub total_ticks: usize,
    pub log_dir: PathBuf,
}

fn parse_difficulty(text: &str) -> anyhow::Result<Preset> {
    match text.to_ascii_lowercase().as_str() {
        "weak" => Ok(Preset::Fixed(Difficulty::Weak)),
        "medium" => Ok(Preset::Fixed(Difficulty::Medium)),
        "strong" => Ok(Preset::Fixed(Difficulty::Strong)),
        "random" => Ok(Preset::Random),
        _ => bail!("unknown difficulty {text:?} (expected weak, medium, strong or random)"),
    }
}

pub fn run_cli(mut args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let map = args.next().context(SIM_USAGE)?;
    let mode = args.next().context(SIM_USAGE)?;
    let mut build_name = build::all().iter().find(|b| b.matchmaking.player_bots)
        .map(|b| b.name.clone()).unwrap_or_else(|| "season3".into());
    let mut difficulty = Preset::Fixed(Difficulty::Medium);
    let mut matches = 1usize;
    let mut capacity = 12usize;
    let mut max_minutes = 30u64;
    let (mut log_dir, mut record) = (None, None);

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--build" => build_name = args.next().context("--build requires a value")?,
            "--difficulty" => difficulty = parse_difficulty(&args.next().context("--difficulty requires a value")?)?,
            "--matches" => matches = args.next().context("--matches requires a value")?.parse()?,
            "--capacity" => capacity = args.next().context("--capacity requires a value")?.parse()?,
            "--max-minutes" => max_minutes = args.next().context("--max-minutes requires a value")?.parse()?,
            "--log-dir" => log_dir = Some(PathBuf::from(args.next().context("--log-dir requires a value")?)),
            "--record" => record = Some(PathBuf::from(args.next().context("--record requires a value")?)),
            other => bail!("unknown option {other:?}\n{SIM_USAGE}"),
        }
    }
    ensure!(matches >= 1, "--matches must be at least 1");

    let config = SimConfig { build: build_name, map, mode, difficulty, matches, capacity, max_minutes, log_dir, record };
    let reports = simulate(&config)?;
    print_summary(&config, &reports);
    Ok(())
}

/// `audit-navigation <build> [map ...]`: the ground bots roam that players cannot walk to.
pub fn audit_navigation(mut args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let build = build::find(&args.next().context("usage: battlecat-gameserver audit-navigation <build> [map ...]")?).context("unknown client build")?;
    let wanted: Vec<String> = args.collect();
    for map in build.matchmaking.maps.iter().filter(|map| wanted.is_empty() || wanted.contains(&map.key)) {
        let Some(navigation) = crate::game::navigation::for_map(build, map) else { continue };
        let Some(loading) = map.loading.as_ref() else { continue };
        let open = crate::game::collision::Openings { checkpoints: usize::MAX, spawns: usize::MAX };
        let Some(collision) = crate::game::collision::for_map(build, map, open) else { continue };
        let ledges = navigation.ledges(|from, to| collision.obstacle(from, to).is_none());
        let seeds: Vec<[f32; 3]> = loading.spawns.values().flatten().flatten()
            .chain(loading.respawns.values().flatten().flatten()).map(|spawn| spawn.position).collect();
        let patches = navigation.cut_off(&seeds, &ledges, &|from, to| collision.obstacle(from, to).is_some());
        println!("{}: {:.0} m2 in {} patches", map.key, patches.iter().map(|p| p.0).sum::<f32>(), patches.len());
        for (area, at, [low, high], gates) in patches.iter().filter(|p| p.0 >= 6.) {
            println!("  {area:7.1} m2 at ({:.1}, {:.1}, {:.1}), x {:.0}..{:.0} y {:.1}..{:.1} z {:.0}..{:.0}",
                at[0], at[1], at[2], low[0], high[0], low[1], high[1], low[2], high[2]);
            for gate in gates.iter().take(12) { println!("            closed at ({:.1}, {:.1}, {:.1})", gate[0], gate[1], gate[2]); }
        }
    }
    Ok(())
}

pub fn simulate(config: &SimConfig) -> anyhow::Result<Vec<MatchReport>> {
    let build = build::find(&config.build).with_context(|| format!("unknown client build {}", config.build))?;
    let mut reports = Vec::with_capacity(config.matches);
    for index in 0..config.matches {
        let cfg = config.clone();
        let report = std::thread::spawn(move || run_one(build, &cfg, index + 1))
            .join()
            .map_err(|_| anyhow::anyhow!("simulator thread panicked"))??;
        reports.push(report);
    }
    Ok(reports)
}

type Trace = std::io::BufWriter<std::fs::File>;

fn trace_file(dir: &std::path::Path, name: &str) -> Option<Trace> {
    std::fs::File::create(dir.join(name)).ok().map(std::io::BufWriter::new)
}

fn living(instance: &Instance) -> impl Iterator<Item = (&Member, [f32; 3])> {
    instance.members.iter().filter_map(|seat| {
        let player = &seat.member.gameplay.as_ref()?.player;
        player.alive().then_some((&seat.member, player.position.position))
    })
}

/// Whether two points lie within `radius` on the ground plane, on the same floor.
fn overlaps(a: [f32; 3], b: [f32; 3], radius: f32) -> bool {
    (a[0] - b[0]).hypot(a[2] - b[2]) < radius && (a[1] - b[1]).abs() < 1.5
}

/// Measures a running match for its report.
struct Recorder {
    report: MatchReport,
    /// With `XD_SIM_TRACE=1`: where every living bot stands, twice a second, and what it is up to, every five.
    positions: Option<Trace>,
    brains: Option<Trace>,
    start: Instant,
    round_start: Instant,
    in_game_ticks: usize,
    last_state: Option<GameModeState>,
    last_round: i32,
    escort_phase: usize,
    zone_phase: usize,
    point_owners: Vec<Option<Team>>,
    /// Where each soldier last stood still, and since when.
    stood: HashMap<usize, ([f32; 3], Instant)>,
    inside_door: HashSet<usize>,
}

impl Recorder {
    fn new(instance: &Instance, log_dir: PathBuf) -> Self {
        let traced = std::env::var_os("XD_SIM_TRACE").is_some();
        let now = time::now();
        Self {
            positions: traced.then(|| trace_file(&log_dir, "positions.csv")).flatten(),
            brains: traced.then(|| trace_file(&log_dir, "brains.ndjson")).flatten(),
            report: MatchReport { log_dir, ..Default::default() }, start: now, round_start: now, in_game_ticks: 0, last_state: None, last_round: -1,
            escort_phase: 0, zone_phase: 0, stood: HashMap::new(), inside_door: HashSet::new(),
            point_owners: instance.domination.as_ref().map_or_else(Vec::new, |points| points.objectives().into_iter().map(|point| point.held_by).collect()),
        }
    }

    fn event(&mut self, line: &str, now: Instant) {
        let Ok(event) = serde_json::from_str::<Value>(line) else { return };
        if event["event"] == "bot-stuck" {
            *self.report.stuck.entry(event["reason"].as_str().unwrap_or("?").to_owned()).or_default() += 1;
        } else if event["event"] == "kill-volume" && let Some([x, y, z]) = event["position"].as_array().map(Vec::as_slice) {
            let at = [x, y, z].map(|axis| axis.as_f64().unwrap_or(0.) as f32);
            self.report.kill_volumes.push((at, now.saturating_duration_since(self.start).as_secs_f64()));
        }
    }

    /// Records the tick that just ran; false once the match is over.
    fn tick(&mut self, instance: &Instance, now: Instant) -> bool {
        let Some(flow) = &instance.match_flow else { return false };
        let (state, round) = (flow.current(now).state, flow.round());
        if state == GameModeState::InGame {
            self.in_game_ticks += 1;
            if self.last_state != Some(state) { self.open_round(instance, round, now); }
            let elapsed = now.saturating_duration_since(self.round_start).as_secs_f64();
            let sampled = self.in_game_ticks.is_multiple_of(15);
            if let Some(escort) = &instance.escort {
                self.closed_doors(instance, escort, now);
                if sampled { self.sample_payload(instance, escort, elapsed); }
            }
            if sampled {
                self.sample_still(instance, now);
                self.trace(instance, now);
                self.sample_groups(instance);
            }
            self.objectives(instance, round, elapsed);
        }
        self.last_state = Some(state);
        self.last_round = round;
        !matches!(state, GameModeState::PostGameVictory | GameModeState::PostGamePlayerPresentation
            | GameModeState::PostGameResults | GameModeState::PostGameCleanUp)
    }

    fn open_round(&mut self, instance: &Instance, round: i32, now: Instant) {
        self.round_start = now;
        (self.escort_phase, self.zone_phase) = (0, 0);
        let Some(escort) = &instance.escort else { return };
        let (attacker, payload) = (escort.attacker(), escort.position());
        let defender_dists_at_open = instance.members.iter().filter(|seat| seat.member.team.is_some_and(|team| team != attacker))
            .filter_map(|seat| Some(distance(seat.member.gameplay.as_ref()?.player.position.position, payload))).collect();
        self.report.escort_rounds.push(EscortRoundReport { round, attacker, distance: escort.distance(), checkpoints: Vec::new(), defender_dists_at_open });
    }

    fn closed_doors(&mut self, instance: &Instance, escort: &Escort, now: Instant) {
        let doors = escort.closed_door_zones(now);
        for (member, at) in living(instance) {
            if !doors.iter().any(|zone| crate::game::bots::zone_holds(zone, at)) {
                self.inside_door.remove(&member.conn());
            } else if self.inside_door.insert(member.conn()) {
                self.report.closed_door_entries += 1;
            }
        }
    }

    fn sample_payload(&mut self, instance: &Instance, escort: &Escort, elapsed: f64) {
        let (report, payload) = (&mut self.report, escort.position());
        if elapsed > 20. {
            report.payload_samples += 1;
            let mut near = [0u64; 2];
            for (member, at) in living(instance) {
                if distance(at, payload) <= NEAR_PAYLOAD { near[usize::from(member.team != Some(escort.attacker()))] += 1; }
                if overlaps(at, payload, INSIDE_PAYLOAD) { report.inside_payload += 1; }
            }
            let playing = escort.occupancy();
            for side in 0..2 {
                report.at_payload[side] += playing[side] as u64;
                report.near_payload[side] += near[side];
            }
            report.payload_states[match playing { [0, _] => 2, [_, 0] => 0, _ => 1 }] += 1;
            if near[0] > 0 && near[1] == 0 { report.uncontested_samples += 1; }
        }
        report.alive_samples += living(instance).count() as u64;
        let away: Vec<_> = living(instance).filter(|&(_, at)| distance(at, payload) > CLUMP_AWAY).map(|(member, at)| (member.team, at)).collect();
        report.travel_samples += away.len() as u64;
        report.clumped_samples += away.iter().enumerate().filter(|&(index, &(team, at))| away.iter().enumerate()
            .any(|(other, &(side, position))| other != index && side == team && distance(position, at) < CLUMP_RADIUS)).count() as u64;
    }

    fn sample_still(&mut self, instance: &Instance, now: Instant) {
        let living: HashMap<usize, [f32; 3]> = living(instance).map(|(member, at)| (member.conn(), at)).collect();
        self.stood.retain(|conn, _| living.contains_key(conn));
        for (conn, at) in living {
            let since = self.stood.entry(conn).or_insert((at, now));
            if distance(since.0, at) > 1. { *since = (at, now); }
            if now.saturating_duration_since(since.1) > Duration::from_secs(8) { self.report.still_samples += 1; }
        }
    }

    fn trace(&mut self, instance: &Instance, now: Instant) {
        let Some(positions) = &mut self.positions else { return };
        let elapsed = now.saturating_duration_since(self.start).as_secs_f64();
        for (member, [x, y, z]) in living(instance) {
            let _ = writeln!(positions, "{elapsed:.1},{},{x:.2},{y:.2},{z:.2}", member.conn());
            if (elapsed * 2.).round() as u64 % 10 == 0 && let (Some(brains), Some(brain)) = (&mut self.brains, &member.brain) {
                let _ = writeln!(brains, "{}", serde_json::json!({"at": elapsed, "conn": member.conn(), "brain": brain.debug_state()}));
            }
        }
    }

    fn sample_groups(&mut self, instance: &Instance) {
        let living: Vec<_> = living(instance).map(|(member, at)| (member.team, at)).collect();
        for (index, &(team, at)) in living.iter().enumerate() {
            let teammates = || living.iter().enumerate().filter(|&(other, &(side, _))| other != index && side == team).map(|(_, &(_, position))| position);
            self.report.group_samples += 1;
            if teammates().filter(|&position| distance(position, at) < GROUP_RADIUS).count() >= 2 { self.report.grouped_samples += 1; }
            if teammates().any(|position| overlaps(position, at, OVERLAP_RADIUS)) { self.report.overlap_samples += 1; }
        }
    }

    fn objectives(&mut self, instance: &Instance, round: i32, elapsed: f64) {
        if let Some(escort) = &instance.escort && let Some(current) = self.report.escort_rounds.last_mut() {
            current.distance = escort.distance();
            current.checkpoints.extend((self.escort_phase + 1..=escort.phase()).map(|phase| (phase, elapsed)));
            self.escort_phase = self.escort_phase.max(escort.phase());
        }
        if let Some(zones) = &instance.zone_control {
            let phase = zones.phase();
            if phase > self.zone_phase || (round != self.last_round && phase > 0) {
                self.report.zone_control_captures.extend((self.zone_phase + 1..=phase).map(|phase| (round, phase, elapsed)));
                self.zone_phase = phase;
            }
        }
        if let Some(points) = &instance.domination {
            for (index, (known, point)) in self.point_owners.iter_mut().zip(points.objectives()).enumerate() {
                if *known == point.held_by { continue; }
                *known = point.held_by;
                self.report.domination_captures.extend(point.held_by.map(|owner| (index, owner, elapsed)));
            }
        }
    }

    fn finish(self, instance: &Instance, mut tick_micros: Vec<u64>) -> MatchReport {
        let mut report = self.report;
        let flow = instance.match_flow.as_ref().expect("match flow");
        (report.scores, report.winners) = (flow.scores(), flow.winners());
        for Seat { member, .. } in &instance.members {
            if let Some(team) = member.team {
                report.team_kills[team as usize] += member.stats.kills;
                report.team_deaths[team as usize] += member.stats.deaths;
            }
            if let Some(brain) = &member.brain {
                let tier = &mut report.tiers[brain.tier() as usize];
                *tier = [tier[0] + member.stats.kills, tier[1] + member.stats.deaths];
                report.total_mantles += u64::from(brain.mantles());
                if let Some(team) = member.team {
                    let used = brain.tactics();
                    for (total, count) in report.tactics[team as usize].iter_mut().zip([used.regroups, used.retreats, used.pushes]) { *total += count; }
                }
            }
            report.implausible_moves += member.gameplay.as_ref().map_or(0, |gameplay| gameplay.implausible_moves);
        }
        report.in_game_secs = self.in_game_ticks as f64 * TICK_STEP.as_secs_f64();
        let bot_minutes = instance.members.len() as f64 * (report.in_game_secs / 60.0);
        report.mantles_per_bot_min = if bot_minutes > 0.0 { report.total_mantles as f64 / bot_minutes } else { 0.0 };
        report.total_ticks = tick_micros.len();
        if !tick_micros.is_empty() {
            let ticks = tick_micros.len() as f64;
            report.tick_mean_us = tick_micros.iter().sum::<u64>() as f64 / ticks;
            let [sight, think, handle] = [&PROF_SIGHT_NS, &PROF_THINK_NS, &PROF_HANDLE_NS].map(|total| total.load(Ordering::Relaxed) as f64 / (ticks * 1000.0));
            eprintln!("  [profile us/tick] sight: {sight:.0}, think: {think:.0}, handle: {handle:.0}, other: {:.0}",
                (report.tick_mean_us - sight - think - handle).max(0.0));
        }
        tick_micros.sort_unstable();
        report.tick_p95_us = tick_micros.get((tick_micros.len() * 95) / 100).copied().unwrap_or(0) as f64;
        report.tick_max_us = tick_micros.last().copied().unwrap_or(0) as f64;
        report
    }
}

fn run_one(build: &'static build::Build, config: &SimConfig, run_index: usize) -> anyhow::Result<MatchReport> {
    time::start_virtual();
    let id_text = format!("00000000-0000-0000-0000-{run_index:012x}");
    let signed_id = Id::from_guid(&id_text.replace('-', ""))?;
    let plan = Plan::admit(build, signed_id, Placement { party: false, searched: true, rating: None, id: id_text, map: config.map.clone(), mode: config.mode.clone(),
        playlist: None, capacity: config.capacity, roster_size: 1, roster_team_sizes: None, team: 0, slot: 0 })?;
    let plan = Plan { roster_size: 0, ..plan };
    let log_dir = match &config.log_dir {
        Some(dir) => dir.join(format!("sim-{}-{}-{run_index}", config.map, config.mode)),
        None => {
            let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
            std::env::temp_dir().join(format!("battlecat-sim-{}-{}-{stamp}-{run_index}", config.map, config.mode))
        }
    };
    let log = EventLog::open(&log_dir)?;
    let mut events = log.watch();
    let recordings = config.record.clone().map(|dir| crate::game::recording::Recordings::open(dir, u64::MAX, log.clone())).transpose()?;
    let instances = Arc::new(Instances::new(1, 30, HitChecks::Block).with_bots(Some(config.difficulty)).with_recordings(recordings).headless());
    let status = Arc::new(Mutex::new(Status { world: WorldKind::Match, build: &build.name, members: Vec::new(), joining: Vec::new(),
        match_id: Some(plan.id), profiles: Default::default(), load: 0.0, slowest_tick: Duration::ZERO, scoreboard: None }));
    let mut instance = Instance::new(run_index as u64, Some(plan), Vec::new(), TICK_STEP, status, log, instances);
    instance.fill_bots(build, plan);
    ensure!(!instance.members.is_empty(), "no bots were spawned for {}/{}", config.map, config.mode);
    // Pre-warm collision BVH and wait for roam/ledge setup before timing ticks.
    let _ = crate::game::collision::for_map(build, plan.map, 0);
    if let Some(roam) = &mut instance.roam {
        roam.wait();
    }

    let max_ticks = (config.max_minutes * 60 * 1000 / TICK_STEP.as_millis() as u64) as usize;
    let mut tick_micros = Vec::with_capacity(max_ticks.min(60_000));
    let mut recorder = Recorder::new(&instance, log_dir);
    for total in [&PROF_SIGHT_NS, &PROF_THINK_NS, &PROF_HANDLE_NS] { total.store(0, Ordering::Relaxed); }
    for _ in 0..max_ticks {
        time::advance(TICK_STEP);
        let started = Instant::now();
        instance.on_tick();
        tick_micros.push(started.elapsed().as_micros() as u64);
        let now = time::now();
        while let Ok(line) = events.try_recv() { recorder.event(&line, now); }
        if !recorder.tick(&instance, now) { break; }
    }
    Ok(recorder.finish(&instance, tick_micros))
}

fn print_summary(config: &SimConfig, reports: &[MatchReport]) {
    println!("=== Simulation: {} / {} ({:?}, {} bots, {} match(es)) ===",
        config.map, config.mode, config.difficulty, config.capacity, reports.len());
    for (i, r) in reports.iter().enumerate() {
        let winner_str = match r.winners.as_slice() {
            [w] => format!("{w:?}"),
            [] => "Draw".into(),
            many => format!("{many:?}"),
        };
        println!("Match {}: score {}-{} (winner: {}), InGame {:.1}s, kills {}-{}, deaths {}-{}",
            i + 1, r.scores[0], r.scores[1], winner_str, r.in_game_secs,
            r.team_kills[0], r.team_kills[1], r.team_deaths[0], r.team_deaths[1]);
        let tiers = ["weak", "medium", "strong"].into_iter().zip(r.tiers).filter(|(_, [kills, deaths])| kills + deaths > 0)
            .map(|(tier, [kills, deaths])| format!("{tier} {kills}/{deaths}")).collect::<Vec<_>>().join(", ");
        println!("  kills/deaths by difficulty: {tiers}");
        println!("  mantles: {} ({:.2}/bot-min), kill-volumes: {}, implausible-moves: {}",
            r.total_mantles, r.mantles_per_bot_min, r.kill_volumes.len(), r.implausible_moves);
        println!("  tactics (waits for company, retreats, joint pushes): alpha {:?}, bravo {:?}", r.tactics[0], r.tactics[1]);
        println!("  ticks: {} total | mean {:.0} us | p95 {:.0} us | max {:.0} us",
            r.total_ticks, r.tick_mean_us, r.tick_p95_us, r.tick_max_us);
        for kv in &r.kill_volumes {
            println!("    kill-volume at ({:.2}, {:.2}, {:.2}) @ {:.1}s", kv.0[0], kv.0[1], kv.0[2], kv.1);
        }
        if !r.escort_rounds.is_empty() {
            println!("  closed checkpoint doors entered: {}", r.closed_door_entries);
        }
        if r.payload_samples > 0 {
            let share = |n: u64| n as f64 / r.payload_samples as f64;
            println!("  within {NEAR_PAYLOAD} m of the payload: {:.2} attackers, {:.2} defenders on average; attackers without any defender {:.1}% of the time",
                share(r.near_payload[0]), share(r.near_payload[1]), 100. * share(r.uncontested_samples));
            println!("  at the payload: {:.2} attackers, {:.2} defenders, {:.2} inside its body; pushed {:.1}%, contested {:.1}%, left alone {:.1}% of the time",
                share(r.at_payload[0]), share(r.at_payload[1]), share(r.inside_payload),
                100. * share(r.payload_states[0]), 100. * share(r.payload_states[1]), 100. * share(r.payload_states[2]));
        }
        println!("  stuck bots: {:?} | standing still for over 8 s: {:.1}% of living samples",
            r.stuck, 100. * r.still_samples as f64 / r.group_samples.max(1) as f64);
        if r.group_samples > 0 {
            println!("  in a group of three or more: {:.1}% of {} living samples (two teammates within {GROUP_RADIUS} m)",
                100. * r.grouped_samples as f64 / r.group_samples as f64, r.group_samples);
            println!("  inside a teammate: {:.1}% of living samples (within {OVERLAP_RADIUS} m)", 100. * r.overlap_samples as f64 / r.group_samples as f64);
        }
        if r.travel_samples > 0 {
            println!("  clumped while travelling: {:.1}% of {} samples (teammate within {CLUMP_RADIUS} m, both over {CLUMP_AWAY} m from the payload)",
                100. * r.clumped_samples as f64 / r.travel_samples as f64, r.travel_samples);
            println!("  away from the payload: {:.1}% of {} living samples", 100. * r.travel_samples as f64 / r.alive_samples as f64, r.alive_samples);
        }
        for er in &r.escort_rounds {
            let def_avg = if er.defender_dists_at_open.is_empty() { 0.0 }
                else { er.defender_dists_at_open.iter().sum::<f32>() / er.defender_dists_at_open.len() as f32 };
            let def_min = er.defender_dists_at_open.iter().copied().fold(f32::INFINITY, f32::min);
            println!("  escort round {} ({:?}): dist {:.1}m, checkpoints {:?}, def-dist@open avg {:.1}m min {:.1}m",
                er.round + 1, er.attacker, er.distance, er.checkpoints, def_avg, def_min);
        }
        if !r.zone_control_captures.is_empty() {
            println!("  zone-control phases: {:?}", r.zone_control_captures);
        }
        if !r.domination_captures.is_empty() {
            println!("  domination captures: {} (first: {:?})", r.domination_captures.len(), r.domination_captures.first());
        }
        println!("  log: {}", r.log_dir.display());
    }
    if reports.len() > 1 {
        let n = reports.len() as f64;
        let avg_mantles = reports.iter().map(|r| r.mantles_per_bot_min).sum::<f64>() / n;
        let avg_mean_us = reports.iter().map(|r| r.tick_mean_us).sum::<f64>() / n;
        let avg_p95_us = reports.iter().map(|r| r.tick_p95_us).sum::<f64>() / n;
        let max_us = reports.iter().map(|r| r.tick_max_us).fold(0.0f64, f64::max);
        let total_kv: usize = reports.iter().map(|r| r.kill_volumes.len()).sum();
        let total_imp: u64 = reports.iter().map(|r| r.implausible_moves).sum();
        println!("--- Average over {} matches ---", reports.len());
        println!("  mantles/bot-min: {:.2} | kill-volumes: {} | implausible: {}", avg_mantles, total_kv, total_imp);
        println!("  tick us: mean {:.0} | p95 {:.0} | max {:.0}", avg_mean_us, avg_p95_us, max_us);
    }
}
