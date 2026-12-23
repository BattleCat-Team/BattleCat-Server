//! Headless match simulator: runs full bot-only matches on a virtual clock to measure
//! tick cost, mantle frequency, kill-volume deaths, implausible moves, and objective pacing.

use std::cell::Cell;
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

use super::{Instance, Instances, Status, distance};
use crate::build;
use crate::eventlog::EventLog;
use crate::game::bots::{Difficulty, Preset};
use crate::game::match_info::GameModeState;
use crate::game::match_world::{Flow, Placement, Plan};
use crate::game::plausibility::HitChecks;
use crate::game::team::Team;
use crate::game::time;
use crate::game::world::WorldKind;
use crate::wire::Id;

const SIM_USAGE: &str = "usage: battlecat-gameserver simulate <map> <mode> [--build <name>] [--difficulty weak|medium|strong|random] [--matches <n>] [--capacity <n>] [--max-minutes <n>] [--log-dir <dir>]";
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
}

#[derive(Debug, Clone)]
pub struct EscortRoundReport {
    pub round: i32,
    pub attacker: Team,
    pub distance: f32,
    pub checkpoints: Vec<(usize, f64)>,
    pub defender_dists_at_open: Vec<f32>,
}

#[derive(Debug, Clone)]
pub struct MatchReport {
    pub scores: [i32; 2],
    pub winners: Vec<Team>,
    pub team_kills: [i32; 2],
    pub team_deaths: [i32; 2],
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
    let mut log_dir = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--build" => build_name = args.next().context("--build requires a value")?,
            "--difficulty" => difficulty = parse_difficulty(&args.next().context("--difficulty requires a value")?)?,
            "--matches" => matches = args.next().context("--matches requires a value")?.parse()?,
            "--capacity" => capacity = args.next().context("--capacity requires a value")?.parse()?,
            "--max-minutes" => max_minutes = args.next().context("--max-minutes requires a value")?.parse()?,
            "--log-dir" => log_dir = Some(PathBuf::from(args.next().context("--log-dir requires a value")?)),
            other => bail!("unknown option {other:?}\n{SIM_USAGE}"),
        }
    }
    ensure!(matches >= 1, "--matches must be at least 1");

    let config = SimConfig { build: build_name, map, mode, difficulty, matches, capacity, max_minutes, log_dir };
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

