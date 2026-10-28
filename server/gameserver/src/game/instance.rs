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
}

/// The running instances of this process, limited by server.ini.
pub struct Instances {
    limit: usize,
    tick_rate: u32,
    next: AtomicU64,
    running: Mutex<HashMap<u64, Arc<Mutex<Status>>>>,
}

#[derive(Debug, Clone)]
struct Status {
    world: WorldKind,
    build: &'static str,
    members: Vec<usize>,
    /// Share of one core the instance used in the last window.
    load: f64,
    slowest_tick: Duration,
}

impl Instances {
    pub fn new(limit: usize, tick_rate: u32) -> Self {
        Self { limit, tick_rate, next: AtomicU64::new(1),
            running: Mutex::new(HashMap::new()) }
    }

    /// Starts an instance of `world` with its first member; refused when the process already runs
    /// its limit. Returns the instance ID and its input queue.
    pub fn start(self: &Arc<Self>, world: WorldKind, member: Member, outgoing: Sender<Outgoing>, log: EventLog)
        -> anyhow::Result<(u64, Sender<Input>)> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let status = Arc::new(Mutex::new(Status { world, build: &member.build.name, members: vec![member.conn()],
            load: 0.0, slowest_tick: Duration::ZERO }));
        {
            let mut running = self.running.lock().expect("instances");
            ensure!(running.len() < self.limit, "the server already runs its limit of {} worlds", self.limit);
            running.insert(id, status.clone());
        }
        let (inputs, queue) = channel(QUEUE_CAPACITY);
        let instance = Instance { id, members: vec![Seat { member, outgoing }], tick: Duration::from_secs(1) / self.tick_rate,
            status, log };
        let instances = self.clone();
        tokio::spawn(async move {
            instance.run(queue).await;
            instances.running.lock().expect("instances").remove(&id);
        });
        Ok((id, inputs))
    }

    pub fn status(&self) -> Value {
        let running = self.running.lock().expect("instances");
        let mut ids: Vec<_> = running.keys().copied().collect();
        ids.sort_unstable();
        json!({
            "limit": self.limit,
            "tickRate": self.tick_rate,
            "running": ids.iter().map(|id| {
                let status = running[id].lock().expect("instance status");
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
            if self.members.is_empty() {
                break;
            }
            if window.elapsed() >= LOAD_WINDOW {
                let mut status = self.status.lock().expect("instance status");
                status.members = self.members.iter().map(|seat| seat.member.conn()).collect();
                status.load = busy.as_secs_f64() / window.elapsed().as_secs_f64();
                status.slowest_tick = slowest;
                (window, busy, slowest) = (Instant::now(), Duration::ZERO, Duration::ZERO);
            }
        }
        self.log.event("instance-ended", json!({"instance": self.id}));
    }

    fn handle(&mut self, input: Input) {
        let conn = match &input {
            Input::Client { conn, .. } | Input::Choice { conn, .. } | Input::Admin { conn, .. } => *conn,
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

    #[tokio::test]
    async fn a_full_process_refuses_worlds_until_a_player_leaves() {
        let build = crate::build::season3();
        let folder = std::env::temp_dir().join(format!("battlecat-instance-test-{}", std::process::id()));
        let log = EventLog::open(&folder).unwrap();
        let world = World { kind: WorldKind::Menu, map: crate::content::get().practice_zone.map };
        let member = |conn| Member::new(build, world, IdTable::default(), Admission::new(&[0; 32], &build.app_build_id, "test-auth"),
            log.clone(), conn, Settings::default(), PlayerData::default());
        let instances = Arc::new(Instances::new(1, 30));
        let (outgoing, queue) = channel(1);
        let (_, inputs) = instances.start(WorldKind::Menu, member(1), outgoing, log.clone()).unwrap();
        let (other, _other_queue) = channel(1);
        assert!(instances.start(WorldKind::Menu, member(2), other.clone(), log.clone()).is_err());
        assert_eq!(instances.status()["running"][0]["members"], json!([1]));
        drop((queue, inputs));
        tokio::time::timeout(Duration::from_secs(1), async {
            while !instances.running.lock().unwrap().is_empty() { tokio::time::sleep(Duration::from_millis(5)).await; }
        }).await.expect("the world ends with its session");
        assert!(instances.start(WorldKind::Menu, member(3), other, log).is_ok());
    }
}
