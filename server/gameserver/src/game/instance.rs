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
use super::{ClientEvent, Choice, Member, Shared, admin, input, player, remote_player};

const QUEUE_CAPACITY: usize = 256;
/// Other members' soldiers in a client: entity handles and item instances clear of the client's
/// own, the range's and admin stand-ins.
const FIRST_REMOTE: u64 = 0x3_0000;
const REMOTE_ITEMS: u64 = 0x5_0000;
/// Load and the slowest tick are published once per window.
const LOAD_WINDOW: Duration = Duration::from_secs(1);

/// What an instance handles, from its members' connections.
pub enum Input {
    Client { conn: usize, event: ClientEvent },
    /// A choice the backend saved.
    Choice { conn: usize, choice: Choice },
    Admin { conn: usize, command: admin::Command, answer: oneshot::Sender<anyhow::Result<Value>> },
    /// Another player entering this world.
    Join { member: Box<Member>, outgoing: Sender<Outgoing> },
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
        log: EventLog) -> anyhow::Result<(u64, Sender<Input>)> {
        let open = (capacity > 1).then(|| {
            let running = self.running.lock().expect("instances");
            running.iter().find_map(|(id, running)| {
                let mut status = running.status.lock().expect("instance status");
                let fits = status.world == world && status.build == member.build.name
                    && status.members.len() + status.joining.len() < capacity;
                fits.then(|| {
                    status.joining.push(member.conn());
                    (*id, running.inputs.clone())
                })
            })
        }).flatten();
        let (member, outgoing) = match open {
            Some((id, inputs)) => match inputs.send(Input::Join { member: Box::new(member), outgoing }).await {
                Ok(()) => return Ok((id, inputs)),
                // The instance ended meanwhile; the player starts a new one.
                Err(returned) => match returned.0 {
                    Input::Join { member, outgoing } => (*member, outgoing),
                    _ => unreachable!("the returned input is the join"),
                },
            },
            None => (member, outgoing),
        };
        self.start(world, member, outgoing, log)
    }

    fn start(self: &Arc<Self>, world: WorldKind, member: Member, outgoing: Sender<Outgoing>, log: EventLog)
        -> anyhow::Result<(u64, Sender<Input>)> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let status = Arc::new(Mutex::new(Status { world, build: &member.build.name, members: vec![member.conn()],
            joining: Vec::new(), load: 0.0, slowest_tick: Duration::ZERO }));
        let (inputs, queue) = channel(QUEUE_CAPACITY);
        {
            let mut running = self.running.lock().expect("instances");
            ensure!(running.len() < self.limit, "the server already runs its limit of {} worlds", self.limit);
            running.insert(id, Running { status: status.clone(), inputs: inputs.clone() });
        }
        let instance = Instance { id, members: vec![Seat { member, outgoing, slot: 0 }], next_slot: 1,
            tick: Duration::from_secs(1) / self.tick_rate, status, log, instances: self.clone() };
        tokio::spawn(instance.run(queue));
        Ok((id, inputs))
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
        let Status { members, joining, .. } = &mut *status;
        joining.retain(|conn| !members.contains(conn));
    }

    fn handle(&mut self, input: Input) {
        let conn = match input {
            Input::Client { conn, .. } | Input::Choice { conn, .. } | Input::Admin { conn, .. } => conn,
            Input::Join { member, outgoing } => {
                self.log.event("instance-joined", json!({"instance": self.id, "conn": member.conn()}));
                self.members.push(Seat { member: *member, outgoing, slot: self.next_slot });
                self.next_slot += 1;
                return;
            }
        };
        let Some(index) = self.members.iter().position(|seat| seat.member.conn() == conn) else {
            if let Input::Admin { answer, .. } = input {
                let _ = answer.send(Err(anyhow::anyhow!("the player left the world")));
            }
            return;
        };
        let seat = &mut self.members[index];
        let member = &mut seat.member;
        let mut relayed = None;
        let reply = match input {
            Input::Client { event, .. } => {
                // Other members see this player through the input that follows their checkpoint.
                if event.message.opcode == member.build.events.input_batch && member.relayed.is_some() {
                    relayed = Some((member.input_checkpoint(), event.message.body.clone()));
                }
                member.handle(&event, member.server_clock())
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
        if let Some(reply) = reply && !seat.send(reply, &self.log) {
            let left = self.members.remove(index);
            self.forget(left.member.conn());
            return;
        }
        if let Some((previous, body)) = relayed {
            self.relay(index, previous, &body);
        }
        self.show(index);
    }

    /// Passes a member's input batch to every member who sees them.
    fn relay(&mut self, index: usize, previous: Option<input::Checkpoint>, body: &[u8]) {
        let sender = &mut self.members[index].member;
        let health = sender.appearance().map_or(player::INITIAL_HEALTH, |appearance| appearance.health);
        // Records hold offsets from the sender's input origin, the Practice entry.
        let origin = crate::content::get().practice_zone.spawn.position;
        let conn = sender.conn();
        let relayed = match input::relay(sender.build, body, LOCAL_PLAYER, previous, health, &mut sender.relayed, origin) {
            Ok(Some(relayed)) => relayed,
            Ok(None) => return,
            Err(error) => {
                self.log.event("remote-input-unsupported", json!({"conn": conn, "error": format!("{error:#}")}));
                return;
            }
        };
        let items = self.members[index].member.inventory().expect("a relaying member plays").clone();
        let log = &self.log;
        for seat in &mut self.members {
            let Some(Some(remote)) = seat.member.remotes.get(&conn) else { continue };
            let view = relayed.translated(|id| counterpart(id, seat, remote, &items));
            let Some(Some(remote)) = seat.member.remotes.get_mut(&conn) else { continue };
            let entity = remote.entity;
            let Some(played) = view.play(&mut remote.playback) else { continue };
            match remote_player::relayed_input(seat.member.build, entity, &played, &mut seat.member.ids) {
                Ok(frames) => { seat.send(("remote-input", frames), log); }
                Err(error) => log.event("remote-input-unsupported", json!({"conn": seat.member.conn(), "error": format!("{error:#}")})),
            }
        }
    }

    /// Shows a member's uses beyond their input, such as throws and aiming, to every member who sees them.
    fn show(&mut self, index: usize) {
        let sender = &mut self.members[index].member;
        let shown = sender.take_shown();
        let Some(items) = sender.inventory().cloned().filter(|_| !shown.is_empty()) else { return };
        let conn = sender.conn();
        let log = &self.log;
        for seat in &mut self.members {
            let Some(Some(remote)) = seat.member.remotes.get(&conn) else { continue };
            let views: Vec<_> = shown.iter().map(|shown| shown.translated(|id| counterpart(id, seat, remote, &items))).collect();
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
            shared.push(Shared { conn: member.conn(), slot: seat.slot, appearance, sequence, state: member.state, ongoing: member.ongoing(),
                name: member.admission.player.name.clone(), profile: member.admission.player.profile.clone() });
        }
        let log = &self.log;
        for seat in &mut self.members {
            if !seat.member.playing() {
                continue;
            }
            for other in &shared {
                if other.conn == seat.member.conn() {
                    continue;
                }
                match seat.member.remotes.get(&other.conn) {
                    None => {}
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
                match seat.member.show_remote(other, entity, REMOTE_ITEMS + 0x100 * other.slot) {
                    Ok((mut frames, inventory)) => {
                        let (known, values) = other.state;
                        if known != 0 {
                            frames.extend(remote_player::state_snapshot(seat.member.build, entity, known, values, &seat.member.ids));
                        }
                        let now = seat.member.server_clock();
                        seat.member.remotes.insert(other.conn, Some(Remote::new(entity, inventory, other.appearance.clone(), other.sequence, now)));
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
    }

    /// Removes a member who left from the other members' views.
    fn forget(&mut self, conn: usize) {
        let log = &self.log;
        for seat in &mut self.members {
            if let Some(Some(remote)) = seat.member.remotes.remove(&conn) {
                let frames = remote.remove(seat.member.build, &seat.member.ids);
                seat.send(("remote-player-left", frames), log);
            }
        }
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
fn counterpart(id: Id, seat: &Seat, remote: &Remote, sender_items: &Inventory) -> Option<Id> {
    remote_player::counterpart(id, remote.entity, sender_items, &remote.inventory, |id|
        if id.low == FIRST_REMOTE + seat.slot {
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
    use crate::wire::IdTable;

    fn member(kind: WorldKind, conn: usize, log: &EventLog) -> Member {
        let build = crate::build::season3();
        let world = World { kind, map: crate::content::get().practice_zone.map };
        Member::new(build, world, IdTable::default(), Admission::new(&[0; 32], &build.app_build_id, "test-auth"),
            log.clone(), conn, Settings::default(), PlayerData::default())
    }

    fn log(name: &str) -> EventLog {
        EventLog::open(&std::env::temp_dir().join(format!("battlecat-instance-test-{name}-{}", std::process::id()))).unwrap()
    }

    #[tokio::test]
    async fn a_full_process_refuses_worlds_until_a_player_leaves() {
        let log = log("limit");
        let instances = Arc::new(Instances::new(1, 30));
        let (outgoing, queue) = channel(1);
        let (_, inputs) = instances.join(WorldKind::Menu, 1, member(WorldKind::Menu, 1, &log), outgoing, log.clone()).await.unwrap();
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

    /// A member who plays with a faction, a preset loadout and an acknowledged input.
    fn playing(conn: usize, log: &EventLog) -> Member {
        let mut member = member(WorldKind::Practice, conn, log);
        member.ids.add(&[Id::NULL, LOCAL_PLAYER]);
        let player = &mut member.practice.as_mut().unwrap().player;
        player.phase = player::Phase::Playing;
        let faction = crate::content::get().faction(1).unwrap();
        player.applied = Some(player::Applied { faction: 1, ability: faction.abilities[0], character: None });
        player.loadout_contents = Some(crate::content::get().loadouts[0].clone());
        player.input = Some(input::Checkpoint { sequence: 896, clock: 0 });
        member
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
        let status = Arc::new(Mutex::new(Status { world: WorldKind::Practice, build: "season3", members: vec![1, 2], joining: Vec::new(),
            load: 0.0, slowest_tick: Duration::ZERO }));
        let mut instance = Instance { id: 1, members: vec![Seat { member: playing(1, &log), outgoing: first, slot: 0 },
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
        instance.members[0].member.practice.as_mut().unwrap().player.loadout_contents = Some(crate::content::get().loadouts[1].clone());
        instance.share();
        let changed = opcodes(&mut second_queue);
        assert!(changed.contains(&events.inventory_add) && changed.contains(&events.inventory_destroy), "{changed:?}");
        instance.share();
        assert!(opcodes(&mut second_queue).is_empty(), "a change is sent once");
        // A member who leaves disappears from the other's view.
        drop(instance.members.remove(0));
        instance.forget(1);
        assert_eq!(opcodes(&mut second_queue), [events.remove_entity]);
    }

    #[tokio::test]
    async fn other_members_see_a_members_aim_throw_and_explosion() {
        let log = log("uses");
        let (first, _first_queue) = channel(64);
        let (second, mut second_queue) = channel(64);
        let status = Arc::new(Mutex::new(Status { world: WorldKind::Practice, build: "season3", members: vec![1, 2], joining: Vec::new(),
            load: 0.0, slowest_tick: Duration::ZERO }));
        let mut instance = Instance { id: 1, members: vec![Seat { member: playing(1, &log), outgoing: first, slot: 0 },
            Seat { member: playing(2, &log), outgoing: second, slot: 1 }], next_slot: 2, tick: Duration::from_millis(33), status,
            log: log.clone(), instances: Arc::new(Instances::new(4, 30)) };
        let events = &crate::build::season3().events;
        // The first member holds the frag preset, which the captured throw uses.
        let member = &mut instance.members[0].member;
        let practice = member.practice.as_mut().unwrap();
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
        instance.members[0].member.practice.as_mut().unwrap().player.input = None;
        send(&mut instance, fixture!("season3-frag-throw-input"));
        assert_eq!(opcodes(&mut second_queue), [events.id_table, events.throw_confirmation]);
        let member = &mut instance.members[0].member;
        let practice = member.practice.as_mut().unwrap();
        let handover = practice.player.abilities.grenades[0].handover_at;
        practice.tick(crate::build::season3(), &mut member.ids, handover);
        instance.show(0);
        assert_eq!(opcodes(&mut second_queue), [events.id_table, events.skill_start]);
    }
}