fn run_one(build: &'static build::Build, config: &SimConfig, run_index: usize) -> anyhow::Result<MatchReport> {
    time::start_virtual();

    let id_text = format!("00000000-0000-0000-0000-{run_index:012x}");
    let signed_id = Id::from_guid(&id_text.replace('-', ""))?;
    let mut plan = Plan::admit(build, signed_id, Placement { party: false, rating: None,
        id: id_text,
        map: config.map.clone(),
        mode: config.mode.clone(),
        playlist: None,
        capacity: config.capacity,
        roster_size: 1,
        roster_team_sizes: None,
        team: 0,
        slot: 0,
    })?;
    plan.roster_size = 0;

    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
    let log_dir = match &config.log_dir {
        Some(dir) => dir.join(format!("sim-{}-{}-{run_index}", config.map, config.mode)),
        None => std::env::temp_dir().join(format!("battlecat-sim-{}-{}-{stamp}-{run_index}", config.map, config.mode)),
    };
    let log = EventLog::open(&log_dir)?;
    // `XD_SIM_TRACE=1` also writes where every living bot stands, twice a second, and what it is up to, every five.
    let mut trace = std::env::var_os("XD_SIM_TRACE").and_then(|_| std::fs::File::create(log_dir.join("positions.csv")).ok()).map(std::io::BufWriter::new);
    let mut brains = trace.is_some().then(|| std::fs::File::create(log_dir.join("brains.ndjson")).ok()).flatten().map(std::io::BufWriter::new);
    let mut events_rx = log.watch();

    let instances = Arc::new(Instances::new(1, 30, HitChecks::Block).with_bots(Some(config.difficulty)).headless());
    let status = Arc::new(Mutex::new(Status {
        world: WorldKind::Match,
        build: &build.name,
        members: Vec::new(),
        joining: Vec::new(),
        match_id: Some(plan.id),
        profiles: Default::default(),
        load: 0.0,
        slowest_tick: Duration::ZERO,
    }));
    let now = time::now();
    let match_flow = Some(Flow::new(plan, now));
    let zone_control = plan.rules.attack_defend.then_some(plan)
        .filter(|p| p.rules.escort.is_none())
        .and_then(|p| p.loading.zone_control.as_ref())
        .map(crate::game::zone_control::ZoneControl::new);
    let escort = plan.loading.escort.as_ref().zip(plan.rules.escort.as_ref())
        .map(|(data, rules)| crate::game::escort::Escort::new(data, rules));
    let domination = plan.rules.capture_points.then_some(plan)
        .and_then(|p| p.loading.domination.as_ref())
        .map(crate::game::domination::Domination::new);
    let occupy = plan.loading.occupy.as_ref().zip(plan.rules.occupy)
        .map(|(data, rules)| crate::game::occupy::Occupy::new(data, rules));
    let hot_shot = plan.rules.hot_shot.as_ref().map(|rules| crate::game::hot_shot::HotShot::new(rules, &plan.loading.lums, &plan.loading.power_ups));
    let bomb = super::bomb::Play::new(&plan);

    let mut instance = Instance {
        id: run_index as u64,
        first_blood: false,
        match_flow,
        members: Vec::new(),
        next_slot: 0,
        roam: None,
        zone_control,
        weapon_drops: Default::default(),
        domination,
        occupy,
        hot_shot,
        bomb,
        escort,
        tick: TICK_STEP,
        status,
        log,
        instances,
    };
    instance.fill_bots(build, plan);
    ensure!(!instance.members.is_empty(), "no bots were spawned for {}/{}", config.map, config.mode);
    // Pre-warm collision BVH and wait for roam/ledge setup before timing ticks.
    let _ = crate::game::collision::for_map(build, plan.map, 0);
    if let Some(roam) = &mut instance.roam {
        roam.wait();
    }

    let max_ticks = (config.max_minutes * 60 * 1000 / TICK_STEP.as_millis() as u64) as usize;
    let mut tick_micros = Vec::with_capacity(max_ticks.min(60_000));
    let mut in_game_ticks = 0usize;
    let mut kill_volumes = Vec::new();
    let mut escort_rounds: Vec<EscortRoundReport> = Vec::new();
    let mut zone_control_captures = Vec::new();
    let mut domination_captures = Vec::new();

    let (mut travel_samples, mut clumped_samples, mut alive_samples) = (0u64, 0u64, 0u64);
    let (mut group_samples, mut grouped_samples) = (0u64, 0u64);
    let mut closed_door_entries = 0u64;
    let mut stuck: std::collections::BTreeMap<String, u32> = Default::default();
    let mut still_samples = 0u64;
    let (mut payload_samples, mut near_payload, mut uncontested_samples) = (0u64, [0u64; 2], 0u64);
    let (mut overlap_samples, mut inside_payload, mut at_payload, mut payload_states) = (0u64, 0u64, [0u64; 2], [0u64; 3]);
    let mut stood: std::collections::HashMap<usize, ([f32; 3], Instant)> = Default::default();
    let mut inside_door: std::collections::HashSet<usize> = std::collections::HashSet::new();
    let mut last_state = None;
    let mut last_round = -1i32;
    let mut last_escort_phase = 0usize;
    let mut last_zc_phase = 0usize;
    let mut last_dom_owners: Vec<Option<Team>> = instance.domination.as_ref()
        .map(|d| d.objectives().into_iter().map(|o| o.held_by).collect())
        .unwrap_or_default();

    let sim_start = time::now();
    let mut round_start = sim_start;
    PROF_SIGHT_NS.store(0, Ordering::Relaxed);
    PROF_THINK_NS.store(0, Ordering::Relaxed);
    PROF_HANDLE_NS.store(0, Ordering::Relaxed);

    for _ in 0..max_ticks {
        time::advance(TICK_STEP);
        let started = Instant::now();
        instance.on_tick();
        tick_micros.push(started.elapsed().as_micros() as u64);

        let vnow = time::now();
        let sim_elapsed = vnow.saturating_duration_since(sim_start).as_secs_f64();

        while let Ok(line) = events_rx.try_recv() {
            let parsed = serde_json::from_str::<Value>(&line);
            if let Ok(val) = &parsed && val["event"] == "bot-stuck" {
                *stuck.entry(val["reason"].as_str().unwrap_or("?").to_owned()).or_default() += 1;
            }
            if let Ok(val) = parsed
                && val.get("event").and_then(Value::as_str) == Some("kill-volume")
                && let Some(pos) = val.get("position").and_then(Value::as_array)
                && pos.len() == 3
            {
                let p = [
                    pos[0].as_f64().unwrap_or(0.) as f32,
                    pos[1].as_f64().unwrap_or(0.) as f32,
                    pos[2].as_f64().unwrap_or(0.) as f32,
                ];
                kill_volumes.push((p, sim_elapsed));
            }
        }

        let Some(flow) = &instance.match_flow else { break };
        let snap = flow.current(vnow);
        let state = snap.state;
        let round = flow.round();

        if state == GameModeState::InGame {
            in_game_ticks += 1;
            if last_state != Some(GameModeState::InGame) {
                round_start = vnow;
                last_escort_phase = 0;
                last_zc_phase = 0;
                if let Some(escort) = &instance.escort {
                    let attacker = escort.attacker();
                    let payload = escort.position();
                    let defender_dists_at_open: Vec<f32> = instance.members.iter()
                        .filter(|s| s.member.team.is_some_and(|t| t != attacker))
                        .filter_map(|s| s.member.gameplay.as_ref().map(|g| distance(g.player.position.position, payload)))
                        .collect();
                    escort_rounds.push(EscortRoundReport {
                        round,
                        attacker,
                        distance: escort.distance(),
                        checkpoints: Vec::new(),
                        defender_dists_at_open,
                    });
                }
            }
            let round_elapsed = vnow.saturating_duration_since(round_start).as_secs_f64();

            if let Some(escort) = &instance.escort {
                let doors = escort.closed_door_zones(vnow);
                for seat in &instance.members {
                    let Some(player) = seat.member.gameplay.as_ref().map(|g| &g.player).filter(|p| p.alive()) else { continue };
                    let inside = doors.iter().any(|zone| crate::game::bots::zone_holds(zone, player.position.position));
                    if inside && inside_door.insert(seat.member.conn()) { closed_door_entries += 1; }
                    if !inside { inside_door.remove(&seat.member.conn()); }
                }
            }
            if let Some(escort) = &instance.escort && in_game_ticks.is_multiple_of(15) {
                let payload = escort.position();
                if round_elapsed > 20. {
                    payload_samples += 1;
                    let mut near = [0u64; 2];
                    for seat in &instance.members {
                        let Some(player) = seat.member.gameplay.as_ref().map(|g| &g.player).filter(|p| p.alive()) else { continue };
                        if distance(player.position.position, payload) <= NEAR_PAYLOAD {
                            near[usize::from(seat.member.team != Some(escort.attacker()))] += 1;
                        }
                        let at = player.position.position;
                        if (at[0] - payload[0]).hypot(at[2] - payload[2]) < INSIDE_PAYLOAD && (at[1] - payload[1]).abs() < 1.5 { inside_payload += 1; }
                    }
                    let at = escort.occupancy();
                    for side in 0..2 { at_payload[side] += at[side] as u64; }
                    payload_states[match at { [0, _] => 2, [_, 0] => 0, _ => 1 }] += 1;
                    for side in 0..2 { near_payload[side] += near[side]; }
                    if near[0] > 0 && near[1] == 0 { uncontested_samples += 1; }
                }
                alive_samples += instance.members.iter()
                    .filter(|seat| seat.member.gameplay.as_ref().is_some_and(|gameplay| gameplay.player.alive())).count() as u64;
                let away: Vec<_> = instance.members.iter().filter_map(|seat| {
                    let player = &seat.member.gameplay.as_ref()?.player;
                    (player.alive() && distance(player.position.position, payload) > CLUMP_AWAY)
                        .then_some((seat.member.team, player.position.position))
                }).collect();
                for (index, &(team, at)) in away.iter().enumerate() {
                    travel_samples += 1;
                    if away.iter().enumerate().any(|(other, &(t, p))| other != index && t == team && distance(p, at) < CLUMP_RADIUS) {
                        clumped_samples += 1;
                    }
                }
            }
            if in_game_ticks.is_multiple_of(15) {
                for seat in &instance.members {
                    let Some(player) = seat.member.gameplay.as_ref().map(|g| &g.player).filter(|p| p.alive()) else {
                        stood.remove(&seat.member.conn());
                        continue;
                    };
                    let at = player.position.position;
                    let since = stood.entry(seat.member.conn()).or_insert((at, vnow));
                    if distance(since.0, at) > 1. { *since = (at, vnow); }
                    if vnow.saturating_duration_since(since.1) > Duration::from_secs(8) { still_samples += 1; }
                }
                let living: Vec<_> = instance.members.iter().filter_map(|seat| {
                    let player = &seat.member.gameplay.as_ref()?.player;
                    player.alive().then_some((seat.member.team, player.position.position))
                }).collect();
                if let Some(trace) = &mut trace {
                    use std::io::Write;
                    for seat in &instance.members {
                        let Some(player) = seat.member.gameplay.as_ref().map(|g| &g.player).filter(|p| p.alive()) else { continue };
                        let [x, y, z] = player.position.position;
                        let _ = writeln!(trace, "{sim_elapsed:.1},{},{x:.2},{y:.2},{z:.2}", seat.member.conn());
                        if (sim_elapsed * 2.).round() as u64 % 10 == 0 && let Some(brains) = &mut brains && let Some(brain) = &seat.member.brain {
                            let _ = writeln!(brains, "{}", serde_json::json!({"at": sim_elapsed, "conn": seat.member.conn(), "brain": brain.debug_state()}));
                        }
                    }
                }
                for (index, &(team, at)) in living.iter().enumerate() {
                    group_samples += 1;
                    let near = living.iter().enumerate()
                        .filter(|&(other, &(t, p))| other != index && t == team && distance(p, at) < GROUP_RADIUS).count();
                    if near >= 2 { grouped_samples += 1; }
                    if living.iter().enumerate().any(|(other, &(t, p))| other != index && t == team
                        && (p[0] - at[0]).hypot(p[2] - at[2]) < OVERLAP_RADIUS && (p[1] - at[1]).abs() < 1.5) { overlap_samples += 1; }
                }
            }
            if let Some(escort) = &instance.escort && let Some(current_round) = escort_rounds.last_mut() {
                current_round.distance = escort.distance();
                let phase = escort.phase();
                if phase > last_escort_phase {
                    for p in (last_escort_phase + 1)..=phase {
                        current_round.checkpoints.push((p, round_elapsed));
                    }
                    last_escort_phase = phase;
                }
            }
            if let Some(zc) = &instance.zone_control {
                let phase = zc.phase();
                if phase > last_zc_phase || (round != last_round && phase > 0) {
                    for p in (last_zc_phase + 1)..=phase {
                        zone_control_captures.push((round, p, round_elapsed));
                    }
                    last_zc_phase = phase;
                }
            }
            if let Some(dom) = &instance.domination {
                let objs = dom.objectives();
                for (i, obj) in objs.iter().enumerate() {
                    if let Some(slot) = last_dom_owners.get_mut(i) && *slot != obj.held_by {
                        if let Some(owner) = obj.held_by {
                            domination_captures.push((i, owner, round_elapsed));
                        }
                        *slot = obj.held_by;
                    }
                }
            }
        }

        last_state = Some(state);
        last_round = round;

        if matches!(
            state,
            GameModeState::PostGameVictory
                | GameModeState::PostGamePlayerPresentation
                | GameModeState::PostGameResults
                | GameModeState::PostGameCleanUp
        ) {
            break;
        }
    }

    let flow = instance.match_flow.as_ref().expect("match flow");
    let scores = flow.scores();
    let winners = flow.winners();
    let mut team_kills = [0i32; 2];
    let mut team_deaths = [0i32; 2];
    let mut total_mantles = 0u64;
    let mut implausible_moves = 0u64;
    let mut tactics = [[0u32; 3]; 2];

    for seat in &instance.members {
        if let Some(team) = seat.member.team {
            team_kills[team as usize] += seat.member.stats.kills;
            team_deaths[team as usize] += seat.member.stats.deaths;
        }
        if let Some(brain) = &seat.member.brain {
            total_mantles += u64::from(brain.mantles());
            if let Some(team) = seat.member.team {
                let used = brain.tactics();
                for (total, count) in tactics[team as usize].iter_mut().zip([used.regroups, used.retreats, used.pushes]) { *total += count; }
            }
        }
        if let Some(gameplay) = &seat.member.gameplay {
            implausible_moves += gameplay.implausible_moves;
        }
    }

    let in_game_secs = in_game_ticks as f64 * TICK_STEP.as_secs_f64();
    let bot_minutes = (instance.members.len() as f64) * (in_game_secs / 60.0);
    let mantles_per_bot_min = if bot_minutes > 0.0 { total_mantles as f64 / bot_minutes } else { 0.0 };

    let total_ticks = tick_micros.len();
    let tick_mean_us = if total_ticks > 0 {
        tick_micros.iter().sum::<u64>() as f64 / total_ticks as f64
    } else {
        0.0
    };
    if total_ticks > 0 {
        let denom = (total_ticks as f64) * 1000.0;
        eprintln!("  [profile us/tick] sight: {:.0}, think: {:.0}, handle: {:.0}, other: {:.0}",
            PROF_SIGHT_NS.load(Ordering::Relaxed) as f64 / denom,
            PROF_THINK_NS.load(Ordering::Relaxed) as f64 / denom,
            PROF_HANDLE_NS.load(Ordering::Relaxed) as f64 / denom,
            (tick_mean_us
                - PROF_SIGHT_NS.load(Ordering::Relaxed) as f64 / denom
                - PROF_THINK_NS.load(Ordering::Relaxed) as f64 / denom
                - PROF_HANDLE_NS.load(Ordering::Relaxed) as f64 / denom).max(0.0));
    }
    tick_micros.sort_unstable();
    let tick_p95_us = tick_micros.get((total_ticks * 95) / 100).copied().unwrap_or(0) as f64;
    let tick_max_us = tick_micros.last().copied().unwrap_or(0) as f64;

    Ok(MatchReport {
        scores,
        winners,
        team_kills,
        team_deaths,
        in_game_secs,
        total_mantles,
        mantles_per_bot_min,
        tactics,
        kill_volumes,
        implausible_moves,
        escort_rounds,
        zone_control_captures,
        domination_captures,
        travel_samples,
        alive_samples,
        clumped_samples,
        group_samples,
        grouped_samples,
        closed_door_entries,
        stuck,
        still_samples,
        payload_samples,
        near_payload,
        uncontested_samples,
        overlap_samples,
        inside_payload,
        at_payload,
        payload_states,
        tick_mean_us,
        tick_p95_us,
        tick_max_us,
        total_ticks,
        log_dir,
    })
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
