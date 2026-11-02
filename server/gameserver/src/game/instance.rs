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
use crate::session::Outgoing;
use crate::wire::Id;

use super::world::{LOCAL_PLAYER, WorldKind};
use super::inventory::Inventory;
use super::remote_player::Remote;
use super::{ClientEvent, Choice, Member, Shared, admin, input, player, remote_player, team};

const QUEUE_CAPACITY: usize = 256;
/// Other members' soldiers in a client: entity handles and item instances clear of the client's
/// own, the range's and admin stand-ins.
const FIRST_REMOTE: u64 = 0x3_0000;
/// Load and the slowest tick are published once per window.
const LOAD_WINDOW: Duration = Duration::from_secs(1);

/// What an instance handles, from its members' connections.
pub enum Input {
    Lobby { conn: usize, snapshot: Option<super::lobby::Snapshot> },
    Client { conn: usize, event: ClientEvent },
    /// A choice the backend saved.
    Choice { conn: usize, choice: Choice },
    Admin { conn: usize, command: admin::Command, answer: oneshot::Sender<anyhow::Result<Value>> },
    /// Another player entering this world.
    Join { member: Box<Member>, outgoing: Sender<Outgoing>, answer: oneshot::Sender<anyhow::Result<Vec<u8>>> },
}

/// The running instances of this process, limited by server.ini.
pub struct Instances {
    limit: usize,
    tick_rate: u32,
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
}

impl Instances {
    pub fn new(limit: usize, tick_rate: u32) -> Self {
        Self { limit, tick_rate, next: AtomicU64::new(1),
            running: Mutex::new(HashMap::new()) }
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
            profiles: HashMap::from([(member.conn(), member.admission.player.profile.clone())]), load: 0.0, slowest_tick: Duration::ZERO }));
        let (inputs, queue) = channel(QUEUE_CAPACITY);
        running.insert(id, Running { status: status.clone(), inputs: inputs.clone() });
        let match_flow = member.match_plan().map(|p| super::match_world::Flow::new(p, Instant::now()));
        let instance = Instance { id, match_flow, members: vec![Seat { member, outgoing, slot: 0 }], next_slot: 1,
            tick: Duration::from_secs(1) / self.tick_rate, status, log, instances: self.clone() };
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

struct DeploymentView {
    owner: usize,
    instance: Id,
    owner_entity: Id,
    sender_entity: Id,
}

