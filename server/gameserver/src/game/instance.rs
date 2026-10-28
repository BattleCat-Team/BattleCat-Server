//! Running worlds. Each instance is one task that alone owns its world state and its members.
//! It handles their inputs on arrival and advances time-driven state on a fixed tick.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::ensure;
use serde_json::{Value, json};
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::mpsc::{Receiver, Sender, channel};
use tokio::sync::oneshot;

use crate::eventlog::EventLog;
use crate::session::Outgoing;

use super::world::WorldKind;
use super::{ClientEvent, Choice, Member, admin};

const QUEUE_CAPACITY: usize = 256;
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
        let instance = Instance { id, members: vec![Seat { member, outgoing }], tick: Duration::from_secs(1) / self.tick_rate,
            status, log, instances: self.clone() };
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
                self.members.push(Seat { member: *member, outgoing });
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
        let reply = match input {
            Input::Client { event, .. } => member.handle(&event, member.server_clock()),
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
            self.members.remove(index);
        }
    }

    /// Advances every member's world state and drops members whose session ended.
    fn on_tick(&mut self) {
        let log = &self.log;
        self.members.retain_mut(|seat| {
            if seat.outgoing.is_closed() {
                return false;
            }
            let clock = seat.member.server_clock();
            seat.member.tick(clock).is_none_or(|reply| seat.send(reply, log))
        });
    }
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
}