impl Seat {
    /// A member whose queue is full falls behind the world; dropping its queue ends the session.
    fn send(&self, reply: Outgoing, log: &EventLog) -> bool {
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
    members: Vec<Seat>,
    next_slot: u64,
    tick: Duration,
    status: Arc<Mutex<Status>>,
    log: EventLog,
    instances: Arc<Instances>,
}

impl Instance {
    async fn run(mut self, mut inputs: Receiver<Input>) {
        self.log.event("instance-started", json!({"instance": self.id, "conn": self.members[0].member.conn()}));
        let mut ticks = tokio::time::interval(self.tick);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let (mut window, mut busy, mut slowest) = (Instant::now(), Duration::ZERO, Duration::ZERO);
        loop {
            tokio::select! {
                input = inputs.recv() => {
                    let Some(input) = input else { break };
                    let started = Instant::now();
                    self.handle(input);
                    busy += started.elapsed();
                }
                _ = ticks.tick() => {
                    let started = Instant::now();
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
                let mut status = self.status.lock().expect("instance status");
                status.load = busy.as_secs_f64() / window.elapsed().as_secs_f64();
                status.slowest_tick = slowest;
                (window, busy, slowest) = (Instant::now(), Duration::ZERO, Duration::ZERO);
            }
        }
        self.log.event("instance-ended", json!({"instance": self.id}));
    }

    fn publish_members(&self) {
        let mut status = self.status.lock().expect("instance status");
        status.members = self.members.iter().map(|seat| seat.member.conn()).collect();
        let Status { members, joining, profiles, .. } = &mut *status;
        joining.retain(|conn| !members.contains(conn));
        profiles.retain(|conn, _| members.contains(conn) || joining.contains(conn));
    }

    fn handle(&mut self, input: Input) {
        let conn = match input {
            Input::Lobby { conn, .. } | Input::Client { conn, .. } | Input::Choice { conn, .. } | Input::Admin { conn, .. } => conn,
            Input::Join { mut member, outgoing, answer } => {
                let conn = member.conn();
                member.team = member.match_plan().map(|p| p.team).or_else(|| (member.world.kind != WorldKind::Menu)
                    .then(|| team::for_join(self.members.iter().map(|seat| seat.member.team))));
                let bootstrap = member.bootstrap();
                if bootstrap.is_ok() {
                    self.log.event("instance-joined", json!({"instance": self.id, "conn": conn, "team": member.team}));
                    self.members.push(Seat { member: *member, outgoing, slot: self.next_slot });
                    self.next_slot += 1;
                }
                self.publish_members();
                self.status.lock().expect("instance status").joining.retain(|joining| *joining != conn);
                let _ = answer.send(bootstrap);
                return;
            }
        };
        let Some(index) = self.members.iter().position(|seat| seat.member.conn() == conn) else {
            if let Input::Admin { answer, .. } = input {
                let _ = answer.send(Err(anyhow::anyhow!("the player left the world")));
            }
            return;
        };
        if matches!(&input, Input::Admin { command: admin::Command::Team(_) | admin::Command::TeamSync, .. }) {
            let Input::Admin { command, answer, .. } = input else { unreachable!() };
            let result = self.team_command(index, command);
            let _ = answer.send(result);
            return;
        }
        let seat = &mut self.members[index];
        let member = &mut seat.member;
        let was_ready = member.ready;
        let mut relayed = None;
        let mut reply = match input {
            Input::Lobby { snapshot, .. } => {
                member.lobby.update(snapshot);
                member.ready.then(|| ("lobby-update", member.lobby.frames(member.build, &mut member.ids, &member.playlists)))
            }
            Input::Client { event, .. } => {
                // Other members see this player through the input that follows their checkpoint.
                if event.message.opcode == member.build.events.input_batch && member.relayed.is_some() {
                    relayed = Some((member.input_checkpoint(), event.message.body.clone()));
                }
                let reply = member.handle(&event, member.server_clock());
                if relayed.as_ref().is_some_and(|(previous, _)| *previous == member.input_checkpoint()) {
                    relayed = None;
                }
                reply
            }
            Input::Choice { choice, .. } => Some(member.confirm(choice)),
            Input::Admin { command, answer, .. } => {
                let (result, frames) = match member.admin(&command, member.server_clock()) {
                    Ok((value, frames)) => (Ok(value), frames),
                    Err(error) => (Err(error), Vec::new()),
                };
                let _ = answer.send(result);
                (!frames.is_empty()).then_some(("admin", frames))
            }
            Input::Join { .. } => unreachable!("joins are handled above"),
        };
        if !was_ready && member.ready && let Some(flow) = &self.match_flow {
            let (_, frames) = member.match_state(&flow.current(Instant::now()));
            reply.as_mut().expect("PlayerReady supplies EnterWorld").1.extend(frames);
        }
        if !was_ready && member.ready && member.world.kind == WorldKind::Menu {
            let frames = member.lobby.frames(member.build, &mut member.ids, &member.playlists);
            if let Some((_, reply)) = &mut reply { reply.extend(frames); } else { reply = Some(("lobby-update", frames)); }
        }
        if let Some(reply) = reply && !seat.send(reply, &self.log) {
            let left = self.members.remove(index);
            self.forget(left.member.conn());
            return;
        }
        if let Some((previous, body)) = relayed {
            self.relay(index, previous, &body);
        }
        let shots = self.members[index].member.gameplay.as_mut().map(|practice| practice.take_shots()).unwrap_or_default();
        for shot in shots { self.damage_deployments(index, &shot); }
        self.show(index);
        if !was_ready && self.members[index].member.ready { self.sync_teams(); self.sync_match_roster(); }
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
                frames.extend(team::message(member.build, deployment.entity, member.team, &member.ids));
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

    fn sync_match_roster(&mut self) {
        let roster = self.members.iter().map(|seat| (seat.member.conn(), seat.slot,
            seat.member.admission.player.clone(), seat.member.team)).collect::<Vec<_>>();
        for seat in &mut self.members {
            let member = &mut seat.member;
            if !member.ready || member.match_plan().is_none() { continue; }
            let entries = roster.iter().map(|(conn, slot, player, team)| super::match_roster::Entry {
                entity: if *conn == member.conn() { LOCAL_PLAYER } else { Id { low: FIRST_REMOTE + slot, ..LOCAL_PLAYER } },
                profile: player.profile.clone(), name: player.name.clone(), team: *team,
            }).collect();
            let frames = super::match_roster::sync(member.build, entries, &mut member.match_roster, &mut member.ids);
            if !frames.is_empty() { seat.send(("match-roster", frames), &self.log); }
        }
    }

    fn damage_deployments(&mut self, shooter: usize, shot: &super::gameplay::AcceptedShot) {
        let sender = &self.members[shooter].member;
        let Some(team) = sender.team else { return; };
        let Some(weapon) = sender.build.combat.weapons.get(&shot.action.item_type) else { return; };
        if shot.action.rays.len() > shot.rounds as usize * weapon.bullets_per_round as usize { return; }
        let max_distance = weapon.ranges[2] * (1. + shot.bonus.ranges[2]);
        let mut damage = HashMap::<usize, f32>::new();
        for ray in shot.action.rays.iter().filter(|ray| ray.shot.is_some()) {
            let hit = self.members.iter().enumerate().filter_map(|(index, seat)| {
                // The authored shield body part is HostileOnly / AllyOnly penetration.
                if seat.member.team.is_none_or(|owner_team| owner_team == team) { return None; }
                let deployment = seat.member.gameplay.as_ref()?.player.abilities.deployment?;
                let entity = if index == shooter { deployment.entity } else {
                    sender.remotes.get(&seat.member.conn())?.as_ref()?.deployment_entity(deployment.instance)?
                };
                if !ray.agents.contains(&entity) { return None; }
                let (fraction, distance) = deployment.hit(ray, max_distance)?;
                Some((index, fraction, distance))
            }).min_by(|a, b| a.1.total_cmp(&b.1));
            if let Some((index, _, distance)) = hit {
                let amount = super::practice_targets::damage(weapon, shot.bonus, distance, crate::content::TargetPart::Body);
                if amount > 0. { *damage.entry(index).or_default() += amount; }
            }
        }
        for (index, amount) in damage {
            let member = &mut self.members[index].member;
            let now = member.server_clock();
            let practice = member.gameplay.as_mut().expect("deployment owner");
            practice.player.abilities.damage_deployment(amount, now);
            let deployment = practice.player.abilities.deployment.expect("hit deployment");
            let frames = deployment.health(member.build, practice.player.snapshot_clock(member.build, now), &member.ids);
            self.members[index].send(("deployment-health", frames), &self.log);
            self.show(index);
        }
    }

    /// Passes a member's input batch to every member who sees them.
    fn relay(&mut self, index: usize, previous: Option<input::Checkpoint>, body: &[u8]) {
        let sender = &mut self.members[index].member;
        let health = sender.appearance().map_or(player::INITIAL_HEALTH, |appearance| appearance.health);
        // S3 records hold offsets from this sender's initial WorldInfo transform.
        let origin = sender.spawn().position;
        let conn = sender.conn();
        let mut relayed = match input::relay(sender.build, body, LOCAL_PLAYER, previous, health, &mut sender.relayed, origin) {
            Ok(Some(relayed)) => relayed,
            Ok(None) => return,
            Err(error) => {
                self.log.event("remote-input-unsupported", json!({"conn": conn, "error": format!("{error:#}")}));
                return;
            }
        };
        relayed.complete_from(&sender.gameplay.as_ref().expect("gameplay").player.input_history, health, origin);
        let items = self.members[index].member.inventory().expect("a relaying member plays").clone();
        let deployment_ids = self.deployment_views(index);
        let log = &self.log;
        for seat in &mut self.members {
            let Some(Some(remote)) = seat.member.remotes.get(&conn) else { continue };
            let view = relayed.translated(|id| counterpart(id, seat, remote, &items, &deployment_ids));
            let Some(Some(remote)) = seat.member.remotes.get_mut(&conn) else { continue };
            let entity = remote.entity;
            let Some(played) = view.play(&mut remote.playback) else { continue };
            match remote_player::relayed_input(seat.member.build, entity, &played, &mut seat.member.ids) {
                Ok(frames) => { seat.send(("remote-input", frames), log); }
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
                seat.send(("remote-use", frames), log);
            }
        }
        if deployments { self.sync_teams(); }
    }

    /// Shows every playing member to every other playing member, and their changes to those who see them.
    fn share(&mut self) {
        if self.members.len() < 2 {
            return;
        }
        let mut shared = Vec::new();
        for seat in &mut self.members {
            let member = &mut seat.member;
            let Some(appearance) = member.appearance() else { continue };
            let Some(sequence) = member.relayed.or_else(|| member.input_checkpoint().map(|checkpoint| checkpoint.sequence)) else { continue };
            member.relayed = Some(sequence);
            let player = &member.gameplay.as_ref().expect("playing member").player;
            shared.push(Shared { conn: member.conn(), slot: seat.slot, appearance, sequence, spawn: player.position, incarnation: player.incarnation,
                selected_weapon: player.inventory.selected_weapon, team: member.team, state: member.state, ongoing: member.ongoing(),
                name: member.admission.player.name.clone(), profile: member.admission.player.profile.clone() });
        }
        let mut changed = false;
        let log = &self.log;
        for seat in &mut self.members {
            if !seat.member.playing() {
                continue;
            }
            for other in &shared {
                if other.conn == seat.member.conn() {
                    continue;
                }
                if let Some(Some(remote)) = seat.member.remotes.get_mut(&other.conn) {
                    remote.inventory.selected_weapon = other.selected_weapon;
                }
                match seat.member.remotes.get(&other.conn) {
                    None => {}
                    Some(Some(remote)) if remote.incarnation != other.incarnation => {
                        match seat.member.respawn_remote(other) {
                            Ok(frames) => { seat.send(("remote-respawn", frames), log); }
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
                        seat.member.remotes.insert(other.conn, Some(remote));
                        for ongoing in &other.ongoing {
                            match seat.member.render_shown(other.conn, ongoing) {
                                Ok(rendered) => frames.extend(rendered),
                                Err(error) => log.event("remote-use-unsupported", json!({"conn": seat.member.conn(), "other": other.conn,
                                    "error": format!("{error:#}")})),
                            }
                        }
                        log.event("remote-player-shown", json!({"conn": seat.member.conn(), "other": other.conn, "entity": entity.to_guid()}));
                        seat.send(("remote-player", frames), log);
                    }
                    Err(error) => {
                        // Without player creation for this build the others stay hidden; trying again would repeat the error.
                        seat.member.remotes.insert(other.conn, None);
                        log.event("remote-player-unsupported", json!({"conn": seat.member.conn(), "error": format!("{error:#}")}));
                    }
                }
            }
        }
        if changed { self.sync_teams(); }
    }

    /// Removes a member who left from the other members' views.
    fn forget(&mut self, conn: usize) {
        if let Some(flow) = &mut self.match_flow { flow.depart(); }
        let log = &self.log;
        for seat in &mut self.members {
            if let Some(Some(remote)) = seat.member.remotes.remove(&conn) {
                let frames = remote.remove(seat.member.build, &seat.member.ids);
                seat.send(("remote-player-left", frames), log);
            }
        }
        self.sync_teams();
        self.sync_match_roster();
    }

    /// Advances every member's world state, drops members whose session ended and shows new players.
    fn on_tick(&mut self) {
        let log = &self.log;
        let mut left = Vec::new();
        self.members.retain_mut(|seat| {
            let stays = !seat.outgoing.is_closed() && {
                let clock = seat.member.server_clock();
                seat.member.tick(clock).is_none_or(|reply| seat.send(reply, log))
            };
            if !stays {
                left.push(seat.member.conn());
            }
            stays
        });
        for conn in left {
            self.forget(conn);
        }
        self.sync_match_roster();
        let loaded = self.members.iter().filter(|seat| seat.member.ready).count();
        let snapshots = self.match_flow.as_mut().map_or_else(Vec::new, |flow| flow.tick(Instant::now(), loaded));
        for snapshot in snapshots {
            for seat in &mut self.members {
                if !seat.member.ready { continue; }
                let frames = seat.member.match_state(&snapshot);
                seat.send(frames, &self.log);
            }
        }
        for index in 0..self.members.len() {
            self.show(index);
        }
        let log = &self.log;
        for seat in &mut self.members {
            let frames = seat.member.render_pending();
            if !frames.is_empty() {
                seat.send(("remote-use", frames), log);
            }
        }
        self.share();
    }
}

/// A sender's ID as the member at `seat` knows it, where the sender's soldier is `remote`. In the
/// sender's client this member's soldier is the slot's entity; other soldiers keep their names.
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
    async fn a_late_player_ready_receives_the_active_match_phase_without_disabling_physics_again() {
        use super::super::{match_info::GameModeState, match_world};
        use crate::wire::{FrameReader, Message, Reader};
        for build in [crate::build::season2(), crate::build::season3()] {
            let log = log(&format!("late-match-ready-{}", build.name));
            let plan = match_world::test_plan(build, 1, 0, 0, 2);
            let mut member = match_member(1, plan, &log); member.build = build;
            member.bootstrap().unwrap();
            let (outgoing, mut queue) = channel(64);
            let now = Instant::now();
            let mut flow = match_world::Flow::new(plan, now - Duration::from_secs(56));
            flow.tick(now - Duration::from_secs(56), 2);
            assert_eq!(flow.tick(now, 2).last().unwrap().state, GameModeState::InGame);
            let status = Arc::new(Mutex::new(Status { world: WorldKind::Match, build: "test", members: vec![1],
                joining: Vec::new(), match_id: Some(plan.id), profiles: HashMap::new(), load: 0.0, slowest_tick: Duration::ZERO }));
            let mut instance = Instance { id: 1, match_flow: Some(flow), members: vec![Seat { member, outgoing, slot: 0 }],
                next_slot: 1, tick: Duration::from_millis(33), status, log: log.clone(), instances: Arc::new(Instances::new(4, 30)) };
            let frame = crate::wire::message(build.events.client_player_ready, &[]);
            instance.handle(Input::Client { conn: 1, event: ClientEvent { stream_type: 2,
                message: Message::parse(&frame).unwrap(), frame } });
            let mut frames = FrameReader::default();
            while let Ok((_, bytes)) = queue.try_recv() { frames.push(&bytes); }
            let states: Vec<_> = std::iter::from_fn(|| frames.next_frame().unwrap())
                .map(|frame| Message::parse(&frame).unwrap()).filter(|m| m.opcode == build.events.game_mode_state)
                .map(|m| Reader::new(&m.body).int().unwrap()).collect();
            assert_eq!(states, [GameModeState::InGame as i32]);
            assert!(!instance.members[0].member.gameplay.as_ref().unwrap().selection_open);
        }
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
            let status = Arc::new(Mutex::new(Status { world: WorldKind::Match, build: "test", members: vec![1, 2], joining: Vec::new(),
                match_id: members[0].member.match_plan().map(|p| p.id), profiles: HashMap::new(), load: 0.0, slowest_tick: Duration::ZERO }));
            let mut instance = Instance { id: 1, match_flow: None, members, next_slot: 2, tick: Duration::from_millis(33), status,
                log: log.clone(), instances: Arc::new(Instances::new(4, 30)) };
            instance.share();
            for (index, queue) in queues.iter_mut().enumerate() {
                let member = &instance.members[index].member;
                let remote = member.remotes[&(2 - index)].as_ref().unwrap();
                assert!(remote.appearance.character.is_some());
                assert_eq!(remote.inventory.selected_weapon, 0, "the primary weapon is drawn without a client equip request");
                let mut frames = FrameReader::default();
                while let Ok((_, data)) = queue.try_recv() { frames.push(&data); }
                let sent = std::iter::from_fn(|| frames.next_frame().unwrap()).map(|f| Message::parse(&f).unwrap()).collect::<Vec<_>>();
                assert!(sent.iter().any(|m| Some(m.opcode) == build.events.create_player));
                assert!(sent.iter().any(|m| m.opcode == build.events.inventory_equip));
            }
        }
    }

    #[tokio::test]
    async fn the_match_roster_includes_self_before_character_selection_and_tracks_team_changes_and_departures() {
        use crate::{build::{season2, season3}, wire::{FrameReader, Message, Reader}};
        fn packets(queue: &mut Receiver<Outgoing>, opcode: u16) -> Vec<Message> {
            let mut frames = FrameReader::default();
            while let Ok((_, data)) = queue.try_recv() { frames.push(&data); }
            std::iter::from_fn(|| frames.next_frame().unwrap()).map(|f| Message::parse(&f).unwrap())
                .filter(|m| m.opcode == opcode).collect()
        }
        fn entry(member: &Member, message: &Message, entity: Id, name: &str, team: team::Team, departed: bool) {
            let mut r = Reader::new(&message.body);
            assert_eq!(r.u64().unwrap(), 0x1f);
            assert_eq!(r.uint().unwrap(), member.ids.index(entity).unwrap());
            assert_eq!(r.uint().unwrap(), member.ids.index(super::super::match_roster::LITERAL_NAME).unwrap());
            assert_eq!(r.string(128).unwrap(), name);
            assert_eq!(r.uint().unwrap(), 0);
            assert_eq!(r.int().unwrap(), 0);
            assert_eq!(r.int().unwrap(), team::native(Some(team)));
            assert_eq!(r.boolean().unwrap(), departed);
            assert_eq!(r.byte().unwrap(), 2);
            assert!(crate::tickets::profile_id(r.string(36).unwrap()));
            r.finish().unwrap();
        }
        for build in [season2(), season3()] {
            let log = log(&format!("match-roster-{}", build.name));
            let mut queues = Vec::new();
            let mut members = Vec::new();
            for slot in 0..2 {
                let plan = super::super::match_world::test_plan(build, 1, slot, 0, 2);
                let mut member = match_member(slot + 1, plan, &log);
                member.build = build;
                member.admission.player.name = format!("Player{slot}");
                member.bootstrap().unwrap(); member.on_player_ready(0).unwrap();
                assert!(member.appearance().is_none());
                let (outgoing, queue) = channel(64); queues.push(queue);
                members.push(Seat { member, outgoing, slot: slot as u64 });
            }
            let status = Arc::new(Mutex::new(Status { world: WorldKind::Match, build: "test", members: vec![1, 2], joining: Vec::new(),
                match_id: Some(Id { low: 0, high: 1 }), profiles: HashMap::new(), load: 0.0, slowest_tick: Duration::ZERO }));
            let mut instance = Instance { id: 1, match_flow: None, members, next_slot: 2, tick: Duration::from_millis(33), status,
                log: log.clone(), instances: Arc::new(Instances::new(4, 30)) };
            instance.sync_match_roster();
            for (index, queue) in queues.iter_mut().enumerate() {
                let sent = packets(queue, build.events.match_player);
                assert_eq!(sent.len(), 2, "self and peer are present without an appearance or input checkpoint");
                for slot in 0..2 {
                    entry(&instance.members[index].member, &sent[slot],
                        if index == slot { LOCAL_PLAYER } else { Id { low: FIRST_REMOTE + slot as u64, ..LOCAL_PLAYER } },
                        &format!("Player{slot}"), if slot == 0 { team::Team::Alpha } else { team::Team::Bravo }, false);
                }
            }
            instance.sync_match_roster();
            assert!(queues.iter_mut().all(|q| q.try_recv().is_err()), "unchanged rosters do not fill the output queue");
            instance.members[1].member.team = Some(team::Team::Alpha);
            instance.sync_match_roster();
            for (index, queue) in queues.iter_mut().enumerate() {
                let sent = packets(queue, build.events.match_player); assert_eq!(sent.len(), 1);
                entry(&instance.members[index].member, &sent[0], if index == 1 { LOCAL_PLAYER } else { Id { low: FIRST_REMOTE + 1, ..LOCAL_PLAYER } },
                    "Player1", team::Team::Alpha, false);
            }
            instance.members.remove(1); instance.forget(2);
            let departed = packets(&mut queues[0], build.events.match_player); assert_eq!(departed.len(), 1);
            entry(&instance.members[0].member, &departed[0], Id { low: FIRST_REMOTE + 1, ..LOCAL_PLAYER }, "Player1", team::Team::Alpha, true);
            instance.sync_match_roster();
            assert!(packets(&mut queues[0], build.events.match_player).is_empty(), "a solo player remains listed");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn match_instances_are_isolated_and_preserve_roster_teams_even_when_bravo_arrives_first() {
        let log = log("match-isolation");
        let instances = Arc::new(Instances::new(4, 30));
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

    fn log(name: &str) -> EventLog {
        EventLog::open(&std::env::temp_dir().join(format!("battlecat-instance-test-{name}-{}", std::process::id()))).unwrap()
    }

    #[tokio::test]
    async fn a_full_process_refuses_worlds_until_a_player_leaves() {
        let log = log("limit");
        let instances = Arc::new(Instances::new(1, 30));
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
    async fn practice_players_share_a_world_up_to_its_capacity() {
        let log = log("shared");
        let instances = Arc::new(Instances::new(8, 30));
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
                let instances = Arc::new(Instances::new(2, 30));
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
            let instances = Arc::new(Instances::new(8, 30));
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
                let (_, expected_bootstrap) = world.bootstrap(build,
                    &Admission::new(&[0; 32], &build.app_build_id, "test-auth").issue_matchmaking_token().unwrap(),
                    &PlayerData::default(), Some(team), &crate::game::playlists::defaults(build)).unwrap();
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
        let mut member = member(WorldKind::Practice, conn, log);
        member.ready = true;
        member.ids.add(&[Id::NULL, LOCAL_PLAYER]);
        let player = &mut member.gameplay.as_mut().unwrap().player;
        player.phase = player::Phase::Playing;
        let faction = crate::content::get().faction(1).unwrap();
        player.applied = Some(player::Applied { faction: 1, ability: faction.abilities[0], character: None });
        player.loadout_contents = Some(crate::content::get().loadouts[0].clone());
        player.input = Some(input::Checkpoint { sequence: 896, clock: 0 });
        member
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
            let status = Arc::new(Mutex::new(Status { world: WorldKind::Practice, build: "test", members: vec![1, 2], joining: Vec::new(), match_id: None, profiles: HashMap::new(),
                load: 0.0, slowest_tick: Duration::ZERO }));
            let mut instance = Instance { id: 1, match_flow: None, members: vec![Seat { member: first, outgoing: owner, slot: 0 },
                Seat { member: second, outgoing: observer, slot: 1 }], next_slot: 2, tick: Duration::from_millis(33), status,
                log: log.clone(), instances: Arc::new(Instances::new(4, 30)) };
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
            let creation = messages(&mut late_queue).into_iter().find(|message| Some(message.opcode) == build.events.create_player
                && message.body.windows(b"TeamOwner".len()).any(|bytes| bytes == b"TeamOwner")).unwrap();
            let profile = instance.members[0].member.admission.player.profile.as_bytes();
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
            let status = Arc::new(Mutex::new(Status { world: WorldKind::Practice, build: "test", members: vec![1, 2, 3, 4],
                joining: Vec::new(), match_id: None, profiles: HashMap::new(), load: 0.0, slowest_tick: Duration::ZERO }));
            let mut instance = Instance { id: 1, match_flow: None, members, next_slot: 4, tick: Duration::from_millis(33), status,
                log: log.clone(), instances: Arc::new(Instances::new(4, 30)) };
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
                assert_eq!(frames, expected);
                assert!(queue.try_recv().is_err());
            }
            // Keep aiming for a later join, without starting a historical reload there.
            let mut aim = crate::wire::Writer::default();
            aim.raw_id(LOCAL_PLAYER); aim.raw(&[2, 1, 2, 2]);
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
            assert!(crate::wire::Message::parse(&snapshot).unwrap().body.ends_with(&[2, 1, 2, 2]), "no historical reload impulse or ammunition fields");
        }
    }

    fn opcodes(queue: &mut Receiver<Outgoing>) -> Vec<u16> {
        let mut reader = crate::wire::FrameReader::default();
        while let Ok((_, frames)) = queue.try_recv() {
            reader.push(&frames);
        }
        std::iter::from_fn(|| reader.next_frame().unwrap()).map(|frame| crate::wire::Message::parse(&frame).unwrap().opcode).collect()
    }

    #[tokio::test]
    async fn playing_members_see_each_other_and_receive_each_others_input() {
        let log = log("remote");
        let (first, mut first_queue) = channel(64);
        let (second, mut second_queue) = channel(64);
        let status = Arc::new(Mutex::new(Status { world: WorldKind::Practice, build: "season3", members: vec![1, 2], joining: Vec::new(), match_id: None, profiles: HashMap::new(),
            load: 0.0, slowest_tick: Duration::ZERO }));
        let mut instance = Instance { id: 1, match_flow: None, members: vec![Seat { member: playing(1, &log), outgoing: first, slot: 0 },
            Seat { member: playing(2, &log), outgoing: second, slot: 1 }], next_slot: 2, tick: Duration::from_millis(33), status,
            log: log.clone(), instances: Arc::new(Instances::new(4, 30)) };
        let events = &crate::build::season3().events;
        instance.share();
        for queue in [&mut first_queue, &mut second_queue] {
            assert!(opcodes(queue).contains(&events.create_player.unwrap()), "each member is shown the other");
        }
        instance.share();
        assert!(opcodes(&mut second_queue).is_empty(), "a member is shown once");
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
        instance.forget(1);
        assert_eq!(opcodes(&mut second_queue), [events.remove_entity, events.set_team, events.teammates]);
    }

    #[tokio::test]
    async fn a_player_joining_after_the_only_complete_input_record_receives_movement() {
        use crate::wire::{Message, Reader, Writer};
        let log = log("late-input-baseline");
        let build = crate::build::season3();
        let (first, mut first_queue) = channel(64);
        let mut owner = playing(1, &log);
        owner.gameplay.as_mut().unwrap().player.input = None;
        let status = Arc::new(Mutex::new(Status { world: WorldKind::Practice, build: "season3", members: vec![1, 2],
            joining: Vec::new(), match_id: None, profiles: HashMap::new(), load: 0., slowest_tick: Duration::ZERO }));
        let mut instance = Instance { id: 1, match_flow: None, members: vec![Seat { member: owner, outgoing: first, slot: 0 }],
            next_slot: 2, tick: Duration::from_millis(33), status, log: log.clone(), instances: Arc::new(Instances::new(4, 30)) };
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
            let status = Arc::new(Mutex::new(Status { world: WorldKind::Practice, build: "test", members: vec![1, 2], joining: vec![], match_id: None, profiles: HashMap::new(),
                load: 0., slowest_tick: Duration::ZERO }));
            let mut instance = Instance { id: 1, match_flow: None, members, next_slot: 2, tick: Duration::from_millis(33), status,
                log: log.clone(), instances: Arc::new(Instances::new(4, 30)) };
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
            let status = Arc::new(Mutex::new(Status { world: WorldKind::Practice, build: "test", members: vec![1, 2, 3],
                joining: Vec::new(), match_id: None, profiles: HashMap::new(), load: 0.0, slowest_tick: Duration::ZERO }));
            let mut instance = Instance { id: 1, match_flow: None, members, next_slot: 3, tick: Duration::from_millis(33), status,
                log: log.clone(), instances: Arc::new(Instances::new(4, 30)) };
            instance.share();
            for queue in &mut queues { opcodes(queue); }
            for (owner, frame) in throws.into_iter().take(2).enumerate() {
                instance.handle(Input::Client { conn: owner + 1, event: ClientEvent { stream_type: 3,
                    message: Message::parse(&frame).unwrap(), frame } });
                assert!(instance.members[owner].member.gameplay.as_ref().unwrap().player.abilities.deployment.is_some(),
                    "{} owner {}", build.app_build_id, owner + 1);
            }
            for queue in &mut queues { opcodes(queue); }
            // Run the actual instance tick that previously panicked when the remote NPC was created.
            let landing = Duration::from_millis(request.end.elapsed_ms as u64 + 100);
            for seat in &mut instance.members { seat.member.started = Instant::now() - landing; }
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
                    let relayed = input::relay(build, &message.body, LOCAL_PLAYER, None, 100, &mut None, [0.; 3]).unwrap().unwrap();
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
                        assert!(played.ids().contains(&expected), "a wall reference must not discard the entire weapon action");
                        assert!(played.ids().contains(&remote.entity));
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
                end: [position[0], position[1] + 1., position[2] + 5.], agents: vec![remote_entity], shot: Some((1, 0)) };
            // Align with the actual wall's heading by finding a short authored-panel crossing.
            if deployment.hit(&ray, 10.).is_none() {
                ray.origin = Some([position[0] - 5., position[1] + 1., position[2]]);
                ray.end = [position[0] + 5., position[1] + 1., position[2]];
            }
            assert!(deployment.hit(&ray, 10.).is_some());
            action.rays = vec![ray];
            let shot = super::super::gameplay::AcceptedShot { action, rounds: 1, bonus: crate::build::CombatBonus::default() };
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
                while let Ok((_, frames)) = queue.try_recv() { sent.extend(frames); }
                assert!(sent.windows(expected.len()).any(|bytes| bytes == expected), "existing shields change team in every view");
            }
            instance.damage_deployments(2, &shot);
            assert_eq!(instance.members[0].member.gameplay.as_ref().unwrap().player.abilities.deployment, after,
                "the authoritative damage rule uses the changed team immediately");
        }
    }

    #[tokio::test]
    async fn other_members_see_a_members_aim_throw_and_explosion() {
        let log = log("uses");
        let (first, _first_queue) = channel(64);
        let (second, mut second_queue) = channel(64);
        let status = Arc::new(Mutex::new(Status { world: WorldKind::Practice, build: "season3", members: vec![1, 2], joining: Vec::new(), match_id: None, profiles: HashMap::new(),
            load: 0.0, slowest_tick: Duration::ZERO }));
        let mut instance = Instance { id: 1, match_flow: None, members: vec![Seat { member: playing(1, &log), outgoing: first, slot: 0 },
            Seat { member: playing(2, &log), outgoing: second, slot: 1 }], next_slot: 2, tick: Duration::from_millis(33), status,
            log: log.clone(), instances: Arc::new(Instances::new(4, 30)) };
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
        send(&mut instance, crate::wire::hex::decode("161180808080100102010202").unwrap());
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
}
